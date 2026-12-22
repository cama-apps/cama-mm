//! One-time Neon events: a row in `neon_events` means the event already fired.

use std::path::{Path, PathBuf};

use cama_domain::clock::unix_now;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use thiserror::Error;

use crate::open_runtime_connection;

#[derive(Debug, Error)]
pub enum NeonEventRepositoryError {
    #[error("Neon event SQLite operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Clone, Debug)]
pub struct NeonEventRepository {
    path: PathBuf,
}

impl NeonEventRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    fn connection(&self) -> Result<crate::RuntimeConnection, rusqlite::Error> {
        open_runtime_connection(&self.path)
    }

    pub fn check_one_time_event(
        &self,
        discord_id: i64,
        guild_id: i64,
        event_type: &str,
    ) -> Result<bool, NeonEventRepositoryError> {
        self.connection()?
            .query_row(
                "SELECT 1 FROM neon_events
                 WHERE discord_id=?1 AND guild_id=?2
                   AND event_type=?3 AND one_time=1 LIMIT 1",
                params![discord_id, guild_id, event_type],
                |_| Ok(()),
            )
            .optional()
            .map(|row| row.is_some())
            .map_err(Into::into)
    }

    /// Claim a one-time event. Exactly one caller gets `true`: the table has no
    /// unique index, so an immediate transaction keeps concurrent claims apart.
    pub fn claim_one_time_event(
        &self,
        discord_id: i64,
        guild_id: i64,
        event_type: &str,
        layer: i64,
    ) -> Result<bool, NeonEventRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists = transaction
            .query_row(
                "SELECT 1 FROM neon_events
                 WHERE discord_id=?1 AND guild_id=?2
                   AND event_type=?3 AND one_time=1 LIMIT 1",
                params![discord_id, guild_id, event_type],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if exists {
            transaction.commit()?;
            return Ok(false);
        }
        transaction.execute(
            "INSERT INTO neon_events
             (discord_id,guild_id,event_type,layer,one_time,fired_at)
             VALUES (?1,?2,?3,?4,1,?5)",
            params![discord_id, guild_id, event_type, layer, unix_now()],
        )?;
        transaction.commit()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use tempfile::NamedTempFile;

    use super::NeonEventRepository;
    use crate::test_support::copy_migrated_database;

    #[test]
    fn concurrent_one_time_claim_has_exactly_one_winner() {
        let database = NamedTempFile::new().expect("temporary database");
        copy_migrated_database(database.path()).expect("canonical schema");
        let path = database.path().to_path_buf();
        let barrier = Arc::new(Barrier::new(3));
        let handles = (0..2)
            .map(|_| {
                let path = path.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    NeonEventRepository::new(path)
                        .claim_one_time_event(101, 202, "dig:303:bonus:wheel", 404)
                        .expect("concurrent one-time claim")
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();

        let mut results = handles
            .into_iter()
            .map(|handle| handle.join().expect("claim thread"))
            .collect::<Vec<_>>();
        results.sort_unstable();
        assert_eq!(results, vec![false, true]);
    }
}
