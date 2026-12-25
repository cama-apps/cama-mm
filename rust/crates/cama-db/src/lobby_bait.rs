//! Durable persistence and atomic jopacoin escrow for `/bait` lobby cards.
//!
//! Schema creation and migration belong to the startup schema manager. This
//! module opens existing SQLite databases through [`open_runtime_connection`]
//! and executes every state transition inside a typed `BEGIN IMMEDIATE`
//! transaction so escrow debits, claims, shuffle payouts, and reset refunds
//! serialize cleanly and leave full ledger attribution.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cama_db_core::balances;
use cama_db_core::ledger::LedgerContext;
use cama_domain::dota_lobby::LobbyKind;
use cama_domain::guild::normalize_guild_id;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use thiserror::Error;

use crate::open_runtime_connection;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LobbyBaitStatus {
    Open,
    Claimed,
    Paid,
    Refunded,
    Closed,
}

impl LobbyBaitStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Claimed => "claimed",
            Self::Paid => "paid",
            Self::Refunded => "refunded",
            Self::Closed => "closed",
        }
    }

    fn from_database(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "claimed" => Some(Self::Claimed),
            "paid" => Some(Self::Paid),
            "refunded" => Some(Self::Refunded),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Open | Self::Claimed)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LobbyBaitRecord {
    pub bait_id: i64,
    pub guild_id: i64,
    pub lobby_kind: LobbyKind,
    pub lobby_message_id: Option<i64>,
    pub channel_id: i64,
    pub message_id: Option<i64>,
    pub poster_id: i64,
    pub target_id: Option<i64>,
    pub bounty_amount: i64,
    pub headline: String,
    pub body: String,
    pub button_label: String,
    pub duck_label: Option<String>,
    pub embed_color: u32,
    pub status: LobbyBaitStatus,
    pub claimed_by: Option<i64>,
    pub caught_count: i64,
    pub ducked_at: Option<i64>,
    pub created_at: i64,
    pub settled_at: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreateLobbyBaitRequest {
    pub guild_id: Option<i64>,
    pub lobby_kind: LobbyKind,
    pub lobby_message_id: Option<i64>,
    pub channel_id: i64,
    pub poster_id: i64,
    pub target_id: Option<i64>,
    pub bounty_amount: i64,
    pub headline: String,
    pub body: String,
    pub button_label: String,
    pub duck_label: Option<String>,
    pub embed_color: u32,
    pub max_active_bounties_per_poster: usize,
    pub max_active_bounties_per_lobby: usize,
    pub created_at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BaitCatchOutcome {
    pub bait: LobbyBaitRecord,
    pub is_new_catch: bool,
    pub claimed_bounty: bool,
    pub already_claimed_by: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BaitDuckOutcome {
    Ducked(Box<LobbyBaitRecord>),
    NotTarget,
    AlreadyDucked,
    NotActive,
    NotFound,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettledLobbyBait {
    pub bait: LobbyBaitRecord,
    pub recipient_id: Option<i64>,
}

#[derive(Debug, Error)]
pub enum LobbyBaitRepositoryError {
    #[error("Bounty amount cannot be negative.")]
    InvalidBounty,
    #[error("Poster is not registered in this server.")]
    PosterNotFound,
    #[error("Insufficient balance. You need {required} jopacoin, but have {available}.")]
    InsufficientBalance { required: i64, available: i64 },
    #[error(
        "You cannot post a bait bounty while you have an outstanding loan ({outstanding_total})."
    )]
    OutstandingLoan { outstanding_total: i64 },
    #[error("You already have {limit} active bounty on this lobby.")]
    PosterBountyCapReached { limit: usize },
    #[error("This lobby already has the maximum of {limit} active bounties.")]
    LobbyBountyCapReached { limit: usize },
    #[error("Bait card was not found.")]
    NotFound,
    #[error("This bait card is no longer active.")]
    NotActive,
    #[error("corrupt lobby_baits row: {0}")]
    CorruptRow(&'static str),
    #[error("bait settlement recipient row was not found")]
    SettlementPlayerNotFound,
    #[error("lobby bait SQLite operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Clone, Debug)]
pub struct LobbyBaitRepository {
    path: PathBuf,
}

impl LobbyBaitRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    fn connection(&self) -> Result<crate::RuntimeConnection, rusqlite::Error> {
        open_runtime_connection(&self.path)
    }

    /// Persist a new bait card and, when `bounty_amount > 0`, atomically
    /// validate loan/balance/cap limits and escrow the jopacoin from `poster_id`.
    pub fn create_bait(
        &self,
        request: &CreateLobbyBaitRequest,
    ) -> Result<LobbyBaitRecord, LobbyBaitRepositoryError> {
        if request.bounty_amount < 0 {
            return Err(LobbyBaitRepositoryError::InvalidBounty);
        }
        let guild_id = normalize_guild_id(request.guild_id);
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;

        if request.bounty_amount > 0 {
            let active_for_poster: i64 = transaction.query_row(
                "SELECT COUNT(*) FROM lobby_baits
                 WHERE guild_id = ?1 AND lobby_kind = ?2 AND poster_id = ?3
                   AND bounty_amount > 0 AND status IN ('open', 'claimed')",
                params![guild_id, request.lobby_kind.as_str(), request.poster_id],
                |row| row.get(0),
            )?;
            if active_for_poster
                >= i64::try_from(request.max_active_bounties_per_poster).unwrap_or(i64::MAX)
            {
                return Err(LobbyBaitRepositoryError::PosterBountyCapReached {
                    limit: request.max_active_bounties_per_poster,
                });
            }

            let active_for_lobby: i64 = transaction.query_row(
                "SELECT COUNT(*) FROM lobby_baits
                 WHERE guild_id = ?1 AND lobby_kind = ?2
                   AND bounty_amount > 0 AND status IN ('open', 'claimed')",
                params![guild_id, request.lobby_kind.as_str()],
                |row| row.get(0),
            )?;
            if active_for_lobby
                >= i64::try_from(request.max_active_bounties_per_lobby).unwrap_or(i64::MAX)
            {
                return Err(LobbyBaitRepositoryError::LobbyBountyCapReached {
                    limit: request.max_active_bounties_per_lobby,
                });
            }

            let balance = balances::player_balance(&transaction, request.poster_id, guild_id)?
                .ok_or(LobbyBaitRepositoryError::PosterNotFound)?;
            if balance < request.bounty_amount {
                return Err(LobbyBaitRepositoryError::InsufficientBalance {
                    required: request.bounty_amount,
                    available: balance,
                });
            }

            let outstanding_loan = transaction
                .query_row(
                    "SELECT COALESCE(outstanding_principal, 0), COALESCE(outstanding_fee, 0)
                     FROM loan_state WHERE discord_id = ?1 AND guild_id = ?2",
                    params![request.poster_id, guild_id],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                )
                .optional()?;
            if let Some((principal, fee)) = outstanding_loan.filter(|(principal, _)| *principal > 0)
            {
                return Err(LobbyBaitRepositoryError::OutstandingLoan {
                    outstanding_total: principal.saturating_add(fee),
                });
            }
        }

        transaction.execute(
            "INSERT INTO lobby_baits (
                 guild_id, lobby_kind, lobby_message_id, channel_id, message_id,
                 poster_id, target_id, bounty_amount, headline, body,
                 button_label, duck_label, embed_color, status, claimed_by,
                 caught_count, ducked_at, created_at, settled_at
             ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'open', NULL, 0, NULL, ?13, NULL)",
            params![
                guild_id,
                request.lobby_kind.as_str(),
                request.lobby_message_id,
                request.channel_id,
                request.poster_id,
                request.target_id,
                request.bounty_amount,
                request.headline,
                request.body,
                request.button_label,
                request.duck_label,
                i64::from(request.embed_color),
                request.created_at,
            ],
        )?;
        let bait_id = transaction.last_insert_rowid();

        if request.bounty_amount > 0 {
            let balance = balances::player_balance(&transaction, request.poster_id, guild_id)?
                .ok_or(LobbyBaitRepositoryError::PosterNotFound)?;
            let new_balance = balance - request.bounty_amount;
            let metadata = format!(
                r#"{{"lobby_kind":"{}","bounty_amount":{}}}"#,
                request.lobby_kind.as_str(),
                request.bounty_amount
            );
            LedgerContext::new("lobby_bait", "bait bounty escrow")
                .actor(request.poster_id)
                .related("lobby_bait", bait_id)
                .metadata(&metadata)
                .during(&transaction, || {
                    transaction.execute(
                        "UPDATE players
                         SET jopacoin_balance = COALESCE(jopacoin_balance, 0) - ?1,
                             updated_at = CURRENT_TIMESTAMP
                         WHERE discord_id = ?2 AND guild_id = ?3",
                        params![request.bounty_amount, request.poster_id, guild_id],
                    )
                })?;
            transaction.execute(
                "UPDATE players
                 SET lowest_balance_ever = ?1
                 WHERE discord_id = ?2 AND guild_id = ?3
                   AND (lowest_balance_ever IS NULL OR ?1 < lowest_balance_ever)",
                params![new_balance, request.poster_id, guild_id],
            )?;
        }

        let record = load_bait(&transaction, bait_id)?.ok_or(LobbyBaitRepositoryError::NotFound)?;
        transaction.commit()?;
        Ok(record)
    }

    pub fn attach_message(
        &self,
        bait_id: i64,
        channel_id: i64,
        message_id: i64,
    ) -> Result<(), LobbyBaitRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "UPDATE lobby_baits SET channel_id = ?1, message_id = ?2 WHERE bait_id = ?3",
            params![channel_id, message_id, bait_id],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn get_bait(
        &self,
        bait_id: i64,
    ) -> Result<Option<LobbyBaitRecord>, LobbyBaitRepositoryError> {
        let connection = self.connection()?;
        load_bait(&connection, bait_id)
    }

    /// Roll back a bait whose Discord message failed to send, refunding any
    /// escrowed jopacoin back to the poster.
    pub fn cancel_unsent_bait(
        &self,
        bait_id: i64,
        now: i64,
    ) -> Result<Option<SettledLobbyBait>, LobbyBaitRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(bait) = load_bait(&transaction, bait_id)? else {
            return Ok(None);
        };
        if !bait.status.is_active() || bait.message_id.is_some() {
            return Ok(None);
        }
        let settled = settle_row(
            &transaction,
            bait,
            SettlementMode::Refund("bait delivery failed refund"),
            now,
        )?;
        transaction.commit()?;
        Ok(Some(settled))
    }

    /// Record a successful join clicked from this bait card at most once per
    /// `(bait_id, clicker_id)` and, on a new catch when eligible, claim an
    /// active bounty (reclaiming if a prior claimant left the lobby).
    pub fn record_catch(
        &self,
        bait_id: i64,
        clicker_id: i64,
        current_lobby_players: &BTreeSet<i64>,
        allow_bounty_claim: bool,
        now: i64,
    ) -> Result<BaitCatchOutcome, LobbyBaitRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let bait = load_bait(&transaction, bait_id)?.ok_or(LobbyBaitRepositoryError::NotFound)?;
        if !bait.status.is_active() {
            return Err(LobbyBaitRepositoryError::NotActive);
        }

        let inserted = transaction.execute(
            "INSERT OR IGNORE INTO lobby_bait_catches (bait_id, user_id, caught_at)
             VALUES (?1, ?2, ?3)",
            params![bait_id, clicker_id, now],
        )?;
        let active_existing_claimer = bait
            .claimed_by
            .filter(|claimer| current_lobby_players.contains(claimer));
        if inserted == 0 {
            transaction.commit()?;
            return Ok(BaitCatchOutcome {
                bait,
                is_new_catch: false,
                claimed_bounty: false,
                already_claimed_by: active_existing_claimer,
            });
        }

        let eligible_claimer = allow_bounty_claim
            && bait.bounty_amount > 0
            && clicker_id != bait.poster_id
            && bait.target_id.is_none_or(|target| target == clicker_id);
        let claim_now = eligible_claimer && active_existing_claimer.is_none();

        if claim_now {
            transaction.execute(
                "UPDATE lobby_baits
                 SET caught_count = caught_count + 1,
                     status = 'claimed',
                     claimed_by = ?1
                 WHERE bait_id = ?2",
                params![clicker_id, bait_id],
            )?;
        } else {
            transaction.execute(
                "UPDATE lobby_baits
                 SET caught_count = caught_count + 1
                 WHERE bait_id = ?1",
                params![bait_id],
            )?;
        }

        let updated =
            load_bait(&transaction, bait_id)?.ok_or(LobbyBaitRepositoryError::NotFound)?;
        transaction.commit()?;
        Ok(BaitCatchOutcome {
            bait: updated,
            is_new_catch: true,
            claimed_bounty: claim_now,
            already_claimed_by: (!claim_now).then_some(active_existing_claimer).flatten(),
        })
    }

    /// Record that the targeted player clicked the Chicken Out / Duck button.
    pub fn record_duck(
        &self,
        bait_id: i64,
        user_id: i64,
        now: i64,
    ) -> Result<BaitDuckOutcome, LobbyBaitRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(bait) = load_bait(&transaction, bait_id)? else {
            return Ok(BaitDuckOutcome::NotFound);
        };
        if !bait.status.is_active() {
            return Ok(BaitDuckOutcome::NotActive);
        }
        if bait.target_id != Some(user_id) {
            return Ok(BaitDuckOutcome::NotTarget);
        }
        if bait.ducked_at.is_some() {
            return Ok(BaitDuckOutcome::AlreadyDucked);
        }
        transaction.execute(
            "UPDATE lobby_baits SET ducked_at = ?1 WHERE bait_id = ?2",
            params![now, bait_id],
        )?;
        let updated =
            load_bait(&transaction, bait_id)?.ok_or(LobbyBaitRepositoryError::NotFound)?;
        transaction.commit()?;
        Ok(BaitDuckOutcome::Ducked(Box::new(updated)))
    }

    /// Settle all active bait cards for a lobby that just shuffled/started a draft:
    /// claimed bounties whose claimant remained in `lobby_players` pay out to the
    /// claimant; unclaimed bounties (or bounties whose claimant left) refund to
    /// the poster; zero-bounty baits close cleanly.
    pub fn settle_for_shuffle(
        &self,
        guild_id: Option<i64>,
        lobby_kind: LobbyKind,
        lobby_players: &BTreeSet<i64>,
        now: i64,
    ) -> Result<Vec<SettledLobbyBait>, LobbyBaitRepositoryError> {
        let guild_id = normalize_guild_id(guild_id);
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = load_active_for_lobby(&transaction, guild_id, lobby_kind)?;
        let mut settled = Vec::with_capacity(active.len());
        for bait in active {
            let mode = match (bait.bounty_amount > 0, bait.claimed_by) {
                (true, Some(claimer))
                    if bait.status == LobbyBaitStatus::Claimed
                        && lobby_players.contains(&claimer) =>
                {
                    SettlementMode::Pay(claimer)
                }
                (true, _) => SettlementMode::Refund("bait bounty unclaimed refund"),
                (false, _) => SettlementMode::Close,
            };
            settled.push(settle_row(&transaction, bait, mode, now)?);
        }
        transaction.commit()?;
        Ok(settled)
    }

    /// Refund all active bounties and close all active baits for a lobby that
    /// was reset without shuffling.
    pub fn refund_for_reset(
        &self,
        guild_id: Option<i64>,
        lobby_kind: LobbyKind,
        now: i64,
    ) -> Result<Vec<SettledLobbyBait>, LobbyBaitRepositoryError> {
        let guild_id = normalize_guild_id(guild_id);
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = load_active_for_lobby(&transaction, guild_id, lobby_kind)?;
        let mut settled = Vec::with_capacity(active.len());
        for bait in active {
            let mode = if bait.bounty_amount > 0 {
                SettlementMode::Refund("bait bounty lobby reset refund")
            } else {
                SettlementMode::Close
            };
            settled.push(settle_row(&transaction, bait, mode, now)?);
        }
        transaction.commit()?;
        Ok(settled)
    }

    /// Startup recovery: refund/close any active bait cards belonging to a lobby
    /// kind that is no longer open for `guild_id`.
    pub fn refund_orphaned_for_guild(
        &self,
        guild_id: Option<i64>,
        open_kinds: &BTreeSet<LobbyKind>,
        now: i64,
    ) -> Result<Vec<SettledLobbyBait>, LobbyBaitRepositoryError> {
        let mut settled = Vec::new();
        for kind in LobbyKind::ALL {
            if !open_kinds.contains(&kind) {
                settled.extend(self.refund_for_reset(guild_id, kind, now)?);
            }
        }
        Ok(settled)
    }
}

