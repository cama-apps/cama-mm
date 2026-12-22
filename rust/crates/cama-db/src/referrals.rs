//! Existing-schema persistence for guild-scoped referral enrollment and first-match rewards.
//!
//! Schema creation and migration belong to the startup schema manager. This adapter opens only
//! an existing SQLite database through [`crate::open_runtime_connection`]. Enrollment runs in its
//! own `BEGIN IMMEDIATE` transaction; rewards are paid inside the one that records the match.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cama_db_core::profit_deductions::{
    DeductionLedgerContext, ProfitDeductionPolicy, withhold_profit_deductions,
};
use rusqlite::types::Value;
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params,
    params_from_iter,
};
use thiserror::Error;

use crate::open_runtime_connection;

const REFERRAL_REWARD: i64 = 100;

#[derive(Debug, Error)]
pub enum ReferralRepositoryError {
    #[error("referral SQLite operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("Self-referrals are not allowed.")]
    SelfReferral,
    #[error("Referrer must be registered in this guild.")]
    ReferrerNotRegistered,
    #[error("That player has already played a game in this guild.")]
    ReferredAlreadyPlayed,
    #[error("That player already has a referral.")]
    AlreadyReferred,
    #[error("referral persistence invariant failed: {0}")]
    Invariant(&'static str),
}

#[derive(Clone, Debug)]
pub struct ReferralRepository {
    path: PathBuf,
}

impl ReferralRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    #[must_use]
    pub const fn normalize_guild_id(guild_id: Option<i64>) -> i64 {
        match guild_id {
            Some(guild_id) => guild_id,
            None => 0,
        }
    }

    fn connection(&self) -> Result<crate::RuntimeConnection, rusqlite::Error> {
        open_runtime_connection(&self.path)
    }

    /// Enroll a player who has not yet played a guild game under a registered referrer.
    ///
    /// `BEGIN IMMEDIATE` serializes the existence checks and the unique insert, so two processes
    /// racing to enroll the same target produce exactly one success.
    pub fn create_referral(
        &self,
        referrer_id: i64,
        referred_id: i64,
        guild_id: Option<i64>,
    ) -> Result<(), ReferralRepositoryError> {
        if referrer_id == referred_id {
            return Err(ReferralRepositoryError::SelfReferral);
        }

        let guild_id = Self::normalize_guild_id(guild_id);
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;

        if !player_exists(&transaction, referrer_id, guild_id)? {
            return Err(ReferralRepositoryError::ReferrerNotRegistered);
        }
        if player_games_played(&transaction, referred_id, guild_id)?.is_some_and(|games| games > 0)
        {
            return Err(ReferralRepositoryError::ReferredAlreadyPlayed);
        }
        if referral_exists(&transaction, referred_id, guild_id)? {
            return Err(ReferralRepositoryError::AlreadyReferred);
        }

        match transaction.execute(
            "INSERT INTO referrals (guild_id, referred_id, referrer_id)
             VALUES (?1, ?2, ?3)",
            params![guild_id, referred_id, referrer_id],
        ) {
            Ok(1) => transaction.commit().map_err(Into::into),
            Ok(_) => Err(ReferralRepositoryError::Invariant(
                "enrollment insert affected an unexpected number of rows",
            )),
            Err(error) if is_constraint_violation(&error) => {
                Err(ReferralRepositoryError::AlreadyReferred)
            }
            Err(error) => Err(error.into()),
        }
    }
}

fn player_exists(
    connection: &Connection,
    discord_id: i64,
    guild_id: i64,
) -> Result<bool, rusqlite::Error> {
    connection
        .query_row(
            "SELECT 1 FROM players WHERE discord_id = ?1 AND guild_id = ?2",
            params![discord_id, guild_id],
            |_| Ok(()),
        )
        .optional()
        .map(|row| row.is_some())
}

fn player_games_played(
    connection: &Connection,
    discord_id: i64,
    guild_id: i64,
) -> Result<Option<i64>, rusqlite::Error> {
    connection
        .query_row(
            "SELECT COALESCE(wins, 0) + COALESCE(losses, 0)
             FROM players WHERE discord_id = ?1 AND guild_id = ?2",
            params![discord_id, guild_id],
            |row| row.get(0),
        )
        .optional()
}

fn referral_exists(
    connection: &Connection,
    referred_id: i64,
    guild_id: i64,
) -> Result<bool, rusqlite::Error> {
    connection
        .query_row(
            "SELECT 1 FROM referrals WHERE referred_id = ?1 AND guild_id = ?2",
            params![referred_id, guild_id],
            |_| Ok(()),
        )
        .optional()
        .map(|row| row.is_some())
}

fn is_constraint_violation(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(sqlite_error, _)
            if sqlite_error.code == ErrorCode::ConstraintViolation
    )
}

