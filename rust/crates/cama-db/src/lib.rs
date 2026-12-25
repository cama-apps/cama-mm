//! Shared SQLite connection, schema, migration, and audit foundation.
//!
//! The startup schema manager owns creation and migration before repository
//! construction. Repository slices depend on this crate so Cargo can compile
//! them independently while retaining one schema authority.
//!
//! # Storage conventions
//!
//! - Legacy and DM-safe tables normalize `Option<i64>` `guild_id` to `0`, while
//!   guild-only repositories require positive `guild_id` values directly.
//! - Discord-account queries generally assume real snowflakes (`discord_id > 0`);
//!   callers must not pass sentinel zero IDs into guild-scoped tables.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use thiserror::Error;

pub mod balances;
pub mod dota_host_routing;
#[doc(hidden)]
pub mod json_numeric;
pub mod ledger;
pub mod profit_deductions;
mod runtime_connection;
pub mod schema_manager;
pub mod schema_manager_contracts;
pub mod shop_purchase;
pub mod sql;
pub mod steam_identity;

#[cfg(test)]
pub(crate) use cama_db_match::core_repositories;
#[cfg(test)]
pub(crate) use cama_db_platform::low_priority_repository;
pub use runtime_connection::{RuntimeConnection, RuntimeConnectionReuse, open_runtime_connection};
#[cfg(test)]
#[allow(dead_code)]
mod test_support;

/// SQLite's INTEGER affinity keeps whole scores as integers and stores half
/// points exactly as REAL. Read scores as f64 so both representations work.
pub fn grant_exclusion_credit(
    transaction: &rusqlite::Transaction<'_>,
    guild_id: i64,
    discord_id: i64,
    points: i64,
) -> Result<(), rusqlite::Error> {
    transaction.execute(
        "UPDATE players
         SET exclusion_count = COALESCE(exclusion_count, 0) + CASE WHEN EXISTS (
             SELECT 1 FROM low_priority_state
             WHERE guild_id = ?1 AND discord_id = ?2 AND active = 1 AND wins_remaining > 0
         ) THEN ?3 * 0.5 ELSE ?3 END,
             updated_at = CURRENT_TIMESTAMP
         WHERE guild_id = ?1 AND discord_id = ?2",
        rusqlite::params![guild_id, discord_id, points],
    )?;
    Ok(())
}

/// Mark a guild's OpenSkill ratings as changed in the caller's transaction, so
/// a writer that computed ratings from an earlier read can tell they are stale.
pub fn increment_openskill_revision(
    connection: &Connection,
    guild_id: i64,
) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO openskill_rating_revisions (guild_id,revision,updated_at)
         VALUES (?1,1,CURRENT_TIMESTAMP)
         ON CONFLICT(guild_id) DO UPDATE SET
             revision=openskill_rating_revisions.revision+1,
             updated_at=CURRENT_TIMESTAMP",
        [guild_id],
    )?;
    Ok(())
}

/// The ordered migration contract embedded in the Rust runtime.
///
/// The initial manifest was exported from the retired Python runtime. Rust now
/// owns this manifest and validates it through its schema tests.
pub const EXPECTED_MIGRATIONS_TEXT: &str = include_str!("../../../schema/expected_migrations.txt");