enum SettlementMode {
    Pay(i64),
    Refund(&'static str),
    Close,
}

fn settle_row(
    transaction: &Transaction<'_>,
    mut bait: LobbyBaitRecord,
    mode: SettlementMode,
    now: i64,
) -> Result<SettledLobbyBait, LobbyBaitRepositoryError> {
    let (new_status, recipient_id) = match mode {
        SettlementMode::Pay(claimer) if bait.bounty_amount > 0 => {
            let metadata = format!(
                r#"{{"lobby_kind":"{}","bounty_amount":{},"poster_id":{}}}"#,
                bait.lobby_kind.as_str(),
                bait.bounty_amount,
                bait.poster_id
            );
            let changed = LedgerContext::new("lobby_bait", "bait bounty payout")
                .actor(bait.poster_id)
                .related("lobby_bait", bait.bait_id)
                .metadata(&metadata)
                .during(transaction, || {
                    transaction.execute(
                        "UPDATE players
                         SET jopacoin_balance = COALESCE(jopacoin_balance, 0) + ?1,
                             updated_at = CURRENT_TIMESTAMP
                         WHERE discord_id = ?2 AND guild_id = ?3",
                        params![bait.bounty_amount, claimer, bait.guild_id],
                    )
                })?;
            if changed != 1 {
                return Err(LobbyBaitRepositoryError::SettlementPlayerNotFound);
            }
            (LobbyBaitStatus::Paid, Some(claimer))
        }
        SettlementMode::Refund(reason) if bait.bounty_amount > 0 => {
            let metadata = format!(
                r#"{{"lobby_kind":"{}","bounty_amount":{}}}"#,
                bait.lobby_kind.as_str(),
                bait.bounty_amount
            );
            let changed = LedgerContext::new("lobby_bait", reason)
                .actor(bait.poster_id)
                .related("lobby_bait", bait.bait_id)
                .metadata(&metadata)
                .during(transaction, || {
                    transaction.execute(
                        "UPDATE players
                         SET jopacoin_balance = COALESCE(jopacoin_balance, 0) + ?1,
                             updated_at = CURRENT_TIMESTAMP
                         WHERE discord_id = ?2 AND guild_id = ?3",
                        params![bait.bounty_amount, bait.poster_id, bait.guild_id],
                    )
                })?;
            if changed != 1 {
                return Err(LobbyBaitRepositoryError::SettlementPlayerNotFound);
            }
            (LobbyBaitStatus::Refunded, Some(bait.poster_id))
        }
        SettlementMode::Pay(_) | SettlementMode::Refund(_) | SettlementMode::Close => {
            (LobbyBaitStatus::Closed, None)
        }
    };
    transaction.execute(
        "UPDATE lobby_baits
         SET status = ?1, settled_at = ?2
         WHERE bait_id = ?3",
        params![new_status.as_str(), now, bait.bait_id],
    )?;
    bait.status = new_status;
    bait.settled_at = Some(now);
    Ok(SettledLobbyBait { bait, recipient_id })
}

fn load_bait(
    connection: &Connection,
    bait_id: i64,
) -> Result<Option<LobbyBaitRecord>, LobbyBaitRepositoryError> {
    connection
        .query_row(
            "SELECT bait_id, guild_id, lobby_kind, lobby_message_id, channel_id, message_id,
                    poster_id, target_id, bounty_amount, headline, body, button_label,
                    duck_label, embed_color, status, claimed_by, caught_count, ducked_at,
                    created_at, settled_at
             FROM lobby_baits
             WHERE bait_id = ?1",
            [bait_id],
            row_to_bait,
        )
        .optional()?
        .transpose()
}

fn load_active_for_lobby(
    connection: &Connection,
    guild_id: i64,
    lobby_kind: LobbyKind,
) -> Result<Vec<LobbyBaitRecord>, LobbyBaitRepositoryError> {
    let mut statement = connection.prepare(
        "SELECT bait_id, guild_id, lobby_kind, lobby_message_id, channel_id, message_id,
                poster_id, target_id, bounty_amount, headline, body, button_label,
                duck_label, embed_color, status, claimed_by, caught_count, ducked_at,
                created_at, settled_at
         FROM lobby_baits
         WHERE guild_id = ?1 AND lobby_kind = ?2 AND status IN ('open', 'claimed')
         ORDER BY bait_id ASC",
    )?;
    let rows = statement.query_map(params![guild_id, lobby_kind.as_str()], row_to_bait)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row??);
    }
    Ok(out)
}