/// Reward both accounts of every referral whose referred player is in their first
/// match, and return what each beneficiary kept after withholding.
pub(crate) fn settle_first_match_referrals(
    transaction: &Transaction<'_>,
    match_id: i64,
    guild_id: i64,
    radiant_ids: &[i64],
    dire_ids: &[i64],
    rewarded_at: i64,
    policy: &ProfitDeductionPolicy<'_>,
) -> Result<BTreeMap<i64, i64>, ReferralRepositoryError> {
    let participant_ids = radiant_ids
        .iter()
        .chain(dire_ids)
        .copied()
        .collect::<Vec<_>>();
    if participant_ids.is_empty() {
        return Ok(BTreeMap::new());
    }

    let placeholders = std::iter::repeat_n("?", participant_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT r.referred_id, r.referrer_id
         FROM referrals r
         JOIN players referred
           ON referred.guild_id = r.guild_id
          AND referred.discord_id = r.referred_id
         JOIN players referrer
           ON referrer.guild_id = r.guild_id
          AND referrer.discord_id = r.referrer_id
         WHERE r.guild_id = ?
           AND r.rewarded_match_id IS NULL
           AND r.referred_id IN ({placeholders})
           AND COALESCE(referred.wins, 0) + COALESCE(referred.losses, 0) = 0
         ORDER BY r.referred_id"
    );
    let mut values = Vec::with_capacity(participant_ids.len() + 1);
    values.push(Value::Integer(guild_id));
    values.extend(participant_ids.into_iter().map(Value::Integer));
    let eligible = {
        let mut statement = transaction.prepare(&sql)?;
        statement
            .query_map(params_from_iter(values), |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
    };

    let mut kept = BTreeMap::new();
    for (referred_id, referrer_id) in eligible {
        for (beneficiary_id, beneficiary_role) in
            [(referred_id, "referred"), (referrer_id, "referrer")]
        {
            set_ledger_context(
                transaction,
                match_id,
                referred_id,
                referrer_id,
                beneficiary_role,
            )?;
            let changed = transaction.execute(
                "UPDATE players
                 SET jopacoin_balance = COALESCE(jopacoin_balance, 0) + ?1,
                     updated_at = CURRENT_TIMESTAMP
                 WHERE guild_id = ?2 AND discord_id = ?3",
                params![REFERRAL_REWARD, guild_id, beneficiary_id],
            )?;
            if changed != 1 {
                return Err(ReferralRepositoryError::Invariant(
                    "eligible beneficiary disappeared during settlement",
                ));
            }
            clear_ledger_context(transaction)?;
            let deductions = withhold_profit_deductions(
                transaction,
                guild_id,
                beneficiary_id,
                REFERRAL_REWARD,
                policy,
                &DeductionLedgerContext {
                    source: "referral_reward",
                    related_type: Some("referral"),
                    related_id: Some(referred_id),
                    reason: "First-match referral reward",
                },
            )?
            .ok_or(ReferralRepositoryError::Invariant(
                "eligible beneficiary disappeared during settlement",
            ))?;
            *kept.entry(beneficiary_id).or_insert(0) += deductions.net();
        }

        let claimed = transaction.execute(
            "UPDATE referrals
             SET rewarded_match_id = ?1, reward_amount = ?2, rewarded_at = ?3
             WHERE guild_id = ?4 AND referred_id = ?5 AND rewarded_match_id IS NULL",
            params![
                match_id,
                REFERRAL_REWARD,
                rewarded_at,
                guild_id,
                referred_id
            ],
        )?;
        if claimed != 1 {
            return Err(ReferralRepositoryError::Invariant(
                "eligible referral claim lost its compare-and-set",
            ));
        }
    }
    Ok(kept)
}

fn set_ledger_context(
    transaction: &Transaction<'_>,
    match_id: i64,
    referred_id: i64,
    referrer_id: i64,
    beneficiary_role: &str,
) -> Result<(), rusqlite::Error> {
    transaction.execute("DELETE FROM economy_ledger_context", [])?;
    let metadata = format!(
        "{{\"match_id\":{match_id},\"referrer_id\":{referrer_id},\
         \"referred_id\":{referred_id},\"beneficiary_role\":\"{beneficiary_role}\"}}"
    );
    transaction.execute(
        "INSERT INTO economy_ledger_context (
             id, source, actor_id, related_type, related_id, reason, metadata
         ) VALUES (1, 'referral_reward', NULL, 'referral', ?1,
                   'First-match referral reward', ?2)",
        params![referred_id.to_string(), metadata],
    )?;
    Ok(())
}

fn clear_ledger_context(transaction: &Transaction<'_>) -> Result<(), rusqlite::Error> {
    transaction.execute("DELETE FROM economy_ledger_context", [])?;
    Ok(())
}

pub(crate) fn encode_referral_jc_changes(changes: &BTreeMap<i64, i64>) -> String {
    format!(
        "{{{}}}",
        changes
            .iter()
            .map(|(discord_id, amount)| { format!("\"{discord_id}\":{{\"referral\":{amount}}}") })
            .collect::<Vec<_>>()
            .join(",")
    )
}

#[cfg(test)]
#[path = "referrals/tests.rs"]
mod tests;