const REQUIRED_TABLES: &[&str] = &[
    "app_kv",
    "autobet_investments",
    "bankruptcy_state",
    "bet_settlement_taxes",
    "bets",
    "deadlock_audit_events",
    "deadlock_betting_funds",
    "deadlock_betting_investments",
    "deadlock_betting_liquidity",
    "deadlock_betting_markets",
    "deadlock_economic_receipts",
    "deadlock_host_jobs",
    "deadlock_lobby_publications",
    "deadlock_matches",
    "deadlock_participants",
    "deadlock_players",
    "deadlock_queue",
    "deadlock_rating_events",
    "deadlock_ratings",
    "deadlock_wagers",
    "dig_achievements",
    "dig_actions",
    "dig_active_duels",
    "dig_artifact_registry",
    "dig_artifacts",
    "dig_boss_echoes",
    "dig_dm_memory",
    "dig_gear",
    "dig_guild_modifiers",
    "dig_inventory",
    "dig_personality",
    "dig_quests",
    "dig_weather",
    "disburse_history",
    "disburse_proposals",
    "disburse_vote_history",
    "disburse_votes",
    "dota_sessions",
    "dota_spectator_subscriptions",
    "dota_spectators",
    "double_or_nothing_spins",
    "draft_financial_effects",
    "draft_finalization_jobs",
    "duel_challenges",
    "economy_daily_events",
    "economy_daily_snapshots",
    "economy_ledger_context",
    "economy_ledger_entries",
    "economy_policy_state",
    "first_game_pool_claims",
    "first_game_pool_funding_days",
    "guild_config",
    "hostile_loss_events",
    "llm_request_attempts",
    "loan_state",
    "lobby_bait_catches",
    "lobby_baits",
    "lobby_state",
    "lobby_suspensions",
    "lobby_target_subscriptions",
    "low_priority_state",
    "mafia_actions",
    "mafia_bounties",
    "mafia_games",
    "mafia_meta",
    "mafia_optout",
    "mafia_phase_reminders",
    "mafia_players",
    "mafia_signups",
    "mana_protection_events",
    "manashop_buffs",
    "manashop_daily_uses",
    "manashop_purchases",
    "match_bans",
    "match_correction_claims",
    "match_corrections",
    "match_discovery_attempts",
    "match_draft_analysis",
    "match_gc_statistics",
    "match_participants",
    "match_predictions",
    "matches",
    "moderation_events",
    "neon_events",
    "nonprofit_fund",
    "openskill_rating_events",
    "openskill_rating_revisions",
    "openskill_replay_jobs",
    "package_deal_purchases",
    "package_deals",
    "pending_matches",
    "pet_accessories",
    "pet_brawls",
    "pet_diary_hatches",
    "pet_evolution_daily",
    "pet_keepsakes",
    "pet_refund_windows",
    "pet_stable_state",
    "pet_supplies",
    "pets",
    "player_curfew_pending_changes",
    "player_curfew_windows",
    "player_display_names",
    "player_mana",
    "player_pairings",
    "player_pool_bets",
    "player_stakes",
    "player_steam_ids",
    "player_trivia_questions",
    "player_trivia_sessions",
    "players",
    "prediction_fair_snapshots",
    "prediction_levels",
    "prediction_positions",
    "prediction_trades",
    "predictions",
    "push_notification_targets",
    "rating_history",
    "recalibration_state",
    "referrals",
    "reminder_preferences",
    "schema_migrations",
    "slow_drip_claims",
    "soft_avoids",
    "spectator_bets",
    "survey_answers",
    "survey_questions",
    "survey_recipients",
    "surveys",
    "tax_fine_cooldowns",
    "tip_transactions",
    "trivia_sessions",
    "tunnels",
    "vanity_tax_enforcements",
    "vanity_tax_exemptions",
    "wednesday_pool_claims",
    "wheel_spins",
    "wrapped_enrichment_facts",
    "wrapped_generation",
];

/// A non-mutating report of database integrity and the required Rust schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseAudit {
    pub path: PathBuf,
    pub quick_check: String,
    pub journal_mode: String,
    pub user_version: i64,
    pub applied_migration_count: usize,
    pub required_migration_count: usize,
    pub extra_historical_migrations: Vec<String>,
    pub missing_migrations: Vec<String>,
    pub missing_tables: Vec<String>,
}

