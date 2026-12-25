//! Existing-schema persistence for one guarded Dig tunnel abandonment.
//!
//! The refund policy stays in `cama-app`. This repository preserves Python's
//! one-transaction boundary for wallet credit, the exact partial tunnel reset,
//! the 24-hour admission check, economy-ledger context, and the Dig audit row.

use std::path::{Path, PathBuf};

use cama_db_core::balances;
use cama_db_core::ledger::{self, LedgerContext};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use thiserror::Error;

use crate::open_runtime_connection;

pub const ABANDON_COOLDOWN_SECONDS: i64 = 24 * 60 * 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DigAbandonKey {
    pub discord_id: i64,
    pub guild_id: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DigAbandonSnapshot {
    pub key: DigAbandonKey,
    pub depth: i64,
    pub prestige_level: i64,
    pub balance: i64,
}

#[derive(Clone, Copy, Debug)]
pub struct AtomicDigAbandonSettlement<'a> {
    pub expected: DigAbandonSnapshot,
    pub refund: i64,
    pub boss_progress_json: &'a str,
    pub detail_json: &'a str,
    pub created_at: i64,
    /// Boss stake the reset settles in the same transaction.
    pub boss_stake: AbandonedBossStake<'a>,
}

/// A paused boss duel or carried boss wager that an abandonment settles, as
/// the application read it. Any change since that read is a `Conflict`.
#[derive(Clone, Copy, Debug, Default)]
pub struct AbandonedBossStake<'a> {
    /// The paused duel forfeited and deleted with the reset. `None` requires
    /// that no duel is paused.
    pub paused_duel: Option<AbandonedBossDuel<'a>>,
    /// The tunnel's `boss_progress` the carried wager was read from.
    pub expected_boss_progress: Option<&'a str>,
    /// Balance change for the stake: a legacy paused wager's forfeit
    /// (negative, never more than the balance holds) or the unforfeited half
    /// of an escrowed carried wager (positive).
    pub balance_delta: i64,
    /// Already-paid stake retained when the paused fight or carried wager is dropped.
    pub escrow_forfeit: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AbandonedBossDuel<'a> {
    pub boss_id: &'a str,
    pub boundary: i64,
    pub created_at: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DigAbandonSettlementReceipt {
    pub depth_lost: i64,
    pub prestige_level: i64,
    pub balance_before: i64,
    pub balance_after: i64,
    pub audit_action_id: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DigAbandonSettlementOutcome {
    Applied(DigAbandonSettlementReceipt),
    Conflict,
    Cooldown,
    TooShallow,
    MissingTunnel,
    MissingPlayer,
}

#[derive(Debug, Error)]
pub enum DigAbandonRuntimeRepositoryError {
    #[error("Dig abandon SQLite operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Clone, Debug)]
pub struct DigAbandonRuntimeRepository {
    path: PathBuf,
}

impl DigAbandonRuntimeRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    pub fn snapshot(
        &self,
        key: DigAbandonKey,
    ) -> Result<Option<DigAbandonSnapshot>, DigAbandonRuntimeRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        connection
            .query_row(
                "SELECT t.depth, COALESCE(t.prestige_level, 0), COALESCE(p.jopacoin_balance, 0)
                   FROM tunnels t
                   JOIN players p
                     ON p.discord_id=t.discord_id AND p.guild_id=t.guild_id
                  WHERE t.discord_id=?1 AND t.guild_id=?2",
                params![key.discord_id, key.guild_id],
                |row| {
                    Ok(DigAbandonSnapshot {
                        key,
                        depth: row.get(0)?,
                        prestige_level: row.get(1)?,
                        balance: row.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn atomic_settle(
        &self,
        request: AtomicDigAbandonSettlement<'_>,
    ) -> Result<DigAbandonSettlementOutcome, DigAbandonRuntimeRepositoryError> {
        let mut connection = open_runtime_connection(&self.path)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = transaction
            .query_row(
                "SELECT t.depth, COALESCE(t.prestige_level, 0),
                        p.discord_id IS NOT NULL, COALESCE(p.jopacoin_balance, 0)
                   FROM tunnels t
                   LEFT JOIN players p
                     ON p.discord_id=t.discord_id AND p.guild_id=t.guild_id
                  WHERE t.discord_id=?1 AND t.guild_id=?2",
                params![
                    request.expected.key.discord_id,
                    request.expected.key.guild_id
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((depth, prestige_level, has_player, balance_before)) = current else {
            return Ok(DigAbandonSettlementOutcome::MissingTunnel);
        };
        if !has_player {
            return Ok(DigAbandonSettlementOutcome::MissingPlayer);
        }
        if depth != request.expected.depth || prestige_level != request.expected.prestige_level {
            return Ok(DigAbandonSettlementOutcome::Conflict);
        }
        if depth < 10 {
            return Ok(DigAbandonSettlementOutcome::TooShallow);
        }
        let cutoff = request.created_at.saturating_sub(ABANDON_COOLDOWN_SECONDS);
        let already_abandoned = transaction
            .query_row(
                "SELECT 1 FROM dig_actions
                  WHERE guild_id=?1 AND actor_id=?2 AND action_type='abandon'
                    AND created_at>=?3
                  ORDER BY created_at DESC LIMIT 1",
                params![
                    request.expected.key.guild_id,
                    request.expected.key.discord_id,
                    cutoff
                ],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if already_abandoned {
            return Ok(DigAbandonSettlementOutcome::Cooldown);
        }
        // The boss stake must still be the one the application settled: the
        // same paused duel (or none) and, for a carried wager, the same
        // progress it was read from.
        let paused_duel = transaction
            .query_row(
                "SELECT boss_id,tier,created_at FROM dig_active_duels
                  WHERE discord_id=?1 AND guild_id=?2",
                params![
                    request.expected.key.discord_id,
                    request.expected.key.guild_id
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        let expected_duel = request
            .boss_stake
            .paused_duel
            .map(|duel| (duel.boss_id.to_owned(), duel.boundary, duel.created_at));
        if paused_duel != expected_duel {
            return Ok(DigAbandonSettlementOutcome::Conflict);
        }
        let progress: String = transaction.query_row(
            "SELECT COALESCE(boss_progress,'{}') FROM tunnels
              WHERE discord_id=?1 AND guild_id=?2",
            params![
                request.expected.key.discord_id,
                request.expected.key.guild_id
            ],
            |row| row.get(0),
        )?;
        if let Some(expected_progress) = request.boss_stake.expected_boss_progress {
            if progress != expected_progress {
                return Ok(DigAbandonSettlementOutcome::Conflict);
            }
        } else if progress.contains("carried_wager") || progress.contains("carried_risk_tier") {
            return Ok(DigAbandonSettlementOutcome::Conflict);
        }
        if paused_duel.is_some() {
            transaction.execute(
                "DELETE FROM dig_active_duels WHERE discord_id=?1 AND guild_id=?2",
                params![
                    request.expected.key.discord_id,
                    request.expected.key.guild_id
                ],
            )?;
        }
        let boss_stake_delta = if request.boss_stake.balance_delta < 0 {
            request.boss_stake.balance_delta.max(-balance_before.max(0))
        } else {
            request.boss_stake.balance_delta
        };
        let total_delta = request
            .refund
            .checked_add(boss_stake_delta)
            .ok_or_else(|| rusqlite::Error::IntegralValueOutOfRange(0, request.refund))?;
        let balance_after = balance_before
            .checked_add(total_delta)
            .ok_or_else(|| rusqlite::Error::IntegralValueOutOfRange(0, balance_before))?;

        if request.refund != 0 {
            let changed = LedgerContext::new("dig", "dig abandon credit")
                .actor(request.expected.key.discord_id)
                .related("abandon", request.expected.depth)
                .metadata(request.detail_json)
                .during(&transaction, || {
                    transaction.execute(
                        "UPDATE players
                            SET jopacoin_balance=COALESCE(jopacoin_balance,0)+?1,
                                updated_at=CURRENT_TIMESTAMP
                          WHERE discord_id=?2 AND guild_id=?3",
                        params![
                            request.refund,
                            request.expected.key.discord_id,
                            request.expected.key.guild_id
                        ],
                    )
                })?;
            if changed == 0 {
                return Ok(DigAbandonSettlementOutcome::MissingPlayer);
            }
        }
        if boss_stake_delta != 0 || request.boss_stake.escrow_forfeit > 0 {
            LedgerContext::new("dig", "dig abandon boss wager settlement")
                .actor(request.expected.key.discord_id)
                .related("boss", request.expected.depth)
                .metadata(request.detail_json)
                .set(&transaction)?;
            let update = transaction.execute(
                "UPDATE players
                    SET jopacoin_balance=COALESCE(jopacoin_balance,0)+?1,
                        updated_at=CURRENT_TIMESTAMP
                  WHERE discord_id=?2 AND guild_id=?3",
                params![
                    boss_stake_delta,
                    request.expected.key.discord_id,
                    request.expected.key.guild_id
                ],
            )?;
            if update != 1 {
                return Ok(DigAbandonSettlementOutcome::MissingPlayer);
            }
            let forfeit = if boss_stake_delta < 0 {
                -boss_stake_delta
            } else {
                request.boss_stake.escrow_forfeit
            };
            balances::credit_nonprofit(&transaction, request.expected.key.guild_id, forfeit)?;
            ledger::clear(&transaction)?;
        }

        let updated = transaction.execute(
            "UPDATE tunnels
                SET depth=0,
                    boss_progress=?1,
                    boss_attempts=0,
                    injury_state=NULL,
                    cheer_data=NULL,
                    streak_days=0,
                    pinnacle_boss_id=NULL,
                    pinnacle_phase=0,
                    pinnacle_hp_remaining=NULL,
                    pinnacle_last_engaged_at=NULL,
                    route_state=NULL
              WHERE discord_id=?2 AND guild_id=?3 AND depth=?4
                AND COALESCE(prestige_level, 0)=?5",
            params![
                request.boss_progress_json,
                request.expected.key.discord_id,
                request.expected.key.guild_id,
                request.expected.depth,
                request.expected.prestige_level,
            ],
        )?;
        if updated == 0 {
            return Ok(DigAbandonSettlementOutcome::Conflict);
        }
        transaction.execute(
            "INSERT INTO dig_actions
                (guild_id, actor_id, target_id, action_type, depth_before,
                 depth_after, jc_delta, detail, created_at)
             VALUES (?1, ?2, NULL, 'abandon', 0, 0, ?3, ?4, ?5)",
            params![
                request.expected.key.guild_id,
                request.expected.key.discord_id,
                total_delta,
                request.detail_json,
                request.created_at,
            ],
        )?;
        let audit_action_id = transaction.last_insert_rowid();
        transaction.commit()?;
        Ok(DigAbandonSettlementOutcome::Applied(
            DigAbandonSettlementReceipt {
                depth_lost: depth,
                prestige_level,
                balance_before,
                balance_after,
                audit_action_id,
            },
        ))
    }
}

#[cfg(test)]
#[path = "dig_abandon_runtime/tests.rs"]
mod tests;