fn row_to_bait(
    row: &Row<'_>,
) -> rusqlite::Result<Result<LobbyBaitRecord, LobbyBaitRepositoryError>> {
    let kind_raw: String = row.get(2)?;
    let status_raw: String = row.get(14)?;
    let color_raw: i64 = row.get(13)?;
    let Some(lobby_kind) = LobbyKind::parse(&kind_raw) else {
        return Ok(Err(LobbyBaitRepositoryError::CorruptRow("lobby_kind")));
    };
    let Some(status) = LobbyBaitStatus::from_database(&status_raw) else {
        return Ok(Err(LobbyBaitRepositoryError::CorruptRow("status")));
    };
    let embed_color = u32::try_from(color_raw).unwrap_or(0xe6_7e_22);
    Ok(Ok(LobbyBaitRecord {
        bait_id: row.get(0)?,
        guild_id: row.get(1)?,
        lobby_kind,
        lobby_message_id: row.get(3)?,
        channel_id: row.get(4)?,
        message_id: row.get(5)?,
        poster_id: row.get(6)?,
        target_id: row.get(7)?,
        bounty_amount: row.get(8)?,
        headline: row.get(9)?,
        body: row.get(10)?,
        button_label: row.get(11)?,
        duck_label: row.get(12)?,
        embed_color,
        status,
        claimed_by: row.get(15)?,
        caught_count: row.get(16)?,
        ducked_at: row.get(17)?,
        created_at: row.get(18)?,
        settled_at: row.get(19)?,
    }))
}

#[cfg(test)]
#[path = "lobby_bait/tests.rs"]
mod tests;