// Foreign-key enforcement is deliberately not audited: it is a per-connection
// pragma that `open_runtime_connection` sets, not a property of the database
// file, so any value read here would describe the audit's own connection.
impl DatabaseAudit {
    /// Whether the database satisfies the Rust runtime's storage contract.
    #[must_use]
    pub fn is_compatible(&self) -> bool {
        self.quick_check.eq_ignore_ascii_case("ok")
            && self.journal_mode.eq_ignore_ascii_case("wal")
            && self.user_version == 0
            && self.missing_migrations.is_empty()
            && self.missing_tables.is_empty()
    }

    /// Human-readable integrity or schema issues suitable for startup logs.
    #[must_use]
    pub fn issues(&self) -> Vec<String> {
        let mut issues = Vec::new();
        if !self.quick_check.eq_ignore_ascii_case("ok") {
            issues.push(format!(
                "SQLite quick_check returned {:?}",
                self.quick_check
            ));
        }
        if !self.journal_mode.eq_ignore_ascii_case("wal") {
            issues.push(format!(
                "journal_mode is {:?}, expected WAL",
                self.journal_mode
            ));
        }
        if self.user_version != 0 {
            issues.push(format!(
                "PRAGMA user_version is {}, expected 0",
                self.user_version
            ));
        }
        if !self.missing_migrations.is_empty() {
            issues.push(format!(
                "missing migrations: {}",
                self.missing_migrations.join(", ")
            ));
        }
        if !self.missing_tables.is_empty() {
            issues.push(format!(
                "missing tables: {}",
                self.missing_tables.join(", ")
            ));
        }
        issues
    }
}

#[derive(Debug, Error)]
pub enum AuditError {
    #[error("database path does not exist or is not a file: {0}")]
    MissingDatabase(PathBuf),
    #[error("SQLite integrity/schema audit failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// Return the ordered, unique migration contract embedded in the Rust build.
#[must_use]
pub fn expected_migrations() -> Vec<&'static str> {
    EXPECTED_MIGRATIONS_TEXT
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

/// Audit an existing SQLite database for integrity and required schema state
/// without performing logical writes.
///
/// SQLite may still coordinate through an existing `-shm` sidecar when the
/// database is in WAL mode. The database itself is opened with `READ_ONLY` and
/// the connection is also placed in `query_only` mode.
pub fn audit_database(path: impl AsRef<Path>) -> Result<DatabaseAudit, AuditError> {
    let path = path.as_ref();
    if !path.is_file() {
        return Err(AuditError::MissingDatabase(path.to_path_buf()));
    }

    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_secs(5))?;
    // Enforce the canonical runtime setting despite bundled SQLite's default.
    // This is connection-local and does not mutate database contents.
    connection.pragma_update(None, "foreign_keys", false)?;
    connection.pragma_update(None, "query_only", true)?;
    audit_connection(path, &connection)
}

#[cfg(test)]
pub(crate) fn audit_test_database(path: &Path) -> Result<DatabaseAudit, AuditError> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.pragma_update(None, "foreign_keys", false)?;
    connection.pragma_update(None, "query_only", true)?;
    let mut audit = audit_connection(path, &connection)?;
    if audit.journal_mode.eq_ignore_ascii_case("memory") {
        audit.journal_mode = "wal".to_owned();
    }
    Ok(audit)
}

