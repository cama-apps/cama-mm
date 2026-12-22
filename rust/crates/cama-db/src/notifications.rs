//! Existing-schema persistence for reminder preferences and one-shot lobby watches.
//!
//! Repository construction never creates or migrates schema. The runtime's
//! database initialization owns migration before this adapter is published.

use std::fmt;
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use thiserror::Error;

use crate::open_runtime_connection;

/// A reminder DM a player can opt into.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ReminderKind {
    Wheel,
    Trivia,
    Betting,
    Dig,
    Lobby,
    Pet,
}

impl ReminderKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wheel => "wheel",
            Self::Trivia => "trivia",
            Self::Betting => "betting",
            Self::Dig => "dig",
            Self::Lobby => "lobby",
            Self::Pet => "pet",
        }
    }

    const fn column(self) -> &'static str {
        match self {
            Self::Wheel => "wheel_enabled",
            Self::Trivia => "trivia_enabled",
            Self::Betting => "betting_enabled",
            Self::Dig => "dig_enabled",
            Self::Lobby => "lobby_enabled",
            Self::Pet => "pet_enabled",
        }
    }
}

impl fmt::Display for ReminderKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReminderPreferences {
    pub wheel_enabled: bool,
    pub trivia_enabled: bool,
    pub betting_enabled: bool,
    pub dig_enabled: bool,
    pub lobby_enabled: bool,
    pub pet_enabled: bool,
}

impl ReminderPreferences {
    #[must_use]
    pub const fn enabled(self, kind: ReminderKind) -> bool {
        match kind {
            ReminderKind::Wheel => self.wheel_enabled,
            ReminderKind::Trivia => self.trivia_enabled,
            ReminderKind::Betting => self.betting_enabled,
            ReminderKind::Dig => self.dig_enabled,
            ReminderKind::Lobby => self.lobby_enabled,
            ReminderKind::Pet => self.pet_enabled,
        }
    }
}

#[derive(Debug, Error)]
pub enum NotificationRepositoryError {
    #[error("notification SQLite operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Clone, Debug)]
pub struct NotificationRepository {
    path: PathBuf,
}

impl NotificationRepository {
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

    pub fn get_preferences(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
    ) -> Result<ReminderPreferences, NotificationRepositoryError> {
        Ok(self
            .connection()?
            .query_row(
                "SELECT wheel_enabled,trivia_enabled,betting_enabled,
                        dig_enabled,lobby_enabled,pet_enabled
                   FROM reminder_preferences
                  WHERE discord_id=?1 AND guild_id=?2",
                params![discord_id, Self::normalize_guild_id(guild_id)],
                |row| {
                    Ok(ReminderPreferences {
                        wheel_enabled: row.get(0)?,
                        trivia_enabled: row.get(1)?,
                        betting_enabled: row.get(2)?,
                        dig_enabled: row.get(3)?,
                        lobby_enabled: row.get(4)?,
                        pet_enabled: row.get(5)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    pub fn set_preference(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
        kind: ReminderKind,
        enabled: bool,
        updated_at: i64,
    ) -> Result<(), NotificationRepositoryError> {
        // `kind` is closed and the only source for this interpolated identifier.
        let column = kind.column();
        let sql = format!(
            "INSERT INTO reminder_preferences (discord_id,guild_id,{column},updated_at)
             VALUES (?1,?2,?3,?4)
             ON CONFLICT(discord_id,guild_id) DO UPDATE SET
                 {column}=excluded.{column},updated_at=excluded.updated_at"
        );
        self.connection()?.execute(
            &sql,
            params![
                discord_id,
                Self::normalize_guild_id(guild_id),
                i64::from(enabled),
                updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn enabled_users(
        &self,
        guild_id: Option<i64>,
        kind: ReminderKind,
    ) -> Result<Vec<i64>, NotificationRepositoryError> {
        let column = kind.column();
        let sql = format!(
            "SELECT discord_id FROM reminder_preferences
             WHERE guild_id=?1 AND {column}=1 ORDER BY discord_id"
        );
        let connection = self.connection()?;
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map([Self::normalize_guild_id(guild_id)], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Insert a one-shot watch after the caller has proved DM deliverability.
    pub fn add_lobby_target_subscription(
        &self,
        subscriber_id: i64,
        target_id: i64,
        guild_id: Option<i64>,
        created_at_ns: i64,
    ) -> Result<bool, NotificationRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = transaction.execute(
            "INSERT OR IGNORE INTO lobby_target_subscriptions
                 (guild_id,target_id,subscriber_id,created_at)
             VALUES (?1,?2,?3,?4)",
            params![
                Self::normalize_guild_id(guild_id),
                target_id,
                subscriber_id,
                created_at_ns,
            ],
        )?;
        transaction.commit()?;
        Ok(inserted == 1)
    }

    pub fn has_lobby_target_subscription(
        &self,
        subscriber_id: i64,
        target_id: i64,
        guild_id: Option<i64>,
    ) -> Result<bool, NotificationRepositoryError> {
        Ok(self
            .connection()?
            .query_row(
                "SELECT 1 FROM lobby_target_subscriptions
                 WHERE guild_id=?1 AND target_id=?2 AND subscriber_id=?3",
                params![Self::normalize_guild_id(guild_id), target_id, subscriber_id,],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Atomically claim every watch that existed when the confirmed join committed.
    pub fn claim_lobby_target_subscribers(
        &self,
        target_id: i64,
        guild_id: Option<i64>,
        created_at_cutoff_ns: i64,
    ) -> Result<Vec<i64>, NotificationRepositoryError> {
        let guild_id = Self::normalize_guild_id(guild_id);
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let subscribers = {
            let mut statement = transaction.prepare(
                "SELECT subscriber_id FROM lobby_target_subscriptions
                 WHERE guild_id=?1 AND target_id=?2 AND created_at<=?3
                 ORDER BY created_at,subscriber_id",
            )?;
            let rows = statement
                .query_map(params![guild_id, target_id, created_at_cutoff_ns], |row| {
                    row.get(0)
                })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        if !subscribers.is_empty() {
            transaction.execute(
                "DELETE FROM lobby_target_subscriptions
                 WHERE guild_id=?1 AND target_id=?2 AND created_at<=?3",
                params![guild_id, target_id, created_at_cutoff_ns],
            )?;
        }
        transaction.commit()?;
        Ok(subscribers)
    }
}

#[cfg(test)]
#[path = "notifications/tests.rs"]
mod tests;
