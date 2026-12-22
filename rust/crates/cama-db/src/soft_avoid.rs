//! Soft-avoid repository.
//!
//! Schema creation and migration belong to the startup schema manager. This
//! module therefore opens only an existing database, writes the existing
//! `players`, `soft_avoids`, and economy-ledger tables, and never creates or
//! migrates caller data. Purchases use a `BEGIN IMMEDIATE` boundary so two
//! concurrent attempts for one pair can produce only one debit and one
//! activation.

use std::path::{Path, PathBuf};

use rusqlite::{
    OptionalExtension, Row, Transaction, TransactionBehavior, params, params_from_iter,
};
use thiserror::Error;

use crate::open_runtime_connection;
use cama_domain::clock::unix_now;

/// Games one purchase lasts, and the most an avoid may hold.
pub const SOFT_AVOID_GAMES: i64 = 10;

/// One row of the `soft_avoids` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoftAvoid {
    pub id: i64,
    pub guild_id: i64,
    pub avoider_discord_id: i64,
    pub avoided_discord_id: i64,
    pub games_remaining: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A non-exceptional reason that an atomic purchase did not happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoftAvoidPurchaseFailureReason {
    AlreadyActive,
    InsufficientBalance,
}

/// Outcome of one atomic soft-avoid purchase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoftAvoidPurchaseResult {
    pub success: bool,
    pub reason: Option<SoftAvoidPurchaseFailureReason>,
    pub balance: i64,
    pub avoid: Option<SoftAvoid>,
}

#[derive(Debug, Error)]
pub enum SoftAvoidRepositoryError {
    #[error("Cannot create soft avoid: avoider and avoided cannot be the same player")]
    SelfAvoid,
    #[error("Soft avoid duration must be between 1 and {SOFT_AVOID_GAMES} games")]
    InvalidDuration,
    #[error("Soft avoid cost cannot be negative")]
    NegativeCost,
    #[error(
        "Registered player row not found for soft avoid buyer {avoider_id} in guild {guild_id}"
    )]
    MissingBuyer { avoider_id: i64, guild_id: i64 },
    #[error("Soft avoid debit failed after balance validation")]
    DebitFailed,
    #[error("Soft avoid purchase succeeded but activation row was not found")]
    MissingAvoidAfterPurchase,
    #[error("soft-avoid SQLite operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// Repository for the soft-avoid table and its purchase debits.
#[derive(Clone, Debug)]
pub struct SoftAvoidRepository {
    path: PathBuf,
}