fn audit_connection(path: &Path, connection: &Connection) -> Result<DatabaseAudit, AuditError> {
    let quick_check = connection.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    let journal_mode = connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    let user_version = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;

    let applied_migrations = crate::sql::query_string_set(
        connection,
        "SELECT name FROM schema_migrations ORDER BY name",
    )?;
    let required_migrations: BTreeSet<String> = expected_migrations()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let missing_migrations = required_migrations
        .difference(&applied_migrations)
        .cloned()
        .collect();
    let extra_historical_migrations = applied_migrations
        .difference(&required_migrations)
        .cloned()
        .collect();

    let existing_tables = crate::sql::query_string_set(
        connection,
        "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name",
    )?;
    let missing_tables = REQUIRED_TABLES
        .iter()
        .filter(|table| !existing_tables.contains(**table))
        .map(|table| (*table).to_owned())
        .collect();

    Ok(DatabaseAudit {
        path: path.to_path_buf(),
        quick_check,
        journal_mode,
        user_version,
        applied_migration_count: applied_migrations.len(),
        required_migration_count: required_migrations.len(),
        extra_historical_migrations,
        missing_migrations,
        missing_tables,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    fn assert_runtime_connection_reuses_schema_sqlite_configuration() {
        let file = NamedTempFile::new().expect("create runtime connection database");
        crate::test_support::copy_migrated_database(file.path())
            .expect("copy runtime connection database");
        let connection = open_runtime_connection(file.path()).expect("open runtime connection");
        let journal_mode: String = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("read journal mode");
        let busy_timeout: i64 = connection
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .expect("read busy timeout");
        let foreign_keys: i64 = connection
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .expect("read foreign-key policy");
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
        assert_eq!(busy_timeout, 5_000);
        assert_eq!(foreign_keys, 0);
    }

    fn compatible_database(extra_legacy_migration: bool) -> NamedTempFile {
        let file = NamedTempFile::new().expect("create temporary SQLite file");
        let mut connection = Connection::open(file.path()).expect("open temporary SQLite database");
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE schema_migrations (
                     name TEXT PRIMARY KEY,
                     applied_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
                 );",
            )
            .expect("create compatibility migration table");
        let ddl_tx = connection
            .transaction()
            .expect("start compatibility schema transaction");
        for table in REQUIRED_TABLES {
            if *table != "schema_migrations" {
                ddl_tx
                    .execute_batch(&format!("CREATE TABLE {table} (id INTEGER PRIMARY KEY);"))
                    .expect("create required compatibility table");
            }
        }
        ddl_tx
            .commit()
            .expect("commit compatibility schema transaction");
        let transaction = connection
            .transaction()
            .expect("seed compatibility migration ledger");
        for migration in expected_migrations() {
            transaction
                .execute(
                    "INSERT INTO schema_migrations(name) VALUES (?)",
                    [migration],
                )
                .expect("insert required migration");
        }
        if extra_legacy_migration {
            transaction
                .execute(
                    "INSERT INTO schema_migrations(name) VALUES ('retired_legacy_migration')",
                    [],
                )
                .expect("insert historical migration");
        }
        transaction
            .commit()
            .expect("commit compatibility migration ledger");
        connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("checkpoint test database");
        drop(connection);
        file
    }

    #[test]
    fn current_python_schema_is_compatible() {
        let file = compatible_database(false);
        let audit = audit_database(file.path()).expect("audit compatible database");

        assert!(audit.is_compatible(), "{:?}", audit.issues());
        assert_eq!(audit.required_migration_count, expected_migrations().len());
        assert!(audit.extra_historical_migrations.is_empty());
    }

    #[test]
    fn historical_migration_rows_are_tolerated() {
        let file = compatible_database(true);
        let audit = audit_database(file.path()).expect("audit database with retired migration");

        assert!(audit.is_compatible(), "{:?}", audit.issues());
        assert_eq!(
            audit.extra_historical_migrations,
            ["retired_legacy_migration"]
        );
    }

    #[test]
    fn missing_current_migration_blocks_compatibility() {
        let file = compatible_database(false);
        let connection = Connection::open(file.path()).expect("open temporary SQLite database");
        connection
            .execute(
                "DELETE FROM schema_migrations WHERE name = ?",
                [expected_migrations()[0]],
            )
            .expect("remove one migration");
        drop(connection);

        let audit = audit_database(file.path()).expect("audit stale database");
        assert!(!audit.is_compatible());
        assert_eq!(audit.missing_migrations, [expected_migrations()[0]]);
    }

    #[test]
    fn test_repository_connection_reuses_schema_sqlite_configuration() {
        assert_runtime_connection_reuses_schema_sqlite_configuration();
    }
}
