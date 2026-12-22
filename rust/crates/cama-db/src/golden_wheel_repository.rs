//! Existing-schema reads and spin persistence used by Golden Wheel policy.
//!
//! Schema creation and migration belong to the startup schema manager. Production methods open
//! only the configured existing database through [`crate::open_runtime_connection`].
//! Test-only fixtures create their own disposable schema.

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::open_runtime_connection;
use crate::wheel_spin_repository::WheelSpinRepositoryError;

#[derive(Clone, Debug, PartialEq)]
pub struct GoldenBalanceRow {
    pub discord_id: i64,
    pub guild_id: i64,
    pub username: String,
    pub balance: i64,
    pub wins: i64,
    pub glicko_rating: Option<f64>,
}

#[derive(Debug, Error)]
pub enum GoldenWheelRepositoryError {
    #[error("minimum balance must be non-negative: {0}")]
    InvalidMinimumBalance(i64),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    WheelSpin(#[from] WheelSpinRepositoryError),
}

#[derive(Clone, Debug)]
pub struct GoldenWheelRepository {
    path: PathBuf,
}

impl GoldenWheelRepository {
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

    /// Return the poorest solvent players in deterministic Python order.
    pub fn get_leaderboard_bottom(
        &self,
        guild_id: Option<i64>,
        limit: usize,
        min_balance: i64,
    ) -> Result<Vec<GoldenBalanceRow>, GoldenWheelRepositoryError> {
        if min_balance < 0 {
            return Err(GoldenWheelRepositoryError::InvalidMinimumBalance(
                min_balance,
            ));
        }
        let connection = open_runtime_connection(&self.path)?;
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut statement = connection.prepare(
            "SELECT discord_id, guild_id, COALESCE(discord_username, ''),
                    COALESCE(jopacoin_balance, 0), COALESCE(wins, 0), glicko_rating
               FROM players
              WHERE guild_id = ?1 AND discord_id > 0 AND COALESCE(jopacoin_balance, 0) >= ?2
              ORDER BY COALESCE(jopacoin_balance, 0) ASC,
                       COALESCE(wins, 0) ASC,
                       COALESCE(glicko_rating, 0) ASC,
                       discord_id DESC
              LIMIT ?3",
        )?;
        let rows = statement.query_map(
            (Self::normalize_guild_id(guild_id), min_balance, sql_limit),
            |row| {
                Ok(GoldenBalanceRow {
                    discord_id: row.get(0)?,
                    guild_id: row.get(1)?,
                    username: row.get(2)?,
                    balance: row.get(3)?,
                    wins: row.get(4)?,
                    glicko_rating: row.get(5)?,
                })
            },
        )?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Sum only positive liquid balances for one normalized guild.
    pub fn get_total_positive_balance(
        &self,
        guild_id: Option<i64>,
    ) -> Result<i64, GoldenWheelRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        connection
            .query_row(
                "SELECT COALESCE(SUM(jopacoin_balance), 0)
                   FROM players
                  WHERE guild_id = ?1 AND discord_id > 0 AND COALESCE(jopacoin_balance, 0) > 0",
                [Self::normalize_guild_id(guild_id)],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }
}

#[cfg(test)]
#[path = "golden_wheel_repository/tests.rs"]
mod tests;