impl SoftAvoidRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    /// Convert Python's nullable guild convention to its persisted sentinel.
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

    /// Atomically debit a registered player and activate one avoid.
    pub fn purchase_avoid(
        &self,
        guild_id: Option<i64>,
        avoider_id: i64,
        avoided_id: i64,
        cost: i64,
        games: i64,
    ) -> Result<SoftAvoidPurchaseResult, SoftAvoidRepositoryError> {
        validate_pair_and_games(avoider_id, avoided_id, games)?;
        if cost < 0 {
            return Err(SoftAvoidRepositoryError::NegativeCost);
        }

        let guild_id = Self::normalize_guild_id(guild_id);
        let now = unix_now();
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let balance = transaction
            .query_row(
                "SELECT COALESCE(jopacoin_balance, 0)
                 FROM players
                 WHERE discord_id = ?1 AND guild_id = ?2",
                params![avoider_id, guild_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(SoftAvoidRepositoryError::MissingBuyer {
                avoider_id,
                guild_id,
            })?;

        let existing = find_avoid(&transaction, guild_id, avoider_id, avoided_id)?;
        if existing
            .as_ref()
            .is_some_and(|avoid| avoid.games_remaining > 0)
        {
            let result = SoftAvoidPurchaseResult {
                success: false,
                reason: Some(SoftAvoidPurchaseFailureReason::AlreadyActive),
                balance,
                avoid: existing,
            };
            transaction.commit()?;
            return Ok(result);
        }
        if balance < cost {
            let result = SoftAvoidPurchaseResult {
                success: false,
                reason: Some(SoftAvoidPurchaseFailureReason::InsufficientBalance),
                balance,
                avoid: None,
            };
            transaction.commit()?;
            return Ok(result);
        }

        set_ledger_context(&transaction, avoider_id, avoided_id, cost, games)?;
        let changed = transaction.execute(
            "UPDATE players
             SET jopacoin_balance = COALESCE(jopacoin_balance, 0) - ?1,
                 updated_at = CURRENT_TIMESTAMP
             WHERE discord_id = ?2 AND guild_id = ?3
               AND COALESCE(jopacoin_balance, 0) >= ?1",
            params![cost, avoider_id, guild_id],
        )?;
        if changed == 0 {
            return Err(SoftAvoidRepositoryError::DebitFailed);
        }
        cama_db_core::credit_nonprofit(&transaction, guild_id, cost)?;
        clear_ledger_context(&transaction)?;

        transaction.execute(
            "UPDATE players
             SET lowest_balance_ever = jopacoin_balance
             WHERE discord_id = ?1 AND guild_id = ?2
               AND (lowest_balance_ever IS NULL OR jopacoin_balance < lowest_balance_ever)",
            params![avoider_id, guild_id],
        )?;

        if let Some(existing) = existing {
            transaction.execute(
                "UPDATE soft_avoids
                 SET games_remaining = ?1, updated_at = ?2
                 WHERE id = ?3",
                params![games, now, existing.id],
            )?;
        } else {
            transaction.execute(
                "INSERT INTO soft_avoids (
                     guild_id, avoider_discord_id, avoided_discord_id,
                     games_remaining, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![guild_id, avoider_id, avoided_id, games, now],
            )?;
        }

        let avoid = find_avoid(&transaction, guild_id, avoider_id, avoided_id)?
            .ok_or(SoftAvoidRepositoryError::MissingAvoidAfterPurchase)?;
        let result = SoftAvoidPurchaseResult {
            success: true,
            reason: None,
            balance: balance - cost,
            avoid: Some(avoid),
        };
        transaction.commit()?;
        Ok(result)
    }

    /// Return active avoids for which both endpoints are in `player_ids`.
    pub fn get_active_avoids_for_players(
        &self,
        guild_id: Option<i64>,
        player_ids: &[i64],
    ) -> Result<Vec<SoftAvoid>, SoftAvoidRepositoryError> {
        if player_ids.is_empty() {
            return Ok(Vec::new());
        }
        let guild_id = Self::normalize_guild_id(guild_id);
        let placeholders = std::iter::repeat_n("?", player_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT id, guild_id, avoider_discord_id, avoided_discord_id,
                    games_remaining, created_at, updated_at
             FROM soft_avoids
             WHERE guild_id = ?
               AND games_remaining > 0
               AND avoider_discord_id IN ({placeholders})
               AND avoided_discord_id IN ({placeholders})"
        );
        let parameters = std::iter::once(guild_id)
            .chain(player_ids.iter().copied())
            .chain(player_ids.iter().copied());
        let connection = self.connection()?;
        let mut statement = connection.prepare(&sql)?;
        let rows = statement
            .query_map(params_from_iter(parameters), row_to_avoid)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Return active avoids created by one player, newest timestamp first.
    pub fn get_user_avoids(
        &self,
        guild_id: Option<i64>,
        discord_id: i64,
    ) -> Result<Vec<SoftAvoid>, SoftAvoidRepositoryError> {
        let guild_id = Self::normalize_guild_id(guild_id);
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT id, guild_id, avoider_discord_id, avoided_discord_id,
                    games_remaining, created_at, updated_at
             FROM soft_avoids
             WHERE guild_id = ?1 AND avoider_discord_id = ?2 AND games_remaining > 0
             ORDER BY created_at DESC",
        )?;
        let rows = statement
            .query_map(params![guild_id, discord_id], row_to_avoid)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

fn validate_pair_and_games(
    avoider_id: i64,
    avoided_id: i64,
    games: i64,
) -> Result<(), SoftAvoidRepositoryError> {
    if avoider_id == avoided_id {
        return Err(SoftAvoidRepositoryError::SelfAvoid);
    }
    if !(1..=SOFT_AVOID_GAMES).contains(&games) {
        return Err(SoftAvoidRepositoryError::InvalidDuration);
    }
    Ok(())
}

fn find_avoid(
    transaction: &Transaction<'_>,
    guild_id: i64,
    avoider_id: i64,
    avoided_id: i64,
) -> Result<Option<SoftAvoid>, rusqlite::Error> {
    transaction
        .query_row(
            "SELECT id, guild_id, avoider_discord_id, avoided_discord_id,
                    games_remaining, created_at, updated_at
             FROM soft_avoids
             WHERE guild_id = ?1 AND avoider_discord_id = ?2 AND avoided_discord_id = ?3",
            params![guild_id, avoider_id, avoided_id],
            row_to_avoid,
        )
        .optional()
}

fn row_to_avoid(row: &Row<'_>) -> Result<SoftAvoid, rusqlite::Error> {
    Ok(SoftAvoid {
        id: row.get(0)?,
        guild_id: row.get(1)?,
        avoider_discord_id: row.get(2)?,
        avoided_discord_id: row.get(3)?,
        games_remaining: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

fn set_ledger_context(
    transaction: &Transaction<'_>,
    avoider_id: i64,
    avoided_id: i64,
    cost: i64,
    games: i64,
) -> Result<(), rusqlite::Error> {
    transaction.execute("DELETE FROM economy_ledger_context", [])?;
    transaction.execute(
        "INSERT INTO economy_ledger_context (
             id, source, actor_id, related_type, related_id, reason, metadata
         ) VALUES (1, 'soft_avoid', ?1, 'player', ?2, 'soft avoid purchase', ?3)",
        params![
            avoider_id,
            avoided_id.to_string(),
            format!(r#"{{"cost": {cost}, "games": {games}}}"#),
        ],
    )?;
    Ok(())
}

fn clear_ledger_context(transaction: &Transaction<'_>) -> Result<(), rusqlite::Error> {
    transaction.execute("DELETE FROM economy_ledger_context", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::thread;

    use rusqlite::{Connection, params};
    use tempfile::NamedTempFile;

    use super::{
        SoftAvoid, SoftAvoidPurchaseFailureReason, SoftAvoidRepository, SoftAvoidRepositoryError,
    };
    use crate::test_support::{copy_migrated_database, open_test_database};

    const GUILD: i64 = 123;
    const OTHER_GUILD: i64 = 456;
    const BUYER: i64 = 100;
    const AVOIDED: i64 = 200;

    struct Fixture {
        database: NamedTempFile,
        repository: SoftAvoidRepository,
    }

    impl Fixture {
        fn new() -> Self {
            let database = NamedTempFile::new().expect("create temporary SQLite file");
            copy_migrated_database(database.path()).expect("copy migrated database");
            let repository = SoftAvoidRepository::new(database.path());
            Self {
                database,
                repository,
            }
        }

        /// A fixture whose buyer is registered with `balance`.
        fn with_buyer(balance: i64) -> Self {
            let fixture = Self::new();
            fixture.seed_player(BUYER, GUILD, balance);
            fixture
        }

        fn connection(&self) -> Connection {
            open_test_database(self.database.path())
        }

        fn seed_player(&self, discord_id: i64, guild_id: i64, balance: i64) {
            self.connection()
                .execute(
                    "INSERT OR IGNORE INTO players (
                         discord_id, guild_id, discord_username,
                         jopacoin_balance, lowest_balance_ever
                     ) VALUES (?1, ?2, 'Buyer', ?3, ?3)",
                    params![discord_id, guild_id, balance],
                )
                .expect("seed player");
        }

        /// Buy a free avoid for a player who may not be registered yet.
        fn avoid(&self, guild_id: i64, avoider: i64, avoided: i64, games: i64) -> SoftAvoid {
            self.seed_player(avoider, guild_id, 0);
            self.repository
                .purchase_avoid(Some(guild_id), avoider, avoided, 0, games)
                .expect("purchase avoid")
                .avoid
                .expect("activated avoid")
        }

        fn active(&self, guild_id: i64, player_ids: &[i64]) -> Vec<(i64, i64, i64)> {
            self.repository
                .get_active_avoids_for_players(Some(guild_id), player_ids)
                .expect("read active avoids")
                .into_iter()
                .map(|avoid| {
                    (
                        avoid.avoider_discord_id,
                        avoid.avoided_discord_id,
                        avoid.games_remaining,
                    )
                })
                .collect()
        }

        fn balance_and_lowest(&self) -> (i64, i64) {
            self.connection()
                .query_row(
                    "SELECT jopacoin_balance, lowest_balance_ever
                     FROM players WHERE discord_id = ?1 AND guild_id = ?2",
                    params![BUYER, GUILD],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("read player balances")
        }

        /// Delta, related player, reason and metadata of each purchase debit.
        fn purchase_debits(&self) -> Vec<(i64, String, String, String)> {
            self.connection()
                .prepare(
                    "SELECT delta, related_id, reason, metadata
                     FROM economy_ledger_entries
                     WHERE guild_id = ?1 AND account_type = 'player' AND account_id = ?2
                       AND actor_id = ?2 AND source = 'soft_avoid'",
                )
                .expect("prepare soft-avoid ledger")
                .query_map([GUILD, BUYER], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
                .expect("query soft-avoid ledger")
                .collect::<Result<_, _>>()
                .expect("collect soft-avoid ledger")
        }
    }

    #[test]
    fn a_purchase_debits_once_and_writes_one_ledger_entry() {
        let fixture = Fixture::with_buyer(1_000);
        let result = fixture
            .repository
            .purchase_avoid(Some(GUILD), BUYER, AVOIDED, 250, 10)
            .unwrap();
        assert!(result.success);
        assert_eq!(result.reason, None);
        assert_eq!(result.balance, 750);
        let avoid = result.avoid.expect("activated avoid");
        assert_eq!(
            (
                avoid.guild_id,
                avoid.avoider_discord_id,
                avoid.avoided_discord_id,
                avoid.games_remaining
            ),
            (GUILD, BUYER, AVOIDED, 10)
        );
        assert_eq!(fixture.balance_and_lowest(), (750, 750));
        assert_eq!(
            fixture.purchase_debits(),
            [(
                -250,
                AVOIDED.to_string(),
                "soft avoid purchase".to_owned(),
                r#"{"cost": 250, "games": 10}"#.to_owned(),
            )]
        );
    }

    #[test]
    fn an_active_avoid_cannot_be_extended() {
        let fixture = Fixture::with_buyer(1_000);
        let first = fixture.avoid(GUILD, BUYER, AVOIDED, 4);
        let result = fixture
            .repository
            .purchase_avoid(Some(GUILD), BUYER, AVOIDED, 250, 10)
            .unwrap();
        assert!(!result.success);
        assert_eq!(
            result.reason,
            Some(SoftAvoidPurchaseFailureReason::AlreadyActive)
        );
        assert_eq!(result.avoid, Some(first));
        assert_eq!(fixture.balance_and_lowest(), (1_000, 1_000));
        assert_eq!(fixture.active(GUILD, &[BUYER, AVOIDED]), [(100, 200, 4)]);
    }

    #[test]
    fn an_expired_avoid_is_hidden_and_can_be_reactivated() {
        let fixture = Fixture::with_buyer(0);
        let first = fixture.avoid(GUILD, BUYER, AVOIDED, 1);
        fixture
            .connection()
            .execute("UPDATE soft_avoids SET games_remaining = 0", [])
            .expect("expire avoid");
        assert!(fixture.active(GUILD, &[BUYER, AVOIDED]).is_empty());
        assert!(
            fixture
                .repository
                .get_user_avoids(Some(GUILD), BUYER)
                .unwrap()
                .is_empty()
        );
        let second = fixture.avoid(GUILD, BUYER, AVOIDED, 10);
        assert_eq!((second.id, second.games_remaining), (first.id, 10));
    }

    #[test]
    fn invalid_requests_are_rejected() {
        let fixture = Fixture::with_buyer(1_000);
        let purchase = |avoided, cost, games| {
            fixture
                .repository
                .purchase_avoid(Some(GUILD), BUYER, avoided, cost, games)
                .expect_err("invalid purchase")
        };
        for games in [-1, 0, 11] {
            let error = purchase(AVOIDED, 250, games);
            assert!(matches!(error, SoftAvoidRepositoryError::InvalidDuration));
            assert!(error.to_string().contains("between 1 and 10 games"));
        }
        let error = purchase(BUYER, 250, 10);
        assert!(matches!(error, SoftAvoidRepositoryError::SelfAvoid));
        assert!(error.to_string().contains("same player"));
        assert!(matches!(
            purchase(AVOIDED, -1, 10),
            SoftAvoidRepositoryError::NegativeCost
        ));
        assert_eq!(fixture.balance_and_lowest(), (1_000, 1_000));
    }

    #[test]
    fn an_activation_failure_rolls_back_the_debit_and_ledger() {
        let fixture = Fixture::with_buyer(1_000);
        fixture
            .connection()
            .execute_batch(
                "CREATE TRIGGER fail_soft_avoid_activation
                 BEFORE INSERT ON soft_avoids
                 BEGIN
                     SELECT RAISE(ABORT, 'forced activation failure');
                 END;",
            )
            .unwrap();
        let error = fixture
            .repository
            .purchase_avoid(Some(GUILD), BUYER, AVOIDED, 250, 10)
            .expect_err("activation trigger must abort the purchase");
        assert!(matches!(error, SoftAvoidRepositoryError::Sqlite(_)));
        assert!(error.to_string().contains("forced activation failure"));
        assert_eq!(fixture.balance_and_lowest(), (1_000, 1_000));
        assert!(fixture.active(GUILD, &[BUYER, AVOIDED]).is_empty());
        assert!(fixture.purchase_debits().is_empty());
    }

    #[test]
    fn concurrent_duplicate_purchases_charge_and_activate_once() {
        let fixture = Fixture::with_buyer(1_000);
        let barrier = Barrier::new(2);
        let results = thread::scope(|scope| {
            let threads = [(); 2].map(|()| {
                scope.spawn(|| {
                    barrier.wait();
                    fixture
                        .repository
                        .purchase_avoid(Some(GUILD), BUYER, AVOIDED, 250, 10)
                        .unwrap()
                })
            });
            threads.map(|thread| thread.join().expect("purchase thread"))
        });
        assert_eq!(results.iter().filter(|result| result.success).count(), 1);
        assert!(results.iter().any(|result| {
            result.reason == Some(SoftAvoidPurchaseFailureReason::AlreadyActive)
        }));
        assert_eq!(fixture.balance_and_lowest(), (750, 750));
        assert_eq!(fixture.active(GUILD, &[BUYER, AVOIDED]), [(100, 200, 10)]);
        assert_eq!(fixture.purchase_debits().len(), 1);
    }

    #[test]
    fn an_insufficient_balance_does_not_activate_or_touch_the_lowest_balance() {
        let fixture = Fixture::with_buyer(249);
        let result = fixture
            .repository
            .purchase_avoid(Some(GUILD), BUYER, AVOIDED, 250, 10)
            .unwrap();
        assert!(!result.success);
        assert_eq!(
            result.reason,
            Some(SoftAvoidPurchaseFailureReason::InsufficientBalance)
        );
        assert_eq!((result.balance, result.avoid), (249, None));
        assert_eq!(fixture.balance_and_lowest(), (249, 249));
        assert!(fixture.active(GUILD, &[BUYER, AVOIDED]).is_empty());
        assert!(fixture.purchase_debits().is_empty());
    }

    #[test]
    fn active_avoids_need_both_players_and_are_scoped_to_the_guild() {
        let fixture = Fixture::new();
        for (avoider, avoided, games) in [(100, 200, 10), (200, 300, 5), (400, 500, 10)] {
            fixture.avoid(GUILD, avoider, avoided, games);
        }
        fixture.avoid(OTHER_GUILD, 100, 200, 3);
        assert_eq!(
            fixture.active(GUILD, &[100, 200, 300, 400]),
            [(100, 200, 10), (200, 300, 5)]
        );
        assert_eq!(fixture.active(OTHER_GUILD, &[100, 200]), [(100, 200, 3)]);
        assert!(fixture.active(GUILD, &[]).is_empty());
        assert!(fixture.active(GUILD, &[300, 400]).is_empty());

        fixture.avoid(0, 100, 200, 2);
        let global = fixture
            .repository
            .get_active_avoids_for_players(None, &[100, 200])
            .unwrap();
        assert_eq!(global.len(), 1);
        assert_eq!(global[0].guild_id, 0);
    }

    #[test]
    fn user_avoids_list_only_the_ones_that_player_bought() {
        let fixture = Fixture::new();
        for (avoider, avoided) in [(100, 200), (100, 300), (400, 100)] {
            fixture.avoid(GUILD, avoider, avoided, 5);
        }
        let avoids = fixture
            .repository
            .get_user_avoids(Some(GUILD), 100)
            .unwrap();
        assert_eq!(avoids.len(), 2);
        assert!(avoids.iter().all(|avoid| avoid.avoider_discord_id == 100));
    }
}
