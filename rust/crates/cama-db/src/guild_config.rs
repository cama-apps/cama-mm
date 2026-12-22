//! SQLite implementation of the guild configuration store.

use std::path::{Path, PathBuf};

use cama_domain::dota_hosting::DotaHostingOptions;
use cama_domain::guild_config::{GuildConfig, GuildConfigStore};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use crate::open_runtime_connection;

/// Failure reading or writing guild configuration.
#[derive(Debug, thiserror::Error)]
pub enum GuildConfigRepositoryError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("invalid Dota hosting options: {0}")]
    InvalidDotaHostingOptions(String),
}

/// Repository that reads and writes Python's existing `guild_config` table.
#[derive(Clone, Debug)]
pub struct GuildConfigRepository {
    path: PathBuf,
    ai_features_default: bool,
}

impl GuildConfigRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>, ai_features_default: bool) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            ai_features_default,
        }
    }

    fn connection(&self) -> Result<crate::RuntimeConnection, rusqlite::Error> {
        open_runtime_connection(&self.path)
    }

    pub fn dota_hosting_options(
        &self,
        guild_id: i64,
    ) -> Result<DotaHostingOptions, GuildConfigRepositoryError> {
        read_dota_hosting_options(&*self.connection()?, guild_id)
    }

    /// Merge under the writer lock so concurrent changes cannot erase one another.
    pub fn update_dota_hosting_options(
        &self,
        guild_id: i64,
        patch: &DotaHostingOptions,
    ) -> Result<DotaHostingOptions, GuildConfigRepositoryError> {
        patch.validate().map_err(invalid_options)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let options = read_dota_hosting_options(&transaction, guild_id)?.merged(patch);
        options.validate().map_err(invalid_options)?;
        let json =
            serde_json::to_string(&options).map_err(|error| invalid_options(error.to_string()))?;
        transaction.execute(
            "INSERT INTO guild_config (guild_id, dota_hosting_options, ai_features_enabled) \
             VALUES (?1, ?2, NULL) \
             ON CONFLICT(guild_id) DO UPDATE SET dota_hosting_options = ?2, updated_at = CURRENT_TIMESTAMP",
            params![guild_id, json],
        )?;
        transaction.commit()?;
        Ok(options)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_auto_enrich(
        &self,
        guild_id: i64,
        enabled: bool,
    ) -> Result<(), GuildConfigRepositoryError> {
        self.connection()?.execute(
            "INSERT INTO guild_config (guild_id, auto_enrich_matches, ai_features_enabled) \
             VALUES (?1, ?2, NULL) \
             ON CONFLICT(guild_id) DO UPDATE SET auto_enrich_matches = ?2, \
             updated_at = CURRENT_TIMESTAMP",
            params![guild_id, i64::from(enabled)],
        )?;
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_ai_enabled(
        &self,
        guild_id: i64,
        enabled: bool,
    ) -> Result<(), GuildConfigRepositoryError> {
        self.connection()?.execute(
            "INSERT INTO guild_config (guild_id, ai_features_enabled) VALUES (?1, ?2) \
             ON CONFLICT(guild_id) DO UPDATE SET ai_features_enabled = ?2, \
             updated_at = CURRENT_TIMESTAMP",
            params![guild_id, i64::from(enabled)],
        )?;
        Ok(())
    }

    pub fn reset_dota_hosting_options(
        &self,
        guild_id: i64,
    ) -> Result<(), GuildConfigRepositoryError> {
        self.connection()?.execute(
            "UPDATE guild_config SET dota_hosting_options = '{}', updated_at = CURRENT_TIMESTAMP \
             WHERE guild_id = ?1",
            [guild_id],
        )?;
        Ok(())
    }
}

const fn invalid_options(message: String) -> GuildConfigRepositoryError {
    GuildConfigRepositoryError::InvalidDotaHostingOptions(message)
}

fn read_dota_hosting_options(
    connection: &Connection,
    guild_id: i64,
) -> Result<DotaHostingOptions, GuildConfigRepositoryError> {
    let json: Option<String> = connection
        .query_row(
            "SELECT dota_hosting_options FROM guild_config WHERE guild_id = ?1",
            [guild_id],
            |row| row.get(0),
        )
        .optional()?;
    let options: DotaHostingOptions = json.map_or_else(
        || Ok(DotaHostingOptions::default()),
        |json| serde_json::from_str(&json).map_err(|error| invalid_options(error.to_string())),
    )?;
    options.validate().map_err(invalid_options)?;
    Ok(options)
}

impl GuildConfigStore for GuildConfigRepository {
    type Error = GuildConfigRepositoryError;

    fn get_config(&self, guild_id: i64) -> Result<Option<GuildConfig>, Self::Error> {
        let connection = self.connection()?;
        connection
            .query_row(
                "SELECT guild_id, league_id, auto_enrich_matches, ai_features_enabled, \
                 created_at, updated_at FROM guild_config WHERE guild_id = ?1",
                [guild_id],
                |row| {
                    Ok(GuildConfig {
                        guild_id: row.get(0)?,
                        league_id: row.get(1)?,
                        auto_enrich_matches: sqlite_truthy(row, 2)?.unwrap_or(false),
                        ai_features_enabled: sqlite_truthy(row, 3)?,
                        created_at: row.get(4)?,
                        updated_at: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    fn set_league_id(&self, guild_id: i64, league_id: i64) -> Result<(), Self::Error> {
        self.connection()?.execute(
            "INSERT INTO guild_config (guild_id, league_id, ai_features_enabled) \
             VALUES (?1, ?2, NULL) \
             ON CONFLICT(guild_id) DO UPDATE SET league_id = ?2, updated_at = CURRENT_TIMESTAMP",
            params![guild_id, league_id],
        )?;
        Ok(())
    }

    fn get_league_id(&self, guild_id: i64) -> Result<Option<i64>, Self::Error> {
        self.connection()?
            .query_row(
                "SELECT league_id FROM guild_config WHERE guild_id = ?1",
                [guild_id],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(Into::into)
    }

    fn get_auto_enrich(&self, guild_id: i64) -> Result<bool, Self::Error> {
        let stored = self
            .connection()?
            .query_row(
                "SELECT auto_enrich_matches FROM guild_config WHERE guild_id = ?1",
                [guild_id],
                |row| sqlite_truthy(row, 0),
            )
            .optional()?;
        // Python defaults only a missing row to true; bool(NULL) is false.
        Ok(stored.is_none_or(|enabled| enabled.unwrap_or(false)))
    }

    fn get_ai_enabled(&self, guild_id: i64) -> Result<bool, Self::Error> {
        let stored = self
            .connection()?
            .query_row(
                "SELECT ai_features_enabled FROM guild_config WHERE guild_id = ?1",
                [guild_id],
                |row| sqlite_truthy(row, 0),
            )
            .optional()?;
        Ok(stored.flatten().unwrap_or(self.ai_features_default))
    }
}

/// Reproduce Python truthiness for dynamically typed SQLite values.
fn sqlite_truthy(row: &Row<'_>, index: usize) -> Result<Option<bool>, rusqlite::Error> {
    Ok(match row.get_ref(index)? {
        ValueRef::Null => None,
        ValueRef::Integer(value) => Some(value != 0),
        ValueRef::Real(value) => Some(value != 0.0),
        ValueRef::Text(value) | ValueRef::Blob(value) => Some(!value.is_empty()),
    })
}

#[cfg(test)]
mod tests {
    use super::{GuildConfigRepository, GuildConfigRepositoryError};
    use cama_domain::dota_hosting::{DotaHostingOptions, HostingMode};
    use cama_domain::guild_config::GuildConfigStore;
    use rusqlite::Connection;
    use tempfile::NamedTempFile;

    #[test]
    fn dota_hosting_preferences_merge_persist_and_reset_with_guild_isolation() {
        let file = NamedTempFile::new().unwrap();
        crate::schema_manager::initialize_or_migrate(file.path()).unwrap();
        let repository = GuildConfigRepository::new(file.path(), false);
        assert_eq!(
            repository.dota_hosting_options(1).unwrap(),
            DotaHostingOptions::default()
        );
        repository.set_league_id(1, 19144).unwrap();
        repository
            .update_dota_hosting_options(
                1,
                &DotaHostingOptions {
                    hosting: Some(HostingMode::Bot),
                    region: Some(31),
                    ..Default::default()
                },
            )
            .unwrap();
        let merged = repository
            .update_dota_hosting_options(
                1,
                &DotaHostingOptions {
                    hosting: Some(HostingMode::Manual),
                    tv_delay: Some(0),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(merged.region, Some(31));
        assert_eq!(merged.hosting, Some(HostingMode::Manual));
        assert_eq!(merged.tv_delay, Some(0));
        let reopened = GuildConfigRepository::new(file.path(), false);
        assert_eq!(reopened.dota_hosting_options(1).unwrap(), merged);
        assert_eq!(
            reopened.dota_hosting_options(2).unwrap(),
            DotaHostingOptions::default()
        );
        assert!(
            reopened
                .update_dota_hosting_options(
                    1,
                    &DotaHostingOptions {
                        region: Some(0),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert_eq!(reopened.dota_hosting_options(1).unwrap(), merged);
        reopened.reset_dota_hosting_options(2).unwrap();
        assert_eq!(reopened.dota_hosting_options(1).unwrap(), merged);
        reopened.reset_dota_hosting_options(1).unwrap();
        assert_eq!(
            reopened.dota_hosting_options(1).unwrap(),
            DotaHostingOptions::default()
        );
        assert_eq!(reopened.get_league_id(1).unwrap(), Some(19144));
    }

    #[test]
    fn malformed_dota_preferences_fail_closed_and_admin_reset_repairs_them() {
        let file = NamedTempFile::new().unwrap();
        crate::schema_manager::initialize_or_migrate(file.path()).unwrap();
        let connection = Connection::open(file.path()).unwrap();
        connection
            .execute(
                "INSERT INTO guild_config(guild_id,dota_hosting_options) VALUES(1,'{broken')",
                [],
            )
            .unwrap();
        let repository = GuildConfigRepository::new(file.path(), false);
        assert!(matches!(
            repository.dota_hosting_options(1),
            Err(GuildConfigRepositoryError::InvalidDotaHostingOptions(_))
        ));
        assert!(
            repository
                .update_dota_hosting_options(1, &DotaHostingOptions::default())
                .is_err()
        );
        repository.reset_dota_hosting_options(1).unwrap();
        assert_eq!(
            repository.dota_hosting_options(1).unwrap(),
            DotaHostingOptions::default()
        );
    }

    #[test]
    fn non_ai_writes_keep_the_global_ai_default_for_new_rows() {
        let file = NamedTempFile::new().unwrap();
        crate::schema_manager::initialize_or_migrate(file.path()).unwrap();
        let repository = GuildConfigRepository::new(file.path(), true);
        repository.set_league_id(1, 19144).unwrap();
        repository.set_auto_enrich(2, false).unwrap();
        repository
            .update_dota_hosting_options(3, &DotaHostingOptions::default())
            .unwrap();
        for guild_id in 1..=3 {
            assert!(repository.get_ai_enabled(guild_id).unwrap(), "{guild_id}");
            assert_eq!(
                repository
                    .get_config(guild_id)
                    .unwrap()
                    .expect("config row")
                    .ai_features_enabled,
                None,
                "{guild_id}"
            );
        }
        // An explicit choice survives later non-AI writes.
        repository.set_ai_enabled(1, false).unwrap();
        repository.set_league_id(1, 7).unwrap();
        repository.set_auto_enrich(1, true).unwrap();
        assert!(!repository.get_ai_enabled(1).unwrap());
        // Rows written before this change are not rewritten.
        let connection = Connection::open(file.path()).unwrap();
        connection
            .execute(
                "INSERT INTO guild_config(guild_id,league_id,ai_features_enabled) VALUES (4,1,0)",
                [],
            )
            .unwrap();
        repository.set_league_id(4, 2).unwrap();
        assert!(!repository.get_ai_enabled(4).unwrap());
    }

    fn repository() -> (NamedTempFile, GuildConfigRepository) {
        let file = NamedTempFile::new().expect("temporary guild config database");
        let connection = Connection::open(file.path()).expect("open guild config database");
        connection
            .execute_batch(
                "CREATE TABLE guild_config (
                    guild_id INTEGER PRIMARY KEY,
                    league_id INTEGER,
                    auto_enrich_matches INTEGER DEFAULT 1,
                    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                    updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                    ai_features_enabled INTEGER DEFAULT 0
                );",
            )
            .expect("create Python-compatible guild_config table");
        drop(connection);
        let repository = GuildConfigRepository::new(file.path(), false);
        (file, repository)
    }

    #[test]
    fn test_get_defaults_when_missing() {
        let (_file, repository) = repository();
        assert_eq!(repository.get_config(123).unwrap(), None);
        assert_eq!(repository.get_league_id(123).unwrap(), None);
        assert!(repository.get_auto_enrich(123).unwrap());
    }

    #[test]
    fn test_set_and_get_league_id() {
        let (_file, repository) = repository();
        repository.set_league_id(123, 777).unwrap();
        assert_eq!(repository.get_league_id(123).unwrap(), Some(777));
        let config = repository.get_config(123).unwrap().expect("config row");
        assert_eq!(config.guild_id, 123);
        assert_eq!(config.league_id, Some(777));
    }

    #[test]
    fn test_auto_enrich_toggle_preserves_league_id() {
        let (_file, repository) = repository();
        repository.set_league_id(55, 999).unwrap();
        repository.set_auto_enrich(55, false).unwrap();
        assert!(!repository.get_auto_enrich(55).unwrap());
        assert_eq!(
            repository
                .get_config(55)
                .unwrap()
                .expect("config row")
                .league_id,
            Some(999)
        );
        repository.set_auto_enrich(55, true).unwrap();
        assert!(repository.get_auto_enrich(55).unwrap());
    }

    #[test]
    fn test_get_config_includes_ai_features_enabled() {
        let (_file, repository) = repository();
        repository.set_ai_enabled(88, true).unwrap();
        let config = repository.get_config(88).unwrap().expect("config row");
        assert_eq!(config.ai_features_enabled, Some(true));
    }

    #[test]
    fn python_shaped_and_rust_writes_interoperate() {
        let (file, repository) = repository();
        let connection = Connection::open(file.path()).expect("open raw SQLite connection");
        connection
            .execute(
                "INSERT INTO guild_config (guild_id, league_id, auto_enrich_matches, \
                 ai_features_enabled) VALUES (1, 44, 0, NULL)",
                [],
            )
            .expect("insert Python-shaped row");
        drop(connection);

        let config = repository.get_config(1).unwrap().expect("read raw row");
        assert_eq!(config.league_id, Some(44));
        assert!(!config.auto_enrich_matches);
        assert!(!repository.get_ai_enabled(1).unwrap());

        repository.set_league_id(1, 55).unwrap();
        let connection = Connection::open(file.path()).expect("reopen raw SQLite connection");
        assert_eq!(
            connection
                .query_row(
                    "SELECT league_id FROM guild_config WHERE guild_id = 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            55
        );
    }

    #[test]
    fn legacy_dynamic_boolean_values_follow_python_truthiness() {
        let (file, repository) = repository();
        let connection = Connection::open(file.path()).expect("open raw SQLite connection");
        connection
            .execute(
                "INSERT INTO guild_config (guild_id, auto_enrich_matches, ai_features_enabled) \
                 VALUES (1, NULL, NULL), (2, 'false', ''), (3, 0.0, X'01')",
                [],
            )
            .expect("insert dynamically typed rows");
        drop(connection);

        assert!(!repository.get_auto_enrich(1).unwrap());
        assert!(!repository.get_ai_enabled(1).unwrap());
        assert!(repository.get_auto_enrich(2).unwrap());
        assert!(!repository.get_ai_enabled(2).unwrap());
        assert!(!repository.get_auto_enrich(3).unwrap());
        assert!(repository.get_ai_enabled(3).unwrap());
    }
}
