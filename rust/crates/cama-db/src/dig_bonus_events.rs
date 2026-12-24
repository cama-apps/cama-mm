//! Existing-schema persistence for rare Dig bonus events.
//!
//! This repository only opens an already-migrated database through
//! [`crate::open_runtime_connection`]. Trivia settlement installs the audit
//! context and changes the player balance inside one `BEGIN IMMEDIATE`
//! transaction so the economy-ledger trigger emits a matching entry.

use std::path::{Path, PathBuf};

use cama_db_core::balances;
use cama_db_core::ledger::{self, LedgerContext};
use cama_domain::guild::normalize_guild_id;
use rusqlite::{TransactionBehavior, params};
use thiserror::Error;

use crate::open_runtime_connection;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BalanceAdjustmentRequest<'a> {
    pub discord_id: i64,
    pub guild_id: Option<i64>,
    pub delta: i64,
    pub ledger: LedgerContext<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BalanceAdjustment {
    pub balance_before: i64,
    pub delta: i64,
    pub balance_after: i64,
}

#[derive(Debug, Error)]
pub enum DigBonusRepositoryError {
    #[error("player {discord_id} was not found in guild {guild_id}")]
    PlayerNotFound { discord_id: i64, guild_id: i64 },
    #[error("Dig bonus balance arithmetic exceeded SQLite's signed 64-bit range")]
    ArithmeticOverflow,
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Clone, Debug)]
pub struct DigBonusRepository {
    path: PathBuf,
}

impl DigBonusRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    fn connection(&self) -> Result<crate::RuntimeConnection, rusqlite::Error> {
        open_runtime_connection(&self.path)
    }

    /// Return detached IDs active on or after the caller-supplied ISO cutoff.
    pub fn recently_active_player_ids(
        &self,
        guild_id: Option<i64>,
        cutoff_iso: &str,
    ) -> Result<Vec<i64>, DigBonusRepositoryError> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT discord_id
               FROM players
              WHERE guild_id = ?1
                AND last_match_date IS NOT NULL
                AND CASE
                    WHEN typeof(last_match_date) IN ('integer', 'real') THEN last_match_date
                    ELSE CAST(strftime('%s', last_match_date) AS REAL)
                END >= CAST(strftime('%s', ?2) AS REAL)",
        )?;
        statement
            .query_map(params![normalize_guild_id(guild_id), cutoff_iso], |row| {
                row.get(0)
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// True when the identified dig action belongs to the acting player.
    pub fn dig_action_exists_for_actor(
        &self,
        action_id: i64,
        actor_id: i64,
        guild_id: i64,
    ) -> Result<bool, DigBonusRepositoryError> {
        let connection = self.connection()?;
        crate::dig_runtime_store::dig_action_exists_for_actor(
            &connection,
            action_id,
            actor_id,
            guild_id,
        )
        .map_err(Into::into)
    }

    /// Atomically apply one signed delta and let the existing ledger trigger
    /// copy the installed context into `economy_ledger_entries`.
    pub fn adjust_balance_atomic(
        &self,
        request: BalanceAdjustmentRequest<'_>,
    ) -> Result<BalanceAdjustment, DigBonusRepositoryError> {
        let guild_id = normalize_guild_id(request.guild_id);
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let balance_before = transaction
            .query_row(
                "SELECT COALESCE(jopacoin_balance, 0)
                   FROM players
                  WHERE discord_id = ?1 AND guild_id = ?2",
                params![request.discord_id, guild_id],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => DigBonusRepositoryError::PlayerNotFound {
                    discord_id: request.discord_id,
                    guild_id,
                },
                other => DigBonusRepositoryError::Sqlite(other),
            })?;
        let balance_after = balance_before
            .checked_add(request.delta)
            .ok_or(DigBonusRepositoryError::ArithmeticOverflow)?;

        request.ledger.set(&transaction)?;
        let changed = transaction.execute(
            "UPDATE players
                SET jopacoin_balance = ?1, updated_at = CURRENT_TIMESTAMP
              WHERE discord_id = ?2 AND guild_id = ?3",
            params![balance_after, request.discord_id, guild_id],
        )?;
        if changed != 1 {
            return Err(DigBonusRepositoryError::PlayerNotFound {
                discord_id: request.discord_id,
                guild_id,
            });
        }
        if request.delta < 0 {
            balances::credit_nonprofit(
                &transaction,
                guild_id,
                request
                    .delta
                    .checked_neg()
                    .ok_or(DigBonusRepositoryError::ArithmeticOverflow)?,
            )?;
        }
        ledger::clear(&transaction)?;
        transaction.commit()?;
        Ok(BalanceAdjustment {
            balance_before,
            delta: request.delta,
            balance_after,
        })
    }
}

#[cfg(test)]
#[path = "dig_bonus_events/tests.rs"]
mod tests;
