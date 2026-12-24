use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Barrier};

use rusqlite::{Connection, params};
use tempfile::NamedTempFile;

use super::*;
use crate::core_repositories::{NewPlayer, PlayerRepository};
use crate::{audit_database, expected_migrations, open_runtime_connection};

impl MigrationReport {
    /// Whether the database was already at the current logical migration head.
    fn was_current(&self) -> bool {
        self.newly_applied.is_empty()
            && self.created_tables.is_empty()
            && self.rebuilt_tables.is_empty()
    }
}

fn empty_database() -> NamedTempFile {
    NamedTempFile::new().expect("create disposable database")
}

#[test]
fn lobby_role_preferences_inherit_legacy_roles_and_keep_overrides_on_retry() {
    use cama_domain::dota_lobby::LobbyKind;

    let db = empty_database();
    initialize_or_migrate(db.path()).unwrap();
    let conn = open_runtime_connection(db.path()).unwrap();
    conn.execute_batch(
        r#"ALTER TABLE players DROP COLUMN open_preferred_roles;
         ALTER TABLE players DROP COLUMN lowskill_preferred_roles;
         DELETE FROM schema_migrations WHERE name='add_lobby_role_preferences';
         INSERT INTO players(discord_id,guild_id,discord_username,preferred_roles)
         VALUES(1,42,'Player','["1","3"]');"#,
    )
    .unwrap();

    let upgraded = initialize_or_migrate(db.path()).unwrap();
    assert_eq!(upgraded.newly_applied, ["add_lobby_role_preferences"]);
    let players = PlayerRepository::new(db.path());
    let player = players.get_by_id(1, Some(42)).unwrap().unwrap();
    for lobby in [LobbyKind::Open, LobbyKind::LowSkill] {
        assert_eq!(lobby.preferred_roles(&player).unwrap(), &["1", "3"]);
    }

    conn.execute(
        "UPDATE players SET lowskill_preferred_roles = ?1 WHERE discord_id=1 AND guild_id=42",
        [r#"["5","4"]"#],
    )
    .unwrap();
    assert!(initialize_or_migrate(db.path()).unwrap().was_current());
    let player = players.get_by_id(1, Some(42)).unwrap().unwrap();
    assert_eq!(
        LobbyKind::Open.preferred_roles(&player).unwrap(),
        &["1", "3"]
    );
    assert_eq!(
        LobbyKind::LowSkill.preferred_roles(&player).unwrap(),
        &["5", "4"]
    );
}

#[test]
fn rating_cap_migration_preserves_historical_model_rules_on_restart() {
    let db = empty_database();
    initialize_or_migrate(db.path()).unwrap();
    let connection = open_runtime_connection(db.path()).unwrap();
    connection
        .execute_batch(
            "ALTER TABLE matches DROP COLUMN openskill_max_rating_swing;
         ALTER TABLE matches DROP COLUMN glicko_max_rating_swing;
         DELETE FROM schema_migrations WHERE name='snapshot_match_rating_caps';
         INSERT INTO matches(match_id,team1_players,team2_players) VALUES(1,'[]','[]');",
        )
        .unwrap();
    let settings = MigrationSettings::from_lookup(|key| {
        (key == "MAX_RATING_SWING_PER_GAME").then(|| "275".to_owned())
    });
    initialize_or_migrate_with_settings(db.path(), &settings).unwrap();
    initialize_or_migrate_with_settings(db.path(), &MigrationSettings::default()).unwrap();
    let caps: (f64, Option<f64>) = connection.query_row(
        "SELECT glicko_max_rating_swing, openskill_max_rating_swing FROM matches WHERE match_id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(caps, (275.0, None));
}

#[test]
fn loan_match_watermark_migrates_outstanding_loans_and_preserves_it_on_retry() {
    let db = empty_database();
    initialize_or_migrate(db.path()).unwrap();
    let conn = open_runtime_connection(db.path()).unwrap();
    if table_columns(&conn, "loan_state")
        .unwrap()
        .iter()
        .any(|c| c.name == "last_loan_match_id")
    {
        conn.execute_batch("ALTER TABLE loan_state DROP COLUMN last_loan_match_id")
            .unwrap();
    }
    conn.execute_batch("DELETE FROM schema_migrations WHERE name='add_loan_match_watermark';
        INSERT INTO matches(match_id,guild_id,team1_players,team2_players,match_date) VALUES
        (1,10,'[]','[]',datetime(1700000000,'unixepoch')), (2,20,'[]','[]',datetime(1700000000,'unixepoch')),
        (3,10,'[]','[]',datetime(1700000010,'unixepoch'));
        INSERT INTO loan_state(discord_id,guild_id,last_loan_at,outstanding_principal) VALUES
        (11,10,1699999999,10),(12,10,1700000000,20),(13,10,0,30),(14,10,NULL,40);
        INSERT INTO economy_ledger_entries(guild_id,account_type,account_id,delta,balance_before,balance_after,source,created_at)
        VALUES (10,'player',13,30,0,30,'loan',1700000005);").unwrap();
    let report = initialize_or_migrate(db.path()).unwrap();
    assert!(
        report
            .newly_applied
            .iter()
            .any(|name| name == "add_loan_match_watermark")
    );
    let marks = || {
        conn.prepare("SELECT last_loan_match_id FROM loan_state ORDER BY discord_id")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(marks(), [0, 1, 1, 3]);
    conn.execute_batch("UPDATE loan_state SET last_loan_at=1800000000")
        .unwrap();
    assert!(
        initialize_or_migrate(db.path())
            .unwrap()
            .newly_applied
            .is_empty()
    );
    assert_eq!(marks(), [0, 1, 1, 3]);
}

#[test]
fn pet_keepsakes_support_fresh_upgrade_and_retry() {
    for upgrade in [false, true] {
        let database = empty_database();
        if upgrade {
            initialize_or_migrate(database.path()).unwrap();
            open_runtime_connection(database.path()).unwrap().execute_batch(
                "DROP TABLE pet_keepsakes; DELETE FROM schema_migrations WHERE name='create_pet_keepsakes';"
            ).unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "create_pet_keepsakes")
        );
        let conn = open_runtime_connection(database.path()).unwrap();
        conn.execute(
            "INSERT INTO pet_keepsakes VALUES(1,2,3,4,'Pip','smooth_pebble',5)",
            [],
        )
        .unwrap();
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .newly_applied
                .is_empty()
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM pet_keepsakes", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(
            conn.execute(
                "INSERT INTO pet_keepsakes VALUES(1,2,3,9,'Pop','smooth_pebble',6)",
                []
            )
            .is_err()
        );
    }
}

#[test]
fn pet_diary_hatches_backfill_once_without_recording_eggs() {
    let database = empty_database();
    initialize_or_migrate(database.path()).unwrap();
    let conn = open_runtime_connection(database.path()).unwrap();
    conn.execute_batch("DROP TABLE pet_diary_hatches;
        DELETE FROM schema_migrations WHERE name='create_pet_diary_hatches';
        INSERT INTO pets(discord_id,guild_id,name,species,adopted_at,hatched_at,adopt_fee,last_fed_at,hunger_at_last_fed)
        VALUES(1,2,'Pip','common_cama',100,200,0,200,100), (3,2,'Egg','unhatched',100,9999999999,0,100,100);").unwrap();
    initialize_or_migrate(database.path()).unwrap();
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM pet_diary_hatches", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    conn.execute(
        "UPDATE pets SET hatched_at=300,name='Renamed' WHERE discord_id=1",
        [],
    )
    .unwrap();
    initialize_or_migrate(database.path()).unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT pet_name,hatched_at FROM pet_diary_hatches",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        )
        .unwrap(),
        ("Pip".to_owned(), 200)
    );
}

#[test]
fn normalized_match_date_index_supports_fresh_and_upgraded_databases() {
    let database = empty_database();
    for upgrade in [false, true] {
        if upgrade {
            open_runtime_connection(database.path())
                .unwrap()
                .execute_batch(
                    "DROP INDEX idx_matches_guild_normalized_date;
                 DELETE FROM schema_migrations WHERE name='index_guild_normalized_match_dates';",
                )
                .unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "index_guild_normalized_match_dates")
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        let plan: String = connection.query_row(
            "EXPLAIN QUERY PLAN SELECT match_id FROM matches WHERE guild_id=7
             AND datetime(match_date,'auto') BETWEEN datetime('now','-30 days') AND datetime('now')",
            [], |row| row.get(3),
        ).unwrap();
        assert!(plan.contains("idx_matches_guild_normalized_date"), "{plan}");
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .was_current()
        );
    }
}

#[test]
fn deadlock_lobby_publications_support_fresh_upgrade_and_idempotent_retry() {
    for upgrade in [false, true] {
        let database = empty_database();
        if upgrade {
            initialize_or_migrate(database.path()).unwrap();
            open_runtime_connection(database.path())
                .unwrap()
                .execute_batch(
                    "DROP TABLE deadlock_lobby_publications;
                 DELETE FROM schema_migrations WHERE name='create_deadlock_lobby_publications';",
                )
                .unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "create_deadlock_lobby_publications")
        );
        let repo = cama_db_match::deadlock::DeadlockRepository::new(database.path());
        let prepared = repo.prepare_lobby_publication(42, 420, None, 1000).unwrap();
        repo.save_lobby_message(42, &prepared, 421, 1001).unwrap();
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .was_current()
        );
        assert_eq!(
            repo.lobby_publication(42).unwrap().unwrap().message_id,
            Some(421)
        );
        assert!(audit_database(database.path()).unwrap().is_compatible());
    }
}

#[test]
fn player_display_names_support_fresh_upgrade_and_idempotent_retry() {
    for upgrade in [false, true] {
        let database = empty_database();
        if upgrade {
            initialize_or_migrate(database.path()).unwrap();
            open_runtime_connection(database.path())
                .unwrap()
                .execute_batch(
                    "DROP TABLE player_display_names;
                     DELETE FROM schema_migrations
                     WHERE name='create_player_display_names_table';",
                )
                .unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "create_player_display_names_table")
        );
        open_runtime_connection(database.path())
            .unwrap()
            .execute(
                "INSERT INTO player_display_names(discord_id,guild_id,display_name,seen_at)
                 VALUES(7,42,'Seven',1000)",
                [],
            )
            .unwrap();
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .was_current()
        );
        let stored: String = open_runtime_connection(database.path())
            .unwrap()
            .query_row(
                "SELECT display_name FROM player_display_names WHERE discord_id=7 AND guild_id=42",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, "Seven");
        assert!(audit_database(database.path()).unwrap().is_compatible());
    }
}

#[test]
fn spectator_schema_supports_fresh_upgrade_and_retry_with_durable_cleanup_intent() {
    for upgrade in [false, true] {
        let database = empty_database();
        if upgrade {
            initialize_or_migrate(database.path()).unwrap();
            open_runtime_connection(database.path())
                .unwrap()
                .execute_batch(
                    "DROP TABLE dota_spectators;
                 DROP TABLE dota_spectator_subscriptions;
                 DELETE FROM schema_migrations WHERE name='create_dota_spectators';",
                )
                .unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "create_dota_spectators")
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        connection.execute("INSERT INTO dota_spectators(guild_id,pending_match_id,marker,payload,expires_at,updated_at) VALUES(10,20,'durable-owner','{\"outbox\":[\"delete\"]}',123,100)", []).unwrap();
        connection.execute("INSERT INTO dota_spectator_subscriptions(guild_id,lobby_message_id,user_id,updated_at) VALUES(10,30,40,100)", []).unwrap();
        drop(connection);
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .was_current()
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        let saved: (String, String, i64) = connection.query_row("SELECT marker,payload,expires_at FROM dota_spectators WHERE guild_id=10 AND pending_match_id=20", [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
        assert_eq!(
            saved,
            (
                "durable-owner".into(),
                "{\"outbox\":[\"delete\"]}".into(),
                123
            )
        );
        assert_eq!(connection.query_row("SELECT user_id FROM dota_spectator_subscriptions WHERE guild_id=10 AND lobby_message_id=30", [], |row| row.get::<_, i64>(0)).unwrap(), 40);
        assert!(audit_database(database.path()).unwrap().is_compatible());
    }
}

#[test]
fn gc_statistics_schema_supports_fresh_upgrade_and_retry_without_losing_matches() {
    for upgrade in [false, true] {
        let database = empty_database();
        if upgrade {
            initialize_or_migrate(database.path()).unwrap();
            let connection = open_runtime_connection(database.path()).unwrap();
            connection.execute_batch(
                "DROP TABLE match_gc_statistics;
                 DELETE FROM schema_migrations WHERE name='create_match_gc_statistics';
                 INSERT INTO matches(match_id,guild_id,valve_match_id,team1_players,team2_players) VALUES(1,10,900,'[]','[]');"
            ).unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "create_match_gc_statistics")
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        if !upgrade {
            connection.execute("INSERT INTO matches(match_id,guild_id,valve_match_id,team1_players,team2_players) VALUES(1,10,900,'[]','[]')", []).unwrap();
        }
        connection.execute("INSERT INTO match_gc_statistics(guild_id,match_id,valve_match_id,payload_json) VALUES(10,1,900,'{\"match_id\":900}')", []).unwrap();
        assert!(
            connection
                .execute("UPDATE match_gc_statistics SET payload_json='[]'", [])
                .is_err()
        );
        assert!(
            connection
                .execute("UPDATE match_gc_statistics SET payload_json='broken'", [])
                .is_err()
        );
        drop(connection);
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .was_current()
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        let (payload, captured): (String, i64) = connection.query_row("SELECT payload_json,captured_at FROM match_gc_statistics WHERE guild_id=10 AND match_id=1", [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!(payload, "{\"match_id\":900}");
        assert!(captured > 0);
        assert!(audit_database(database.path()).unwrap().is_compatible());
    }
}

#[test]
fn guild_dota_hosting_options_supports_fresh_upgrade_and_idempotent_retry() {
    for upgrade in [false, true] {
        let database = empty_database();
        if upgrade {
            initialize_or_migrate(database.path()).unwrap();
            let connection = open_runtime_connection(database.path()).unwrap();
            connection.execute_batch(
                "ALTER TABLE guild_config DROP COLUMN dota_hosting_options;
                 DELETE FROM schema_migrations WHERE name='add_guild_dota_hosting_options';
                 INSERT INTO guild_config(guild_id,league_id,auto_enrich_matches) VALUES(10,19144,0);"
            ).unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "add_guild_dota_hosting_options")
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        if !upgrade {
            connection.execute("INSERT INTO guild_config(guild_id,league_id,auto_enrich_matches) VALUES(10,19144,0)", []).unwrap();
        }
        let values: (i64, i64, String) = connection.query_row(
            "SELECT league_id,auto_enrich_matches,dota_hosting_options FROM guild_config WHERE guild_id=10", [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        ).unwrap();
        assert_eq!(values, (19144, 0, "{}".into()));
        connection
            .execute(
                "UPDATE guild_config SET dota_hosting_options='{\"region\":31}' WHERE guild_id=10",
                [],
            )
            .unwrap();
        drop(connection);
        let retry = initialize_or_migrate(database.path()).unwrap();
        assert!(retry.was_current());
        let connection = open_runtime_connection(database.path()).unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT dota_hosting_options FROM guild_config WHERE guild_id=10",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "{\"region\":31}"
        );
        assert!(audit_database(database.path()).unwrap().is_compatible());
    }
}

#[test]
fn match_draft_analysis_schema_supports_fresh_and_upgraded_databases() {
    for upgrade in [false, true] {
        let database = empty_database();
        if upgrade {
            initialize_or_migrate(database.path()).unwrap();
            let connection = open_runtime_connection(database.path()).unwrap();
            connection
                .execute_batch(
                    "DROP TABLE match_draft_analysis;
                 DELETE FROM schema_migrations WHERE name='create_match_draft_analysis';
                 INSERT INTO matches(match_id,guild_id,valve_match_id,team1_players,team2_players)
                 VALUES (1,10,100,'[]','[]');",
                )
                .unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "create_match_draft_analysis")
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        if !upgrade {
            connection.execute("INSERT INTO matches(match_id,guild_id,valve_match_id,team1_players,team2_players) VALUES (1,10,100,'[]','[]')", []).unwrap();
        }
        connection.execute(
            "INSERT INTO match_draft_analysis(match_id,guild_id,valve_match_id,radiant_drafter_steam_id)
             VALUES(1,10,100,44)", [],
        ).unwrap();
        assert!(connection.execute(
            "UPDATE match_draft_analysis SET radiant_win_probability_bps=6166 WHERE match_id=1", [],
        ).is_err(), "partial prediction must violate the storage contract");
        drop(connection);
        let retry = initialize_or_migrate(database.path()).unwrap();
        assert!(retry.newly_applied.is_empty());
        let connection = open_runtime_connection(database.path()).unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT radiant_drafter_steam_id FROM match_draft_analysis WHERE match_id=1",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            44
        );
        assert!(audit_database(database.path()).unwrap().is_compatible());
    }
}

#[test]
fn dota_session_schema_supports_fresh_upgrade_and_idempotent_retry() {
    for upgrade in [false, true] {
        let database = empty_database();
        if upgrade {
            initialize_or_migrate(database.path()).expect("initialize legacy schema");
            let connection = open_runtime_connection(database.path()).expect("open legacy schema");
            connection
                .execute_batch(
                    "DROP TABLE dota_sessions;
                     DELETE FROM schema_migrations WHERE name='create_dota_sessions_table';",
                )
                .expect("remove Dota session migration");
        }

        let report = initialize_or_migrate(database.path()).expect("apply Dota session schema");
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "create_dota_sessions_table")
        );
        let connection = open_runtime_connection(database.path()).expect("open Dota schema");
        let columns = table_columns(&connection, "dota_sessions").expect("read Dota columns");
        assert!(columns.iter().any(|column| column.name == "account_key"));
        let table_sql: String = connection
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name='dota_sessions'",
                [],
                |row| row.get(0),
            )
            .expect("read Dota table SQL");
        assert!(table_sql.contains("needs_review"));
        let indexes = connection
            .prepare(
                "SELECT name, sql FROM sqlite_master
                 WHERE type='index' AND tbl_name='dota_sessions' AND sql IS NOT NULL ORDER BY name",
            )
            .expect("prepare Dota indexes")
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .expect("read Dota indexes")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect Dota indexes");
        assert!(indexes.iter().any(|(name, sql)| {
            name == "uq_dota_sessions_active_account" && sql.contains("needs_review")
        }));
        assert!(
            indexes
                .iter()
                .any(|(name, _)| name == "uq_dota_sessions_valve_match")
        );
        drop(connection);

        let retry = initialize_or_migrate(database.path()).expect("retry Dota schema");
        assert!(retry.newly_applied.is_empty());
        assert!(
            audit_database(database.path())
                .expect("audit Dota schema")
                .is_compatible()
        );
    }
}

fn ledger_names(path: &Path) -> BTreeSet<String> {
    let connection = Connection::open(path).expect("open migration fixture");
    let mut statement = connection
        .prepare("SELECT name FROM schema_migrations ORDER BY name")
        .expect("prepare migration ledger read");
    statement
        .query_map([], |row| row.get(0))
        .expect("read migration ledger")
        .collect::<Result<_, _>>()
        .expect("collect migration ledger")
}

fn object_signatures(path: &Path) -> Vec<(String, String, String)> {
    let connection = Connection::open(path).expect("open signature fixture");
    connection
        .prepare(
            "SELECT type, name, sql FROM sqlite_master
             WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'
             ORDER BY type, name",
        )
        .expect("prepare signature query")
        .query_map([], |row| {
            let sql: String = row.get(2)?;
            Ok((row.get(0)?, row.get(1)?, normalize_sql(&sql)))
        })
        .expect("read schema signatures")
        .collect::<Result<_, _>>()
        .expect("collect schema signatures")
}

#[test]
fn test_delivery_migrations_quarantine_legacy_claims_and_add_retry_intent() {
    let database = empty_database();
    {
        let connection = Connection::open(database.path()).expect("open legacy survey database");
        connection
            .execute_batch(
                "CREATE TABLE survey_recipients (
                   recipient_id INTEGER PRIMARY KEY,
                   survey_id INTEGER NOT NULL,
                   guild_id INTEGER NOT NULL DEFAULT 0,
                   discord_id INTEGER NOT NULL,
                   delivery_status TEXT NOT NULL,
                   attempt_count INTEGER NOT NULL,
                   claimed_at INTEGER,
                   dm_channel_id INTEGER,
                   dm_message_id INTEGER,
                   ui_channel_id INTEGER,
                   ui_message_id INTEGER,
                   controls_finalized INTEGER NOT NULL DEFAULT 0,
                   current_question_id INTEGER,
                   in_review INTEGER NOT NULL DEFAULT 0,
                   started_at INTEGER,
                   submitted_at INTEGER,
                   last_error TEXT,
                   created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL
                 );
                 INSERT INTO survey_recipients
                   (recipient_id,survey_id,guild_id,discord_id,delivery_status,
                    attempt_count,claimed_at,created_at,updated_at)
                 VALUES (1,9,10,101,'pending',2,NULL,100,123);",
            )
            .expect("seed legacy delivery row");
    }
    initialize_or_migrate(database.path()).expect("migrate legacy survey database");
    let connection = Connection::open(database.path()).expect("reopen migrated database");
    let row = connection
        .query_row(
            "SELECT delivery_status,claimed_at,receipt_checked_attempt,retry_requested
             FROM survey_recipients WHERE recipient_id=1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .expect("read migrated delivery row");
    assert_eq!(row, ("sending".to_owned(), Some(123), 0, 0));
}

#[test]
fn migration_settings_match_python_rating_environment_semantics() {
    let values = BTreeMap::from([
        ("STREAK_THRESHOLD", "5"),
        ("STREAK_MULTIPLIER_PER_GAME", "0.42"),
        ("MAX_RATING_SWING_PER_GAME", "333"),
        ("NEW_PLAYER_MMR_DISCOUNT", "725"),
        ("OPENSKILL_CALIBRATION_SIGMA_THRESHOLD", "3.25"),
        ("OPENSKILL_PERFORMANCE_STRENGTH", "0.18"),
        ("OPENSKILL_SIGMA_DECAY_GRACE_PERIOD_DAYS", "11"),
        ("OPENSKILL_SIGMA_DECAY_PER_WEEK", "1.75"),
        ("OPENSKILL_WIN_PROBABILITY_TEMPERATURE", "7.25"),
    ]);
    let settings =
        MigrationSettings::from_lookup(|name| values.get(name).map(|value| (*value).to_owned()));

    assert_eq!(settings.streak_threshold, 5);
    assert_eq!(settings.new_player_mmr_discount, 725);
    assert_eq!(settings.legacy_glicko_max_rating_swing, 333.0);
    assert_eq!(settings.openskill.max_rating_swing_per_game, Some(333.0));
    assert_eq!(settings.openskill.streak_threshold, 5);
    assert_eq!(settings.openskill.streak_multiplier_per_game, 0.42);
    assert_eq!(settings.openskill.calibration_threshold, 3.25);
    assert_eq!(settings.openskill.performance_strength, 0.18);
    assert_eq!(settings.openskill.sigma_decay_grace_period_days, 11);
    assert_eq!(settings.openskill.sigma_decay_per_week, 1.75);
    assert_eq!(settings.openskill.win_probability_temperature, 7.25);

    let invalid = MigrationSettings::from_lookup(|_| Some("not-a-number".to_owned()));
    assert_eq!(invalid, MigrationSettings::default());

    let whitespace = MigrationSettings::from_lookup(|name| match name {
        "STREAK_THRESHOLD" => Some(" 7 ".to_owned()),
        "OPENSKILL_PERFORMANCE_STRENGTH" => Some(" 0.25 ".to_owned()),
        "NEW_PLAYER_MMR_DISCOUNT" => Some(" 700 ".to_owned()),
        _ => None,
    });
    assert_eq!(whitespace.streak_threshold, 7);
    assert_eq!(whitespace.openskill.streak_threshold, 7);
    assert_eq!(whitespace.openskill.performance_strength, 0.25);
    assert_eq!(whitespace.new_player_mmr_discount, 700);
}

#[test]
fn test_streak_threshold_column_defaults_to_3_for_fresh_inserts() {
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize current schema");
    let connection = Connection::open(file.path()).expect("open threshold fixture");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match production migration connection");
    let columns = table_columns(&connection, "rating_history").expect("rating-history columns");
    let threshold = columns
        .iter()
        .find(|column| column.name == "streak_threshold")
        .expect("streak-threshold column");
    assert_eq!(threshold.default_value.as_deref(), Some("3"));

    connection
        .execute(
            "INSERT INTO players(discord_id,guild_id,discord_username)
             VALUES(98999,42,'ThresholdDefault')",
            [],
        )
        .expect("insert threshold player");
    connection
        .execute(
            "INSERT INTO rating_history(discord_id,guild_id,rating,won)
             VALUES(98999,42,1500.0,1)",
            [],
        )
        .expect("insert history without explicit threshold");
    let stored: i64 = connection
        .query_row(
            "SELECT streak_threshold FROM rating_history
             WHERE discord_id=98999 AND guild_id=42",
            [],
            |row| row.get(0),
        )
        .expect("read default threshold");
    assert_eq!(stored, 3);
}

#[test]
fn test_protection_white_shield_migration_backfills_existing_unconsumed_plains() {
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize protection fixture");
    let connection = Connection::open(file.path()).expect("open protection fixture");
    connection
        .execute(
            "INSERT INTO player_mana(
                 discord_id,guild_id,current_land,assigned_date,consumed_today,
                 white_shield_remaining
             ) VALUES(77002,42,'Plains','2033-05-18',0,0)",
            [],
        )
        .expect("insert legacy Plains row");
    connection
        .execute(
            "DELETE FROM schema_migrations
             WHERE name='add_white_shield_remaining_to_player_mana'",
            [],
        )
        .expect("make Guardian migration pending");
    drop(connection);

    initialize_or_migrate(file.path()).expect("apply Guardian backfill");
    let capacity: i64 = Connection::open(file.path())
        .expect("reopen protection fixture")
        .query_row(
            "SELECT white_shield_remaining FROM player_mana
             WHERE discord_id=77002 AND guild_id=42",
            [],
            |row| row.get(0),
        )
        .expect("read Guardian capacity");
    assert_eq!(capacity, 25);
}

#[test]
fn test_migration_backfills_pre_column_rows_with_live_config_threshold() {
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize fixture");
    let connection = Connection::open(file.path()).expect("open threshold fixture");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match production migration connection");
    connection
        .execute(
            "INSERT INTO rating_history(discord_id,rating,streak_threshold)
             VALUES(77001,1500,3)",
            [],
        )
        .expect("insert legacy history row");
    connection
        .execute(
            "DELETE FROM schema_migrations
             WHERE name='add_streak_threshold_to_rating_history'",
            [],
        )
        .expect("make threshold migration pending");
    drop(connection);

    let settings = MigrationSettings {
        streak_threshold: 4,
        openskill: OpenSkillConfig {
            streak_threshold: 4,
            ..OpenSkillConfig::default()
        },
        ..MigrationSettings::default()
    };
    initialize_or_migrate_with_settings(file.path(), &settings)
        .expect("apply live configured threshold");
    let connection = Connection::open(file.path()).expect("inspect threshold backfill");
    let threshold: i64 = connection
        .query_row(
            "SELECT streak_threshold FROM rating_history WHERE discord_id=77001",
            [],
            |row| row.get(0),
        )
        .expect("read configured threshold");
    assert_eq!(threshold, 4);
    connection
        .execute(
            "UPDATE rating_history SET streak_threshold=6 WHERE discord_id=77001",
            [],
        )
        .expect("record later historical threshold");
    drop(connection);

    initialize_or_migrate_with_settings(file.path(), &settings)
        .expect("idempotent migration rerun");
    let threshold: i64 = Connection::open(file.path())
        .expect("reopen threshold fixture")
        .query_row(
            "SELECT streak_threshold FROM rating_history WHERE discord_id=77001",
            [],
            |row| row.get(0),
        )
        .expect("read preserved threshold");
    assert_eq!(threshold, 6);
}

#[test]
fn explicit_migration_settings_drive_durable_backfills() {
    let file = empty_database();
    initialize_or_migrate_with_settings(file.path(), &MigrationSettings::default())
        .expect("initialize fixture");
    let connection = Connection::open(file.path()).expect("open initialized fixture");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match production migration connection");
    connection
        .execute(
            "INSERT INTO rating_history(discord_id,rating,streak_threshold)
             VALUES (9001,1500,3)",
            [],
        )
        .expect("insert historical rating row");
    connection
        .execute(
            "DELETE FROM schema_migrations
             WHERE name='add_streak_threshold_to_rating_history'",
            [],
        )
        .expect("make threshold backfill pending");
    drop(connection);

    let settings = MigrationSettings {
        streak_threshold: 7,
        openskill: OpenSkillConfig {
            streak_threshold: 7,
            ..OpenSkillConfig::default()
        },
        ..MigrationSettings::default()
    };
    initialize_or_migrate_with_settings(file.path(), &settings)
        .expect("apply configured threshold backfill");

    let connection = Connection::open(file.path()).expect("inspect configured backfill");
    let threshold: i64 = connection
        .query_row(
            "SELECT streak_threshold FROM rating_history WHERE discord_id=9001",
            [],
            |row| row.get(0),
        )
        .expect("read configured threshold");
    assert_eq!(threshold, 7);
}

#[test]
fn clean_database_is_initialized_without_python() {
    let file = empty_database();
    let report = initialize_or_migrate(file.path()).expect("initialize clean database in Rust");

    assert_eq!(report.previously_applied, 0);
    assert_eq!(report.newly_applied, expected_migrations());
    assert!(report.created_tables.len() > 80, "{report:?}");
    assert!(report.rebuilt_tables.is_empty());

    let audit = audit_database(file.path()).expect("audit Rust-initialized database");
    assert!(audit.is_compatible(), "{:?}", audit.issues());
    assert_eq!(
        ledger_names(file.path()),
        expected_migrations()
            .into_iter()
            .map(str::to_owned)
            .collect()
    );

    let connection = Connection::open(file.path()).expect("inspect SQLite pragmas");
    let journal_mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("read journal mode");
    let busy_timeout: i64 = connection
        .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
        .expect("read busy timeout");
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
    // Busy timeout is connection-local; initialize sets it on the migration
    // connection while a new rusqlite connection uses its own default.
    assert!(busy_timeout >= 0);
}

#[test]
fn survival_stat_migration_adds_default_and_preserves_existing_tunnel_stats() {
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize legacy-shaped fixture");
    let connection = open_runtime_connection(file.path()).expect("open fixture");
    connection
        .execute_batch(
            "ALTER TABLE tunnels DROP COLUMN stat_survival;
             DELETE FROM schema_migrations WHERE name='add_survival_stat_to_tunnels';
             INSERT INTO tunnels(
                 discord_id,guild_id,depth,stat_strength,stat_smarts,stat_stamina,stat_points
             ) VALUES(7101,42,18,2,3,4,12);",
        )
        .expect("model pre-survival database");
    drop(connection);

    let report = initialize_or_migrate(file.path()).expect("apply survival migration");
    assert_eq!(
        report.newly_applied,
        ["add_survival_stat_to_tunnels".to_owned()]
    );

    let connection = open_runtime_connection(file.path()).expect("inspect migrated fixture");
    let stats: (i64, i64, i64, i64, i64) = connection
        .query_row(
            "SELECT stat_strength,stat_smarts,stat_stamina,stat_survival,stat_points
             FROM tunnels WHERE discord_id=7101 AND guild_id=42",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .expect("read migrated tunnel stats");
    assert_eq!(stats, (2, 3, 4, 0, 12));
    assert!(
        audit_database(file.path())
            .expect("audit migrated fixture")
            .is_compatible()
    );
}

#[test]
fn initialize_is_idempotent_and_keeps_historical_ledger_rows() {
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize fixture");
    let connection = Connection::open(file.path()).expect("open initialized fixture");
    connection
        .execute(
            "INSERT INTO schema_migrations(name, applied_at)
             VALUES ('retired_pre_cutover_experiment', '2024-01-02 03:04:05')",
            [],
        )
        .expect("insert historical migration");
    drop(connection);

    let signatures_before = object_signatures(file.path());
    let report = initialize_or_migrate(file.path()).expect("repeat initialization");

    assert!(report.was_current(), "{report:?}");
    assert_eq!(
        report.historical_extra_migrations,
        ["retired_pre_cutover_experiment"]
    );
    assert_eq!(signatures_before, object_signatures(file.path()));
    assert!(ledger_names(file.path()).contains("retired_pre_cutover_experiment"));
}

#[test]
fn pet_stable_migration_activates_the_legacy_living_pet_and_preserves_dead_rows() {
    let file = empty_database();
    let connection = Connection::open(file.path()).expect("open legacy pet fixture");
    connection
        .execute_batch(
            "CREATE TABLE pets (
                 pet_id INTEGER PRIMARY KEY AUTOINCREMENT,
                 discord_id INTEGER NOT NULL,
                 guild_id INTEGER NOT NULL,
                 name TEXT NOT NULL,
                 species TEXT NOT NULL,
                 adopted_at INTEGER NOT NULL,
                 hatched_at INTEGER NOT NULL,
                 adopt_fee INTEGER NOT NULL,
                 last_fed_at INTEGER NOT NULL,
                 hunger_at_last_fed INTEGER NOT NULL,
                 died_at INTEGER
             );
             CREATE UNIQUE INDEX idx_pets_one_alive
                 ON pets(discord_id,guild_id) WHERE died_at IS NULL;
             INSERT INTO pets
                 (pet_id,discord_id,guild_id,name,species,adopted_at,hatched_at,
                  adopt_fee,last_fed_at,hunger_at_last_fed,died_at)
             VALUES
                 (1,101,202,'Living','common_cama',100,200,20,200,100,NULL),
                 (2,101,202,'Memorial','common_cama',10,20,20,20,0,90);",
        )
        .expect("seed legacy pet rows");
    drop(connection);

    initialize_or_migrate(file.path()).expect("migrate legacy pets into the stable model");

    let connection = Connection::open(file.path()).expect("inspect migrated pets");
    let states = connection
        .prepare("SELECT pet_id,is_active,stabled_at FROM pets ORDER BY pet_id")
        .expect("prepare migrated pet states")
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })
        .expect("read migrated pet states")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect migrated pet states");
    assert_eq!(states, vec![(1, 1, None), (2, 0, None)]);
    assert!(table_exists(&connection, "pet_stable_state").expect("stable state table exists"));
    let active_index: String = connection
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='index' AND name='idx_pets_one_active'",
            [],
            |row| row.get(0),
        )
        .expect("active-pet uniqueness index");
    assert!(active_index.contains("is_active = 1"));
}

#[test]
fn base_schema_snapshot_reaches_head_and_preserves_rows_and_extra_columns() {
    let file = empty_database();
    let connection = Connection::open(file.path()).expect("open legacy fixture");
    connection
        .execute_batch(
            "CREATE TABLE players (
                 discord_id INTEGER PRIMARY KEY,
                 discord_username TEXT NOT NULL,
                 steam_id INTEGER,
                 created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                 legacy_note TEXT
             );
             CREATE TABLE matches (
                 match_id INTEGER PRIMARY KEY AUTOINCREMENT,
                 team1_players TEXT NOT NULL,
                 team2_players TEXT NOT NULL,
                 winning_team INTEGER,
                 match_date TIMESTAMP DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE match_participants (
                 match_id INTEGER,
                 discord_id INTEGER,
                 team_number INTEGER,
                 won BOOLEAN,
                 side TEXT,
                 PRIMARY KEY(match_id, discord_id)
             );
             CREATE TABLE rating_history (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 discord_id INTEGER,
                 rating REAL,
                 match_id INTEGER,
                 timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE match_predictions (
                 match_id INTEGER PRIMARY KEY,
                 radiant_rating REAL,
                 dire_rating REAL,
                 radiant_rd REAL,
                 dire_rd REAL,
                 expected_radiant_win_prob REAL,
                 timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP
             );",
        )
        .expect("create historical base schema");
    connection
        .execute(
            "INSERT INTO players(
                 discord_id, discord_username, steam_id, created_at, legacy_note
             ) VALUES (?1, 'legacy-player', 7654321, '2024-02-03 04:05:06', 'retain me')",
            [101_i64],
        )
        .expect("insert historical player");
    connection
        .execute(
            "INSERT INTO matches(
                 match_id, team1_players, team2_players, winning_team, match_date
             ) VALUES (7, '[101]', '[202]', NULL, '2024-02-04 05:06:07')",
            [],
        )
        .expect("insert historical match");
    connection
        .execute(
            "INSERT INTO match_participants(match_id, discord_id, team_number, won, side)
             VALUES (7, 101, 1, 1, 'radiant')",
            [],
        )
        .expect("insert historical participant");
    drop(connection);

    let report = initialize_or_migrate(file.path()).expect("migrate historical base schema");
    assert!(report.rebuilt_tables.contains(&"players".to_owned()));
    assert!(report.rebuilt_tables.contains(&"matches".to_owned()));

    let connection = Connection::open(file.path()).expect("inspect migrated historical data");
    let player: (String, i64, Option<String>, String) = connection
        .query_row(
            "SELECT discord_username, guild_id, last_match_date, legacy_note
             FROM players WHERE discord_id=101 AND guild_id=0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("read preserved player");
    assert_eq!(
        player,
        (
            "legacy-player".to_owned(),
            0,
            Some("2024-02-03 04:05:06".to_owned()),
            "retain me".to_owned()
        )
    );
    let steam_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM player_steam_ids
             WHERE discord_id=101 AND steam_id=7654321 AND is_primary=1",
            [],
            |row| row.get(0),
        )
        .expect("read migrated Steam ID");
    assert_eq!(steam_count, 1);
    let participant_guild: i64 = connection
        .query_row(
            "SELECT guild_id FROM match_participants
             WHERE match_id=7 AND discord_id=101",
            [],
            |row| row.get(0),
        )
        .expect("read migrated participant");
    assert_eq!(participant_guild, 0);
    drop(connection);

    let audit = audit_database(file.path()).expect("audit migrated historical fixture");
    assert!(audit.is_compatible(), "{:?}", audit.issues());
}

#[test]
fn failed_pending_batch_rolls_back_and_retry_succeeds() {
    let file = empty_database();
    let error = initialize_or_migrate_inner(file.path(), &MigrationSettings::default(), Some(3))
        .expect_err("inject migration interruption");
    assert!(matches!(error, SchemaMigrationError::InjectedFailure(3)));

    let connection = Connection::open(file.path()).expect("inspect rolled-back fixture");
    let ledger_count: i64 = connection
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .expect("count ledger rows");
    let leaked_tables: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type='table' AND name!='schema_migrations'",
            [],
            |row| row.get(0),
        )
        .expect("count rolled-back schema objects");
    assert_eq!(ledger_count, 0);
    assert_eq!(leaked_tables, 0);
    drop(connection);

    let retry = initialize_or_migrate(file.path()).expect("retry complete migration batch");
    assert_eq!(retry.newly_applied.len(), expected_migrations().len());
    assert!(
        audit_database(file.path())
            .expect("audit retry result")
            .is_compatible()
    );
}

#[test]
fn interrupted_legacy_rebuilds_merge_old_and_live_rows() {
    let file = empty_database();
    let connection = Connection::open(file.path()).expect("open interrupted rebuild fixture");
    connection
        .execute_batch(
            "CREATE TABLE pending_matches_old (
                 guild_id INTEGER PRIMARY KEY,
                 payload TEXT NOT NULL,
                 updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE pending_matches (
                 pending_match_id INTEGER PRIMARY KEY AUTOINCREMENT,
                 guild_id INTEGER NOT NULL,
                 payload TEXT NOT NULL,
                 created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                 updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
             );
             INSERT INTO pending_matches_old(guild_id, payload, updated_at)
             VALUES (10, 'old-pending', '2024-01-01 00:00:00');
             INSERT INTO pending_matches(guild_id, payload, updated_at)
             VALUES (20, 'live-pending', '2024-01-02 00:00:00');

             CREATE TABLE dig_boss_echoes_old (
                 guild_id INTEGER NOT NULL,
                 depth INTEGER NOT NULL,
                 killer_discord_id INTEGER NOT NULL,
                 weakened_until INTEGER NOT NULL,
                 PRIMARY KEY (guild_id, depth)
             );
             CREATE TABLE dig_boss_echoes (
                 guild_id INTEGER NOT NULL,
                 boss_id TEXT NOT NULL,
                 depth INTEGER NOT NULL,
                 killer_discord_id INTEGER NOT NULL,
                 weakened_until INTEGER NOT NULL,
                 PRIMARY KEY (guild_id, boss_id)
             );
             INSERT INTO dig_boss_echoes_old
             VALUES (10, 25, 101, 1001);
             INSERT INTO dig_boss_echoes
             VALUES (20, 'crystalia', 50, 202, 2002);",
        )
        .expect("create both halves of interrupted rebuilds");
    drop(connection);

    initialize_or_migrate(file.path()).expect("resume interrupted rebuilds");

    let connection = Connection::open(file.path()).expect("inspect recovered rebuilds");
    let pending_rows: Vec<(i64, String)> = connection
        .prepare("SELECT guild_id, payload FROM pending_matches ORDER BY guild_id")
        .expect("prepare pending row query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("read pending rows")
        .collect::<Result<_, _>>()
        .expect("collect pending rows");
    assert_eq!(
        pending_rows,
        vec![
            (10, "old-pending".to_owned()),
            (20, "live-pending".to_owned())
        ]
    );
    let echo_rows: Vec<(i64, String, i64)> = connection
        .prepare(
            "SELECT guild_id, boss_id, weakened_until
             FROM dig_boss_echoes ORDER BY guild_id",
        )
        .expect("prepare echo row query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("read echo rows")
        .collect::<Result<_, _>>()
        .expect("collect echo rows");
    assert_eq!(
        echo_rows,
        vec![
            (10, "grothak".to_owned(), 1001),
            (20, "crystalia".to_owned(), 2002)
        ]
    );
    assert!(!table_exists(&connection, "pending_matches_old").expect("query old pending table"));
    assert!(!table_exists(&connection, "dig_boss_echoes_old").expect("query old echo table"));
}

#[test]
fn concurrent_initializers_serialize_one_pending_batch() {
    let file = empty_database();
    let path = file.path().to_path_buf();
    let barrier = Arc::new(Barrier::new(2));
    let reports = std::thread::scope(|scope| {
        let handles = (0..2)
            .map(|_| {
                let path = path.clone();
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    initialize_or_migrate(path).expect("concurrent initializer")
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("initializer thread"))
            .collect::<Vec<_>>()
    });

    assert_eq!(
        reports
            .iter()
            .filter(|report| !report.newly_applied.is_empty())
            .count(),
        1
    );
    assert_eq!(
        reports
            .iter()
            .map(|report| report.previously_applied)
            .sum::<usize>(),
        expected_migrations().len()
    );
    assert!(
        audit_database(file.path())
            .expect("audit concurrently initialized database")
            .is_compatible()
    );
}

fn assert_close(left: f64, right: f64, tolerance: f64, label: &str) {
    assert!(
        (left - right).abs() <= tolerance,
        "{label}: Rust={left:.17}, Python={right:.17}"
    );
}

fn v4_streak_replay_snapshot(path: &Path) -> (Vec<String>, Vec<String>, Vec<String>) {
    let connection = Connection::open(path).expect("open v4 replay snapshot");
    let players = connection
        .prepare(
            "SELECT discord_id,os_mu,os_sigma,os_rating_version,os_algorithm_fingerprint
             FROM players WHERE guild_id=42 AND discord_id BETWEEN 99000 AND 99009
             ORDER BY discord_id",
        )
        .expect("prepare v4 players")
        .query_map([], |row| {
            Ok(format!(
                "{}|{:.17}|{:.17}|{}|{}",
                row.get::<_, i64>(0)?,
                row.get::<_, f64>(1)?,
                row.get::<_, f64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?
            ))
        })
        .expect("read v4 players")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect v4 players");
    let history = connection
        .prepare(
            "SELECT match_id,discord_id,os_mu_before,os_mu_after,
                    os_sigma_before,os_sigma_after,os_algorithm_version,
                    os_algorithm_fingerprint,streak_multiplier_per_game
             FROM rating_history
             WHERE guild_id=42 AND match_id BETWEEN 99100 AND 99103
             ORDER BY match_id,discord_id",
        )
        .expect("prepare v4 history")
        .query_map([], |row| {
            Ok(format!(
                "{}|{}|{:.17}|{:.17}|{:.17}|{:.17}|{}|{}|{:.17}",
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, f64>(2)?,
                row.get::<_, f64>(3)?,
                row.get::<_, f64>(4)?,
                row.get::<_, f64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, f64>(8)?
            ))
        })
        .expect("read v4 history")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect v4 history");
    let predictions = connection
        .prepare(
            "SELECT match_id,openskill_algorithm_version,
                    openskill_algorithm_fingerprint,openskill_radiant_win_prob,
                    openskill_raw_radiant_win_prob
             FROM match_predictions WHERE match_id BETWEEN 99100 AND 99103
             ORDER BY match_id",
        )
        .expect("prepare v4 predictions")
        .query_map([], |row| {
            Ok(format!(
                "{}|{}|{}|{:.17}|{:.17}",
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, f64>(3)?,
                row.get::<_, f64>(4)?
            ))
        })
        .expect("read v4 predictions")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect v4 predictions");
    (players, history, predictions)
}

#[test]
fn test_v4_migration_replays_recorded_streak_rates_idempotently() {
    const GUILD: i64 = 42;
    const MIGRATION: &str = "openskill_v4_streak_replay";
    let player_ids = (99_000..99_010).collect::<Vec<_>>();
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize current schema");
    let connection = Connection::open(file.path()).expect("open v4 replay fixture");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match production migration connection");
    for &player_id in &player_ids {
        connection
            .execute(
                "INSERT INTO players(
                     discord_id,guild_id,discord_username,initial_mmr,
                     os_mu,os_sigma,os_rating_version
                 ) VALUES(?1,?2,?3,3000,999,1,3)",
                params![player_id, GUILD, format!("StreakReplay{player_id}")],
            )
            .expect("insert v3 replay player");
    }
    for (offset, streak_rate) in [0.10, 0.10, 0.10, 0.30].into_iter().enumerate() {
        let match_id = 99_100 + i64::try_from(offset).expect("small match offset");
        let match_date = format!("2026-01-0{} 00:00:00", offset + 1);
        connection
            .execute(
                "INSERT INTO matches(
                     match_id,guild_id,team1_players,team2_players,
                     winning_team,match_date
                 ) VALUES(?1,?2,?3,?4,1,?5)",
                params![
                    match_id,
                    GUILD,
                    serde_json::to_string(&player_ids[..5]).unwrap(),
                    serde_json::to_string(&player_ids[5..]).unwrap(),
                    match_date
                ],
            )
            .expect("insert replay match");
        for (index, &player_id) in player_ids.iter().enumerate() {
            let team_number = if index < 5 { 1 } else { 2 };
            let won = i64::from(team_number == 1);
            connection
                .execute(
                    "INSERT INTO match_participants(
                         match_id,guild_id,discord_id,team_number,won
                     ) VALUES(?1,?2,?3,?4,?5)",
                    params![match_id, GUILD, player_id, team_number, won],
                )
                .expect("insert replay participant");
            connection
                .execute(
                    "INSERT INTO rating_history(
                         discord_id,guild_id,match_id,timestamp,team_number,won,
                         os_mu_before,os_mu_after,os_sigma_before,os_sigma_after,
                         os_algorithm_version,streak_multiplier_per_game
                     ) VALUES(?1,?2,?3,?4,?5,?6,999,999,1,1,3,?7)",
                    params![
                        player_id,
                        GUILD,
                        match_id,
                        match_date,
                        team_number,
                        won,
                        streak_rate
                    ],
                )
                .expect("insert replay history");
        }
    }
    connection
        .execute("DELETE FROM schema_migrations WHERE name=?1", [MIGRATION])
        .expect("make v4 replay pending");
    drop(connection);

    initialize_or_migrate(file.path()).expect("run v4 streak replay");
    let first = v4_streak_replay_snapshot(file.path());
    assert_eq!(first.0.len(), 10);
    assert_eq!(first.1.len(), 40);
    assert_eq!(first.2.len(), 4);
    assert!(
        first
            .0
            .iter()
            .all(|row| !row.contains("|999.00000000000000000|"))
    );
    let connection = Connection::open(file.path()).expect("inspect v4 replay marker");
    assert!(
        connection
            .query_row(
                "SELECT 1 FROM schema_migrations WHERE name=?1",
                [MIGRATION],
                |_| Ok(())
            )
            .is_ok()
    );
    connection
        .execute("DELETE FROM schema_migrations WHERE name=?1", [MIGRATION])
        .expect("repeat v4 replay");
    drop(connection);

    initialize_or_migrate(file.path()).expect("repeat v4 streak replay");
    assert_eq!(v4_streak_replay_snapshot(file.path()), first);
}

#[test]
fn test_registration_after_v5_upgrade_stamps_current_algorithm_identity() {
    const GUILD: i64 = 987_654_321;
    const LEGACY_PLAYER: i64 = 99_498;
    const NEW_PLAYER: i64 = 99_499;
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize current schema");
    let connection = Connection::open(file.path()).expect("open v5 registration fixture");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match production migration connection");
    connection
        .execute(
            "INSERT INTO players (
                 discord_id,guild_id,discord_username,initial_mmr,
                 os_mu,os_sigma,os_rating_version
             ) VALUES (?1,?2,'LegacyV4Player',3000,25,8.333,4)",
            params![LEGACY_PLAYER, GUILD],
        )
        .expect("insert legacy v4 player");
    connection
        .execute_batch(
            "ALTER TABLE players RENAME COLUMN os_rating_version TO replaced_rating_version;
             ALTER TABLE players ADD COLUMN os_rating_version INTEGER NOT NULL DEFAULT 3;
             ALTER TABLE players DROP COLUMN replaced_rating_version;",
        )
        .expect("simulate legacy algorithm-version default");
    connection
        .execute(
            "UPDATE players
             SET os_rating_version=4,
                 os_algorithm_fingerprint='legacy-v4-fingerprint'
             WHERE discord_id=?1 AND guild_id=?2",
            params![LEGACY_PLAYER, GUILD],
        )
        .expect("restore legacy player identity");
    connection
        .execute(
            "DELETE FROM schema_migrations
             WHERE name='openskill_v5_gain_multiplier_replay'",
            [],
        )
        .expect("make v5 migration pending");
    drop(connection);

    initialize_or_migrate(file.path()).expect("upgrade through v5 replay");
    PlayerRepository::new(file.path())
        .add(&NewPlayer::new(
            NEW_PLAYER,
            "RegisteredAfterV5",
            Some(GUILD),
        ))
        .expect("register post-upgrade player");

    let identity: (i64, String) = Connection::open(file.path())
        .expect("open upgraded registration fixture")
        .query_row(
            "SELECT os_rating_version,os_algorithm_fingerprint
             FROM players WHERE discord_id=?1 AND guild_id=?2",
            params![NEW_PLAYER, GUILD],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("load post-upgrade identity");
    assert_eq!(identity.0, OPENSKILL_ALGORITHM_VERSION);
    assert_eq!(
        identity.1,
        CamaOpenSkillSystem::default().algorithm_fingerprint()
    );
}

#[test]
fn test_v5_migration_replays_recorded_gain_multipliers() {
    const GUILD: i64 = 987_654_321;
    const MATCH_ID: i64 = 99_600;
    let player_ids = (99_500..99_510).collect::<Vec<_>>();
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize current schema");
    let connection = Connection::open(file.path()).expect("open v5 replay fixture");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match production migration connection");
    for &player_id in &player_ids {
        connection
            .execute(
                "INSERT INTO players (
                     discord_id,guild_id,discord_username,initial_mmr,
                     os_mu,os_sigma,os_rating_version
                 ) VALUES (?1,?2,?3,3000,999,1,4)",
                params![player_id, GUILD, format!("GainReplay{player_id}")],
            )
            .expect("insert legacy replay player");
    }
    connection
        .execute(
            "INSERT INTO matches (
                 match_id,guild_id,team1_players,team2_players,
                 winning_team,match_date
             ) VALUES (?1,?2,?3,?4,1,'2026-08-10 12:00:00')",
            params![
                MATCH_ID,
                GUILD,
                serde_json::to_string(&player_ids[..5]).unwrap(),
                serde_json::to_string(&player_ids[5..]).unwrap()
            ],
        )
        .expect("insert legacy replay match");
    for (index, &player_id) in player_ids.iter().enumerate() {
        let team_number = if index < 5 { 1 } else { 2 };
        let won = i64::from(team_number == 1);
        let multiplier = if player_id == player_ids[0] {
            1.10
        } else {
            1.0
        };
        connection
            .execute(
                "INSERT INTO match_participants (
                     match_id,guild_id,discord_id,team_number,won
                 ) VALUES (?1,?2,?3,?4,?5)",
                params![MATCH_ID, GUILD, player_id, team_number, won],
            )
            .expect("insert legacy replay participant");
        connection
            .execute(
                "INSERT INTO rating_history (
                     discord_id,guild_id,match_id,timestamp,team_number,won,
                     os_mu_before,os_mu_after,os_sigma_before,os_sigma_after,
                     os_algorithm_version,low_priority_gain_multiplier
                 ) VALUES (
                     ?1,?2,?3,'2026-08-10 12:00:00',?4,?5,
                     999,999,1,1,4,?6
                 )",
                params![player_id, GUILD, MATCH_ID, team_number, won, multiplier],
            )
            .expect("insert legacy replay history");
    }
    connection
        .execute(
            "DELETE FROM schema_migrations
             WHERE name='openskill_v5_gain_multiplier_replay'",
            [],
        )
        .expect("make v5 replay pending");
    drop(connection);

    initialize_or_migrate(file.path()).expect("run v5 gain-multiplier replay");
    let connection = Connection::open(file.path()).expect("inspect v5 replay");
    assert!(
        connection
            .query_row(
                "SELECT 1 FROM schema_migrations
                 WHERE name='openskill_v5_gain_multiplier_replay'",
                [],
                |_| Ok(()),
            )
            .is_ok()
    );
    let history = connection
        .prepare(
            "SELECT discord_id,os_mu_before,os_mu_after,
                    os_algorithm_version,os_algorithm_fingerprint,
                    low_priority_gain_multiplier
             FROM rating_history
             WHERE guild_id=?1 AND match_id=?2 ORDER BY discord_id",
        )
        .expect("prepare v5 history read")
        .query_map(params![GUILD, MATCH_ID], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, f64>(1)?,
                row.get::<_, f64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, f64>(5)?,
            ))
        })
        .expect("read v5 replay history")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect v5 replay history");
    assert_eq!(history.len(), 10);
    let target = &history[0];
    let peer = &history[1];
    assert_close(target.5, 1.10, 1.0e-12, "target gain multiplier");
    assert_close(peer.5, 1.0, 1.0e-12, "peer gain multiplier");
    assert_close(
        target.2 - target.1,
        (peer.2 - peer.1) * 1.10,
        1.0e-12,
        "positive gain replay",
    );
    assert!(
        history
            .iter()
            .all(|row| { row.3 == OPENSKILL_ALGORITHM_VERSION && !row.4.is_empty() })
    );
}

#[test]
fn migration_report_records_manifest_order() {
    let file = empty_database();
    let report = initialize_or_migrate(file.path()).expect("initialize manifest fixture");
    assert_eq!(report.newly_applied, expected_migrations());

    let connection = Connection::open(file.path()).expect("inspect applied rows");
    let final_name: String = connection
        .query_row(
            "SELECT name FROM schema_migrations ORDER BY rowid DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .expect("read final ledger row");
    assert_eq!(final_name, expected_migrations().last().copied().unwrap());

    let application_time_count: i64 = connection
        .query_row(
            "SELECT COUNT(DISTINCT applied_at) FROM schema_migrations",
            params![],
            |row| row.get(0),
        )
        .expect("count ledger timestamps");
    assert_eq!(application_time_count, 1);
}

#[test]
fn discovery_diagnostics_are_append_only_and_valve_ids_are_unique_per_guild() {
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize discovery schema fixture");
    let connection = Connection::open(file.path()).expect("open discovery schema fixture");
    connection
        .execute_batch(
            "INSERT INTO matches(match_id,team1_players,team2_players,guild_id,valve_match_id)
                 VALUES (1,'[]','[]',7,9001);
             INSERT INTO matches(match_id,team1_players,team2_players,guild_id,valve_match_id)
                 VALUES (2,'[]','[]',8,9001);
             INSERT INTO match_discovery_attempts(
                 guild_id,internal_match_id,dry_run,status,selected_valve_match_id,
                 players_with_steam_id,candidate_count,diagnostics_json,attempted_at
             ) VALUES (7,1,0,'discovered',9001,10,2,'{\"final_reason\":\"validated\"}',1234);",
        )
        .expect("seed discovery diagnostics");

    assert!(
        connection
            .execute(
                "INSERT INTO matches(match_id,team1_players,team2_players,guild_id,valve_match_id)
                 VALUES (3,'[]','[]',7,9001)",
                [],
            )
            .is_err(),
        "one Valve match must not own two internal matches in the same guild"
    );
    assert!(
        connection
            .execute(
                "UPDATE match_discovery_attempts SET status='changed' WHERE attempt_id=1",
                [],
            )
            .is_err(),
        "diagnostic rows must not be mutable"
    );
    assert!(
        connection
            .execute(
                "DELETE FROM match_discovery_attempts WHERE attempt_id=1",
                [],
            )
            .is_err(),
        "diagnostic rows must not be deletable"
    );
}

#[test]
fn discovery_unique_valve_migration_reports_legacy_duplicates() {
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize duplicate fixture");
    // Named rather than positional: this guard is not tied to being the last
    // ledger entry, and appending a later migration must not silently disarm
    // the duplicate check this test exercises.
    let final_migration = "create_match_discovery_attempts_and_unique_valve_ids";
    assert!(
        expected_migrations().contains(&final_migration),
        "duplicate-guard migration must remain in the ledger"
    );
    let connection = Connection::open(file.path()).expect("open duplicate fixture");
    connection
        .execute_batch(
            "DROP INDEX uq_matches_guild_valve_match;
             INSERT INTO matches(match_id,team1_players,team2_players,guild_id,valve_match_id)
                 VALUES (11,'[]','[]',7,9001),(12,'[]','[]',7,9001);",
        )
        .expect("simulate legacy duplicate Valve ownership");
    connection
        .execute(
            "DELETE FROM schema_migrations WHERE name=?1",
            [final_migration],
        )
        .expect("mark discovery migration pending");
    drop(connection);

    let error = initialize_or_migrate(file.path()).expect_err("duplicate migration must stop");
    let message = error.to_string();
    assert!(message.contains("Valve match 9001"), "{message}");
    assert!(message.contains("11,12"), "{message}");
}

fn matches_without_guild_id_fixture(path: &Path, rows: &str) {
    let connection = Connection::open(path).expect("open pre-guild matches fixture");
    connection
        .execute_batch(&format!(
            "CREATE TABLE matches (
                 match_id INTEGER PRIMARY KEY AUTOINCREMENT,
                 team1_players TEXT NOT NULL,
                 team2_players TEXT NOT NULL,
                 winning_team INTEGER,
                 match_date TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                 valve_match_id INTEGER
             );
             INSERT INTO matches(match_id,team1_players,team2_players,valve_match_id)
             VALUES {rows};"
        ))
        .expect("seed matches predating the guild_id column");
}

#[test]
fn valve_duplicate_guard_migrates_matches_frozen_before_guild_id_column() {
    let file = empty_database();
    matches_without_guild_id_fixture(
        file.path(),
        "(11,'[]','[]',9001),(12,'[]','[]',9002),(13,'[]','[]',NULL)",
    );

    initialize_or_migrate(file.path()).expect("migrate matches without a guild_id column");

    let connection = Connection::open(file.path()).expect("inspect migrated matches");
    let rows: Vec<(i64, i64, Option<i64>)> = connection
        .prepare("SELECT match_id, guild_id, valve_match_id FROM matches ORDER BY match_id")
        .expect("prepare migrated match query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("read migrated matches")
        .collect::<Result<_, _>>()
        .expect("collect migrated matches");
    assert_eq!(
        rows,
        vec![(11, 0, Some(9001)), (12, 0, Some(9002)), (13, 0, None)]
    );
    drop(connection);
    let audit = audit_database(file.path()).expect("audit migrated pre-guild fixture");
    assert!(audit.is_compatible(), "{:?}", audit.issues());
}

#[test]
fn valve_duplicate_guard_reports_duplicates_in_matches_without_guild_id_column() {
    let file = empty_database();
    matches_without_guild_id_fixture(file.path(), "(11,'[]','[]',9001),(12,'[]','[]',9001)");

    let error =
        initialize_or_migrate(file.path()).expect_err("duplicate Valve IDs must stop migration");
    assert!(matches!(
        error,
        SchemaMigrationError::DuplicateValveMatchIds(_)
    ));
    let message = error.to_string();
    assert!(message.contains("guild 0"), "{message}");
    assert!(message.contains("Valve match 9001"), "{message}");
    assert!(message.contains("11,12"), "{message}");
}

const LEGACY_PUSH_TABLE_SQL: &str = "CREATE TABLE push_notification_targets (
     discord_id         INTEGER NOT NULL,
     guild_id           INTEGER NOT NULL DEFAULT 0,
     ntfy_server        TEXT NOT NULL,
     ntfy_topic         TEXT NOT NULL,
     readycheck_enabled INTEGER NOT NULL DEFAULT 1,
     lobby_enabled      INTEGER NOT NULL DEFAULT 1,
     updated_at         INTEGER NOT NULL DEFAULT 0,
     PRIMARY KEY (discord_id, guild_id)
 );";

fn push_notification_table_sql(path: &Path) -> String {
    let sql: String = Connection::open(path)
        .expect("open push table shape fixture")
        .query_row(
            "SELECT sql FROM sqlite_master
             WHERE type='table' AND name='push_notification_targets'",
            [],
            |row| row.get(0),
        )
        .expect("read push table SQL");
    normalize_sql(&sql)
}

fn fresh_push_notification_table_sql() -> String {
    let fresh = empty_database();
    initialize_or_migrate(fresh.path()).expect("initialize fresh comparison database");
    push_notification_table_sql(fresh.path())
}

fn push_notification_rows(path: &Path) -> Vec<(i64, Option<String>, i64, i64, i64, i64)> {
    Connection::open(path)
        .expect("open push target row fixture")
        .prepare(
            "SELECT discord_id,ntfy_topic,readycheck_enabled,match_started_enabled,
                    dm_readycheck_enabled,dm_match_started_enabled
             FROM push_notification_targets ORDER BY discord_id",
        )
        .expect("prepare push target row query")
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .expect("read push target rows")
        .collect::<Result<_, _>>()
        .expect("collect push target rows")
}

#[test]
fn push_notification_converge_nulls_free_form_topics_and_preserves_preferences() {
    const SURVIVOR_TOPIC: &str = "cama-000000000000000000000000000000000000000000000002";
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize current schema");
    let connection = Connection::open(file.path()).expect("open legacy push fixture");
    connection
        .execute_batch(&format!(
            "DROP TABLE push_notification_targets;
             {LEGACY_PUSH_TABLE_SQL}
             INSERT INTO push_notification_targets
                 (discord_id,guild_id,ntfy_server,ntfy_topic,
                  readycheck_enabled,lobby_enabled,updated_at)
             VALUES
                 (1,42,'https://ntfy.sh','my custom phone topic',1,1,100),
                 (2,42,'https://ntfy.example','{SURVIVOR_TOPIC}',1,0,200);
             DELETE FROM schema_migrations
              WHERE name IN ('rename_push_notification_lobby_to_match_started',
                             'add_push_notification_direct_message_channel',
                             'converge_legacy_push_notification_targets');"
        ))
        .expect("seed 1692e956-era push notification table");
    drop(connection);

    initialize_or_migrate(file.path()).expect("migrate legacy push notification targets");

    let expected_rows = vec![
        (1, None, 1, 1, 0, 0),
        (2, Some(SURVIVOR_TOPIC.to_owned()), 1, 0, 0, 0),
    ];
    assert_eq!(
        push_notification_rows(file.path()),
        expected_rows,
        "free-form topics are cleared to NULL with preferences kept; the opt-out survives"
    );
    assert_eq!(
        push_notification_table_sql(file.path()),
        fresh_push_notification_table_sql(),
        "the upgraded table must be shaped exactly like a fresh database"
    );
    let audit = audit_database(file.path()).expect("audit upgraded push fixture");
    assert!(audit.is_compatible(), "{:?}", audit.issues());

    Connection::open(file.path())
        .expect("reopen for idempotent rerun")
        .execute(
            "DELETE FROM schema_migrations
             WHERE name='converge_legacy_push_notification_targets'",
            [],
        )
        .expect("make the converge migration pending again");
    initialize_or_migrate(file.path()).expect("idempotent push migration rerun");
    assert_eq!(push_notification_rows(file.path()), expected_rows);
}

#[test]
fn push_notification_converge_repairs_databases_migrated_without_conversion() {
    const TOPIC_A: &str = "cama-00000000000000000000000000000000000000000000000a";
    const TOPIC_B: &str = "cama-00000000000000000000000000000000000000000000000b";
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize current schema");
    let connection = Connection::open(file.path()).expect("open remnant push fixture");
    // An origin/main-era binary consumed the rename ledger entry through the
    // generic rebuild: the canonical columns exist, match_started_enabled was
    // backfilled to DEFAULT 1, and ntfy_server/lobby_enabled survive as extra
    // columns (NULL on rows written after that migration).
    connection
        .execute_batch(&format!(
            "ALTER TABLE push_notification_targets ADD COLUMN ntfy_server TEXT;
             ALTER TABLE push_notification_targets ADD COLUMN lobby_enabled INTEGER;
             INSERT INTO push_notification_targets
                 (discord_id,guild_id,ntfy_topic,readycheck_enabled,match_started_enabled,
                  dm_readycheck_enabled,dm_match_started_enabled,updated_at,
                  ntfy_server,lobby_enabled)
             VALUES
                 (1,42,'{TOPIC_A}',1,1,0,0,100,'https://ntfy.sh',0),
                 (2,42,'{TOPIC_B}',1,0,1,0,200,NULL,NULL);
             DELETE FROM schema_migrations
              WHERE name='converge_legacy_push_notification_targets';"
        ))
        .expect("seed remnant-column push notification table");
    drop(connection);

    initialize_or_migrate(file.path()).expect("converge remnant push notification table");

    assert_eq!(
        push_notification_rows(file.path()),
        vec![
            (1, Some(TOPIC_A.to_owned()), 1, 0, 0, 0),
            (2, Some(TOPIC_B.to_owned()), 1, 0, 1, 0),
        ],
        "the remnant lobby opt-out is restored and a post-remnant row keeps its live preference"
    );
    assert_eq!(
        push_notification_table_sql(file.path()),
        fresh_push_notification_table_sql(),
        "the remnant columns must be gone"
    );
    let audit = audit_database(file.path()).expect("audit converged remnant fixture");
    assert!(audit.is_compatible(), "{:?}", audit.issues());
}

#[test]
fn push_notification_migrations_apply_from_pre_push_notification_snapshot() {
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize current schema");
    let connection = Connection::open(file.path()).expect("open pre-push snapshot fixture");
    connection
        .execute_batch(
            "DROP TABLE push_notification_targets;
             DELETE FROM schema_migrations
              WHERE name IN ('create_push_notification_targets_table',
                             'rename_push_notification_lobby_to_match_started',
                             'add_push_notification_direct_message_channel');",
        )
        .expect("simulate a database predating push notifications");
    drop(connection);

    let report = initialize_or_migrate(file.path()).expect("apply all push migrations");
    for name in [
        "create_push_notification_targets_table",
        "rename_push_notification_lobby_to_match_started",
        "add_push_notification_direct_message_channel",
    ] {
        assert!(
            report.newly_applied.iter().any(|applied| applied == name),
            "{name} must be applied: {report:?}"
        );
    }
    assert!(
        report
            .created_tables
            .contains(&"push_notification_targets".to_owned()),
        "{report:?}"
    );
    assert_eq!(
        push_notification_table_sql(file.path()),
        fresh_push_notification_table_sql()
    );
    let audit = audit_database(file.path()).expect("audit pre-push snapshot upgrade");
    assert!(audit.is_compatible(), "{:?}", audit.issues());
}

#[test]
fn normalize_boss_progress_flat_to_nested_rewrites_flat_statuses_idempotently() {
    fn boss_progress(path: &Path) -> serde_json::Value {
        let raw: String = Connection::open(path)
            .expect("open boss progress fixture")
            .query_row(
                "SELECT boss_progress FROM tunnels WHERE discord_id=7 AND guild_id=42",
                [],
                |row| row.get(0),
            )
            .expect("read boss progress");
        serde_json::from_str(&raw).expect("parse boss progress JSON")
    }
    fn make_normalize_pending(path: &Path) {
        Connection::open(path)
            .expect("reopen boss progress fixture")
            .execute(
                "DELETE FROM schema_migrations
                 WHERE name='normalize_boss_progress_flat_to_nested'",
                [],
            )
            .expect("make flat-to-nested migration pending");
    }

    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize boss progress fixture");
    let connection = Connection::open(file.path()).expect("open boss progress fixture");
    connection
        .execute(
            "INSERT INTO tunnels(
                 discord_id,guild_id,depth,max_depth,total_digs,luminosity,
                 total_jc_earned,paid_digs_today,pickaxe_tier,boss_progress)
             VALUES (7,42,30,30,5,100,50,0,1,'{\"25\":\"defeated\",\"50\":\"active\"}')",
            [],
        )
        .expect("seed flat legacy boss progress");
    drop(connection);
    make_normalize_pending(file.path());

    initialize_or_migrate(file.path()).expect("normalize flat boss progress");
    let nested = boss_progress(file.path());
    assert_eq!(
        nested,
        serde_json::json!({"25": {"status": "defeated"}, "50": {"status": "active"}})
    );

    make_normalize_pending(file.path());
    initialize_or_migrate(file.path()).expect("idempotent flat-to-nested rerun");
    assert_eq!(boss_progress(file.path()), nested);
}

#[test]
fn bet_settlement_bankruptcy_penalty_column_upgrades_existing_rows_and_defaults_to_zero() {
    fn has_penalty_column(connection: &Connection) -> bool {
        connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('bet_settlement_taxes')
                 WHERE name='bankruptcy_penalty'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("inspect bet_settlement_taxes columns")
            > 0
    }
    fn withholdings(connection: &Connection) -> (i64, i64, i64) {
        connection
            .query_row(
                "SELECT vanity_tax,low_priority_tax,bankruptcy_penalty
                 FROM bet_settlement_taxes WHERE match_id=?1 AND guild_id=?2 AND discord_id=?3",
                params![9_001_i64, 77_i64, 4_242_i64],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("read settlement withholdings")
    }

    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize bet settlement fixture");
    let connection = Connection::open(file.path()).expect("open bet settlement fixture");
    assert!(
        has_penalty_column(&connection),
        "a freshly migrated database must already carry the column"
    );

    // Simulate a database whose settlement rows predate the bankruptcy share.
    connection
        .execute(
            "INSERT INTO bet_settlement_taxes(match_id,guild_id,discord_id,vanity_tax,low_priority_tax)
             VALUES (?1,?2,?3,10,5)",
            params![9_001_i64, 77_i64, 4_242_i64],
        )
        .expect("seed pre-migration settlement row");
    connection
        .execute_batch("ALTER TABLE bet_settlement_taxes DROP COLUMN bankruptcy_penalty")
        .expect("simulate a database predating the bankruptcy column");
    assert!(!has_penalty_column(&connection));
    drop(connection);

    initialize_or_migrate(file.path()).expect("upgrade restores the bankruptcy column");
    let connection = Connection::open(file.path()).expect("reopen upgraded fixture");
    assert!(
        has_penalty_column(&connection),
        "upgrading must add the column"
    );
    assert_eq!(
        withholdings(&connection),
        (10, 5, 0),
        "the rebuild must preserve the taxes and default the bankruptcy share to zero"
    );
    drop(connection);

    initialize_or_migrate(file.path()).expect("re-running the migration is idempotent");
    let connection = Connection::open(file.path()).expect("reopen after idempotent retry");
    assert!(has_penalty_column(&connection));
    assert_eq!(withholdings(&connection), (10, 5, 0));
}

#[test]
fn auto_buy_grappling_hook_column_upgrades_existing_tunnels_and_defaults_off() {
    fn has_hook_column(connection: &Connection) -> bool {
        connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('tunnels')
                 WHERE name='auto_buy_grappling_hook'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("inspect tunnels columns")
            > 0
    }
    fn hook_setting(connection: &Connection) -> i64 {
        connection
            .query_row(
                "SELECT auto_buy_grappling_hook FROM tunnels
                 WHERE discord_id=?1 AND guild_id=?2",
                params![4_242_i64, 77_i64],
                |row| row.get(0),
            )
            .expect("read grappling-hook setting")
    }

    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize grappling-hook fixture");
    let connection = Connection::open(file.path()).expect("open grappling-hook fixture");
    assert!(
        has_hook_column(&connection),
        "a freshly migrated database must already carry the column"
    );

    // Simulate a database written before the column existed, holding a tunnel
    // whose other auto-buy settings are already switched on.
    connection
        .execute(
            "INSERT INTO tunnels(
                 discord_id,guild_id,depth,max_depth,total_digs,luminosity,
                 total_jc_earned,paid_digs_today,pickaxe_tier,
                 auto_buy_torch,auto_buy_hard_hat)
             VALUES (?1,?2,7,9,3,100,50,0,1,1,1)",
            params![4_242_i64, 77_i64],
        )
        .expect("seed pre-migration tunnel");
    connection
        .execute_batch(
            "ALTER TABLE tunnels DROP COLUMN auto_buy_grappling_hook;
             DELETE FROM schema_migrations WHERE name='add_dig_auto_buy_grappling_hook';",
        )
        .expect("simulate a database predating the grappling-hook column");
    assert!(!has_hook_column(&connection));
    drop(connection);

    initialize_or_migrate(file.path()).expect("upgrade restores the grappling-hook column");

    let connection = Connection::open(file.path()).expect("reopen upgraded fixture");
    assert!(
        has_hook_column(&connection),
        "upgrading must add the column"
    );
    let (torch, hard_hat, depth): (i64, i64, i64) = connection
        .query_row(
            "SELECT auto_buy_torch,auto_buy_hard_hat,depth FROM tunnels
             WHERE discord_id=?1 AND guild_id=?2",
            params![4_242_i64, 77_i64],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read upgraded tunnel");
    assert_eq!(
        (torch, hard_hat, depth),
        (1, 1, 7),
        "the rebuild must preserve existing tunnel state"
    );
    assert_eq!(
        hook_setting(&connection),
        0,
        "an existing miner must not be opted into buying grappling hooks"
    );
    drop(connection);

    initialize_or_migrate(file.path()).expect("re-running the migration is idempotent");
    let connection = Connection::open(file.path()).expect("reopen after idempotent retry");
    assert!(has_hook_column(&connection));
    assert_eq!(hook_setting(&connection), 0);
}

#[test]
fn death_activated_pet_id_column_upgrades_existing_pets_and_defaults_null() {
    fn has_activation_column(connection: &Connection) -> bool {
        connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('pets')
                 WHERE name='death_activated_pet_id'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("inspect pets columns")
            > 0
    }
    fn dead_pet_state(connection: &Connection) -> (String, Option<i64>, Option<i64>) {
        connection
            .query_row(
                "SELECT name, died_at, death_activated_pet_id FROM pets WHERE pet_id=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("read migrated dead pet")
    }

    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize death-activation fixture");
    let connection = Connection::open(file.path()).expect("open death-activation fixture");
    assert!(
        has_activation_column(&connection),
        "a freshly migrated database must already carry the column"
    );

    // Simulate a database written before the column existed, holding an
    // unannounced death and the stabled pet its claim promoted.
    connection
        .execute_batch(
            "ALTER TABLE pets DROP COLUMN death_activated_pet_id;
             DELETE FROM schema_migrations WHERE name='add_pet_death_activated_pet_id';",
        )
        .expect("simulate a database predating the death-activation column");
    assert!(!has_activation_column(&connection));
    connection
        .execute_batch(
            "INSERT INTO pets
                 (pet_id,discord_id,guild_id,name,species,adopted_at,hatched_at,
                  adopt_fee,last_fed_at,hunger_at_last_fed,died_at,is_active,stabled_at)
             VALUES
                 (1,101,202,'Departed','common_cama',100,200,20,200,100,900,0,NULL),
                 (2,101,202,'Heir','common_cama',100,200,20,200,100,NULL,1,NULL);",
        )
        .expect("seed pre-migration pet rows");
    drop(connection);

    initialize_or_migrate(file.path()).expect("upgrade restores the death-activation column");

    let connection = Connection::open(file.path()).expect("reopen upgraded fixture");
    assert!(
        has_activation_column(&connection),
        "upgrading must add the column"
    );
    assert_eq!(
        dead_pet_state(&connection),
        ("Departed".to_owned(), Some(900), None),
        "the rebuild must preserve the legacy death and record no activation"
    );
    let ledger: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations
             WHERE name='add_pet_death_activated_pet_id'",
            [],
            |row| row.get(0),
        )
        .expect("read migration ledger");
    assert_eq!(ledger, 1);
    drop(connection);

    initialize_or_migrate(file.path()).expect("re-running the migration is idempotent");
    let connection = Connection::open(file.path()).expect("reopen after idempotent retry");
    assert!(has_activation_column(&connection));
    assert_eq!(
        dead_pet_state(&connection),
        ("Departed".to_owned(), Some(900), None)
    );
}

#[test]
fn match_ban_migration_uses_python_numeric_projection() {
    assert!(json_false_or_zero(&serde_json::json!(false)));
    assert!(json_false_or_zero(&serde_json::json!(0.0)));
    assert!(!json_false_or_zero(&serde_json::json!("0")));
    assert_eq!(json_ban_integer(&serde_json::json!(1.9)), Some(1));
    assert_eq!(json_ban_integer(&serde_json::json!(" 7_400 ")), Some(7_400));
    assert_eq!(json_ban_integer(&serde_json::json!(true)), None);
}

#[test]
fn test_low_priority_reason_visibility_defaults_off_for_rows_migrated_from_the_old_schema() {
    let file = empty_database();
    let connection = Connection::open(file.path()).expect("open legacy low-priority fixture");
    connection
        .execute_batch(
            "CREATE TABLE low_priority_state (
                 discord_id             INTEGER NOT NULL,
                 guild_id               INTEGER NOT NULL DEFAULT 0,
                 wins_required          INTEGER NOT NULL DEFAULT 3,
                 wins_remaining         INTEGER NOT NULL DEFAULT 3,
                 start_pending_match_id INTEGER,
                 active                 INTEGER NOT NULL DEFAULT 1,
                 reason                 TEXT,
                 set_by                 INTEGER NOT NULL,
                 removed_by             INTEGER,
                 removed_reason         TEXT,
                 created_at             TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                 updated_at             TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                 PRIMARY KEY (discord_id, guild_id)
             );
             INSERT INTO low_priority_state(
                 discord_id,guild_id,wins_required,wins_remaining,active,reason,set_by
             ) VALUES(7,42,3,2,1,'reported by Bob',900);",
        )
        .expect("seed a row authored before the reason was player-facing");
    drop(connection);

    initialize_or_migrate(file.path()).expect("migrate the legacy low-priority table");

    let connection = Connection::open(file.path()).expect("reopen migrated fixture");
    let (reason, visible): (String, i64) = connection
        .query_row(
            "SELECT reason, reason_player_visible FROM low_priority_state
             WHERE discord_id=7 AND guild_id=42",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("legacy row survives the migration");
    assert_eq!(reason, "reported by Bob", "the audit trail is preserved");
    assert_eq!(
        visible, 0,
        "a reason written under the admin-only contract stays admin-only"
    );
    assert!(ledger_names(file.path()).contains("add_low_priority_reason_player_visibility"));
}

#[test]
fn test_low_priority_reason_visibility_is_set_for_assignments_written_by_rust() {
    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize current schema");
    let repository = crate::low_priority_repository::LowPriorityRepository::new(file.path());
    let mut input = crate::low_priority_repository::SetLowPriorityInput::new(
        7,
        Some(42),
        900,
        Some("repeated abandons".to_owned()),
    );
    input.wins_required = crate::low_priority_repository::PythonIntegerInput::Integer(3);

    // The authoring surface opts in; the repository does not decide for it.
    let defaulted = repository.set_low_priority(&input).expect("assign");
    assert!(
        !defaulted.reason_player_visible,
        "a caller that never saw the player-facing option description must not          have its reason disclosed"
    );

    input.reason_player_visible = true;
    let opted_in = repository.set_low_priority(&input).expect("reassign");
    assert!(
        opted_in.reason_player_visible,
        "a reason typed under the new option description is the player's to read"
    );
}

#[test]
fn default_boss_risk_supports_fresh_upgrade_and_idempotent_retry() {
    for upgrade in [false, true] {
        let database = empty_database();
        if upgrade {
            initialize_or_migrate(database.path()).unwrap();
            let connection = Connection::open(database.path()).unwrap();
            connection
                .execute_batch(
                    "INSERT INTO tunnels(discord_id,guild_id,depth,auto_buy_torch)
                 VALUES (4242,77,15,1);
                 ALTER TABLE tunnels DROP COLUMN default_boss_risk;
                 DELETE FROM schema_migrations WHERE name='add_dig_default_boss_risk';",
                )
                .unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "add_dig_default_boss_risk")
        );
        let connection = Connection::open(database.path()).unwrap();
        if !upgrade {
            connection.execute_batch("INSERT INTO tunnels(discord_id,guild_id,depth,auto_buy_torch) VALUES (4242,77,15,1);").unwrap();
        }
        let state: (Option<String>, i64, i64) = connection.query_row(
            "SELECT default_boss_risk,depth,auto_buy_torch FROM tunnels WHERE discord_id=4242 AND guild_id=77",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(state, (None, 15, 1));
        for risk in ["cautious", "bold", "reckless"] {
            connection
                .execute("UPDATE tunnels SET default_boss_risk=?1", [risk])
                .unwrap();
        }
        assert!(
            connection
                .execute("UPDATE tunnels SET default_boss_risk='invalid'", [])
                .is_err()
        );
        drop(connection);
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .newly_applied
                .is_empty()
        );
        let stored: Option<String> = Connection::open(database.path())
            .unwrap()
            .query_row(
                "SELECT default_boss_risk FROM tunnels WHERE discord_id=4242 AND guild_id=77",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored.as_deref(), Some("reckless"));
    }
}

fn query_plan(connection: &Connection, sql: &str) -> String {
    let mut statement = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .expect("explain query");
    let parameter_count = statement.parameter_count();
    statement
        .query_map(
            rusqlite::params_from_iter(std::iter::repeat_n(1_i64, parameter_count)),
            |row| row.get::<_, String>(3),
        )
        .expect("query plan rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("query plan text")
        .join("\n")
}

#[test]
fn yearly_spin_windows_use_time_range_indexes_after_install_and_upgrade() {
    let file = empty_database();
    for upgrade in [false, true] {
        if upgrade {
            Connection::open(file.path()).unwrap().execute_batch(
                "DROP INDEX idx_don_guild_player_time;
                 DELETE FROM schema_migrations WHERE name='index_double_or_nothing_player_history';",
            ).unwrap();
        }
        initialize_or_migrate(file.path()).unwrap();
        let db = Connection::open(file.path()).unwrap();
        for (table, index) in [
            ("wheel_spins", "idx_wheel_spins_guild_player_time"),
            ("double_or_nothing_spins", "idx_don_guild_player_time"),
        ] {
            let plan = query_plan(
                &db,
                &format!(
                    "SELECT * FROM {table} WHERE discord_id=?1 AND guild_id=?2 AND spin_time BETWEEN ?3 AND ?4 ORDER BY spin_time, spin_id"
                ),
            );
            assert!(
                plan.contains(index)
                    && plan.contains("spin_time>")
                    && !plan.contains("TEMP B-TREE"),
                "{plan}"
            );
        }
        assert!(initialize_or_migrate(file.path()).unwrap().was_current());
    }
}

fn insert_pending_match(connection: &Connection) -> i64 {
    connection
        .execute(
            "INSERT INTO pending_matches(guild_id,payload) VALUES (1,'{}')",
            [],
        )
        .expect("insert pending match");
    connection.last_insert_rowid()
}

#[test]
fn table_rebuild_keeps_the_autoincrement_high_water_mark() {
    // Both an emptied table (whose sequence row DROP TABLE deletes outright)
    // and one whose newest rows were deleted must keep issuing fresh ids.
    for surviving in [0_i64, 3] {
        let database = empty_database();
        initialize_or_migrate(database.path()).unwrap();
        let connection = open_runtime_connection(database.path()).unwrap();
        for expected in 1..=5 {
            assert_eq!(insert_pending_match(&connection), expected);
        }
        connection
            .execute(
                "DELETE FROM pending_matches WHERE pending_match_id>?1",
                [surviving],
            )
            .unwrap();
        // The pre-completion-key shape forces the historical rebuild.
        connection
            .execute_batch(
                "DROP INDEX idx_pending_matches_completion_key;
                 ALTER TABLE pending_matches DROP COLUMN completion_key;",
            )
            .unwrap();
        drop(connection);

        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .rebuilt_tables
                .contains(&"pending_matches".to_owned()),
            "{report:?}"
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        assert_eq!(
            insert_pending_match(&connection),
            6,
            "a rebuild must never reissue a deleted pending match id"
        );
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM pending_matches", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            surviving + 1
        );
        drop(connection);
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .was_current()
        );
    }
}

#[test]
fn pending_match_high_water_mark_restore_covers_durable_references() {
    let references = [
        (
            "INSERT INTO matches(team1_players,team2_players,guild_id,pending_match_id)
             VALUES ('[]','[]',1,41)",
            41,
        ),
        (
            "INSERT INTO app_kv(guild_id,key,value) VALUES (1,'pending-abort:42','{}')",
            42,
        ),
        (
            "INSERT INTO app_kv(guild_id,key,value)
             VALUES (0,'dota_host_withdrawn:9:43','true')",
            43,
        ),
        (
            "INSERT INTO app_kv(guild_id,key,value)
             VALUES (1,'draft:state','{\"active\":false,\"pending_match_id\":44}')",
            44,
        ),
        (
            "INSERT INTO economy_ledger_entries(
                 guild_id,account_type,account_id,delta,balance_before,balance_after,
                 source,related_type,related_id
             ) VALUES (1,'player',5,1,0,1,'bet_settlement','pending_match','45')",
            45,
        ),
        (
            "INSERT INTO low_priority_state(discord_id,guild_id,start_pending_match_id,set_by)
             VALUES (5,1,46,9)",
            46,
        ),
    ];
    for (reference, highest) in references {
        let database = empty_database();
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "restore_pending_match_id_high_water_mark")
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        assert_eq!(
            insert_pending_match(&connection),
            1,
            "a fresh database starts at the first id"
        );
        // A rebuild made before sequence preservation left the counter at
        // the largest surviving pending row while older references remain.
        connection
            .execute_batch(&format!(
                "{reference};
                 DELETE FROM schema_migrations
                 WHERE name='restore_pending_match_id_high_water_mark';"
            ))
            .unwrap();
        drop(connection);

        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "restore_pending_match_id_high_water_mark")
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        assert_eq!(
            insert_pending_match(&connection),
            highest + 1,
            "{reference}"
        );
        drop(connection);
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .was_current()
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        assert_eq!(
            insert_pending_match(&connection),
            highest + 2,
            "the retry must not lower the counter"
        );
    }
}

/// Change a column's declared type in place, as an older release would have
/// left it, so the next startup must rebuild the table.
fn redeclare_column(path: &Path, table: &str, from: &str, to: &str) {
    let connection = Connection::open(path).unwrap();
    connection
        .pragma_update(None, "writable_schema", true)
        .unwrap();
    let changed = connection
        .execute(
            "UPDATE sqlite_master SET sql=replace(sql, ?2, ?3)
             WHERE type='table' AND name=?1 AND instr(sql, ?2) > 0",
            params![table, from, to],
        )
        .unwrap();
    assert_eq!(changed, 1, "{table} declares {from}");
    connection
        .pragma_update(None, "writable_schema", false)
        .unwrap();
}

#[test]
fn rebuilding_the_ledger_keeps_the_balance_triggers_that_write_to_it() {
    let database = empty_database();
    initialize_or_migrate(database.path()).unwrap();
    let connection = open_runtime_connection(database.path()).unwrap();
    connection
        .execute(
            "INSERT INTO players(discord_id,guild_id,discord_username,jopacoin_balance)
             VALUES (7,1,'ledger-player',10)",
            [],
        )
        .unwrap();
    let opening_ledger_id: i64 = connection
        .query_row(
            "SELECT MAX(ledger_id) FROM economy_ledger_entries",
            [],
            |row| row.get(0),
        )
        .unwrap();
    drop(connection);
    redeclare_column(
        database.path(),
        "economy_ledger_entries",
        "reason TEXT",
        "reason VARCHAR(200)",
    );

    let report = initialize_or_migrate(database.path())
        .expect("triggers on players and nonprofit_fund reference the rebuilt ledger");
    assert!(
        report
            .rebuilt_tables
            .contains(&"economy_ledger_entries".to_owned()),
        "{report:?}"
    );
    let connection = open_runtime_connection(database.path()).unwrap();
    connection
        .execute(
            "UPDATE players SET jopacoin_balance=25 WHERE discord_id=7 AND guild_id=1",
            [],
        )
        .unwrap();
    let (ledger_id, delta, before, after): (i64, i64, i64, i64) = connection
        .query_row(
            "SELECT ledger_id,delta,balance_before,balance_after FROM economy_ledger_entries
             WHERE guild_id=1 AND account_type='player' AND account_id=7
             ORDER BY ledger_id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!((delta, before, after), (15, 10, 25));
    assert!(ledger_id > opening_ledger_id);
    connection
        .execute(
            "INSERT INTO nonprofit_fund(guild_id,total_collected) VALUES (1,4)",
            [],
        )
        .unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM economy_ledger_entries WHERE account_type='nonprofit'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    drop(connection);
    assert!(
        initialize_or_migrate(database.path())
            .unwrap()
            .was_current()
    );
}

#[test]
fn rebuilding_deadlock_matches_keeps_the_dota_reservation_guards() {
    let database = empty_database();
    initialize_or_migrate(database.path()).unwrap();
    redeclare_column(
        database.path(),
        "deadlock_matches",
        "abort_reason TEXT",
        "abort_reason VARCHAR(80)",
    );
    let report = initialize_or_migrate(database.path())
        .expect("triggers on pending_matches and app_kv reference the rebuilt table");
    assert!(
        report
            .rebuilt_tables
            .contains(&"deadlock_matches".to_owned()),
        "{report:?}"
    );
    let connection = open_runtime_connection(database.path()).unwrap();
    connection
        .execute_batch(
            "INSERT INTO deadlock_matches(
                 guild_id,format,status,roster_json,created_by,created_at,updated_at
             ) VALUES (1,'standard','running','[]',9,0,0);
             INSERT INTO deadlock_participants(match_id,guild_id,discord_id,side,rating_revision)
             VALUES (last_insert_rowid(),1,77,1,0);",
        )
        .unwrap();
    let error = connection
        .execute(
            "INSERT INTO pending_matches(guild_id,payload)
             VALUES (1,'{\"radiant_team_ids\":[77],\"dire_team_ids\":[]}')",
            [],
        )
        .expect_err("the reservation guard still reads the rebuilt Deadlock tables");
    assert!(
        error
            .to_string()
            .contains("reserved by an active Deadlock match"),
        "{error}"
    );
    assert_eq!(insert_pending_match(&connection), 1);
}

#[test]
fn canonical_constraint_changes_reach_tables_that_keep_extra_columns() {
    let database = empty_database();
    initialize_or_migrate(database.path()).unwrap();
    let connection = open_runtime_connection(database.path()).unwrap();
    connection
        .execute_batch(
            "DROP TABLE autobet_investments;
             CREATE TABLE autobet_investments (
                 guild_id    INTEGER NOT NULL DEFAULT 0,
                 investor_id INTEGER NOT NULL,
                 target_id   INTEGER NOT NULL,
                 legacy_note TEXT,
                 direction   TEXT NOT NULL CHECK(direction IN ('long', 'short')),
                 percentage  INTEGER NOT NULL,
                 created_at  TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                 updated_at  TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                 PRIMARY KEY (guild_id, investor_id, target_id)
             );
             INSERT INTO autobet_investments(
                 guild_id,investor_id,target_id,legacy_note,direction,percentage
             ) VALUES (1,2,3,'keep me','long',5);",
        )
        .unwrap();
    drop(connection);

    let report = initialize_or_migrate(database.path()).unwrap();
    assert!(
        report
            .rebuilt_tables
            .contains(&"autobet_investments".to_owned()),
        "a missing CHECK must be applied even with an extra column: {report:?}"
    );
    let connection = open_runtime_connection(database.path()).unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT legacy_note,percentage FROM autobet_investments
                 WHERE guild_id=1 AND investor_id=2 AND target_id=3",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .unwrap(),
        ("keep me".to_owned(), 5)
    );
    assert!(
        connection
            .execute(
                "INSERT INTO autobet_investments(guild_id,investor_id,target_id,direction,percentage)
                 VALUES (1,2,4,'long',50)",
                [],
            )
            .is_err(),
        "the canonical percentage CHECK is enforced"
    );
    assert!(
        connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master
                 WHERE type='index' AND name='idx_autobet_investments_target')",
                [],
                |row| row.get::<_, bool>(0),
            )
            .unwrap(),
        "the rebuilt table's canonical index is restored"
    );
    drop(connection);
    assert!(
        initialize_or_migrate(database.path())
            .unwrap()
            .was_current()
    );
}

#[test]
fn extra_columns_alone_do_not_rebuild_an_otherwise_canonical_table() {
    let database = empty_database();
    initialize_or_migrate(database.path()).unwrap();
    let connection = open_runtime_connection(database.path()).unwrap();
    connection
        .execute_batch(
            "DROP TABLE autobet_investments;
             CREATE TABLE autobet_investments (
                 guild_id    INTEGER NOT NULL DEFAULT 0,
                 investor_id INTEGER NOT NULL,
                 \"legacy, note\" TEXT DEFAULT 'a,b' /* retired, kept */,
                 target_id   INTEGER NOT NULL,
                 direction   TEXT NOT NULL CHECK(direction IN ('long', 'short')),
                 percentage  INTEGER NOT NULL CHECK(percentage BETWEEN 1 AND 10),
                 created_at  TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                 updated_at  TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                 PRIMARY KEY (guild_id, investor_id, target_id)
             );",
        )
        .unwrap();
    drop(connection);
    let report = initialize_or_migrate(database.path()).unwrap();
    assert!(
        !report
            .rebuilt_tables
            .contains(&"autobet_investments".to_owned()),
        "{report:?}"
    );
}

#[test]
fn column_definitions_are_removed_without_touching_literals_or_constraints() {
    let columns = BTreeSet::from(["old".to_owned(), "quoted, name".to_owned()]);
    assert_eq!(
        without_column_definitions(
            "CREATE TABLE t (a INTEGER CHECK(a IN (1,2)), old TEXT DEFAULT 'x,y', -- note, here\n\
             \"Quoted, Name\" INTEGER, b TEXT /* c, d */, [old2] INTEGER, UNIQUE(a, b))",
            &columns,
        ),
        "CREATE TABLE t (a INTEGER CHECK(a IN (1,2)), b TEXT /* c, d */, [old2] INTEGER, UNIQUE(a, b))"
    );
    let canonical = "CREATE TABLE t (a INTEGER)";
    assert_eq!(
        without_column_definitions(canonical, &BTreeSet::new()),
        canonical
    );
}

#[test]
fn ledger_marker_index_supports_fresh_upgrade_and_idempotent_retry() {
    let lookups = [
        // Exactly-once award marker with its rollback watermark.
        "SELECT 1 FROM economy_ledger_entries
         WHERE guild_id=?1 AND account_type='player' AND account_id=?2
           AND source=?3 AND related_type=?4 AND related_id=?5
           AND ledger_id > COALESCE((
               SELECT MAX(compensation.ledger_id) FROM economy_ledger_entries compensation
               WHERE compensation.guild_id=?1 AND compensation.account_type='player'
                 AND compensation.account_id=?2 AND compensation.source='match_bonus_rollback'
                 AND compensation.related_type=?3 AND compensation.related_id=?5
           ), 0)
         LIMIT 1",
        // Once-only nonprofit credit.
        "SELECT delta,balance_after FROM economy_ledger_entries
         WHERE guild_id=?1 AND account_type='nonprofit'
           AND source=?2 AND related_type=?3 AND related_id=?4
         ORDER BY ledger_id ASC LIMIT 1",
        // Settlement and Blood Pact recovery.
        "SELECT account_id, COALESCE(SUM(delta), 0) FROM economy_ledger_entries
         WHERE guild_id=?1 AND account_type='player' AND source='bet_settlement'
           AND related_type='pending_match' AND related_id=?2
         GROUP BY account_id",
    ];
    for upgrade in [false, true] {
        let database = empty_database();
        if upgrade {
            initialize_or_migrate(database.path()).unwrap();
            open_runtime_connection(database.path())
                .unwrap()
                .execute_batch(
                    "DROP INDEX idx_economy_ledger_related;
                     DELETE FROM schema_migrations WHERE name='index_economy_ledger_related_markers';",
                )
                .unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "index_economy_ledger_related_markers")
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        for lookup in lookups {
            let plan = query_plan(&connection, lookup);
            assert!(plan.contains("idx_economy_ledger_related"), "{plan}");
            assert!(!plan.contains("SCAN economy_ledger_entries"), "{plan}");
        }
        drop(connection);
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .was_current()
        );
    }
}

#[test]
fn pending_dig_delivery_index_supports_fresh_upgrade_and_idempotent_retry() {
    let delivered = r#"{"delivery":{"blood_pact":"Skipped","render":{"kind":"Normal"},"main_delivered_at":1,"event_delivered_at":null}}"#;
    let owed = r#"{"delivery":{"blood_pact":"Skipped","render":{"kind":"Event"},"main_delivered_at":1,"event_delivered_at":null}}"#;
    for upgrade in [false, true] {
        let database = empty_database();
        if upgrade {
            initialize_or_migrate(database.path()).unwrap();
            open_runtime_connection(database.path())
                .unwrap()
                .execute_batch(
                    "DROP INDEX idx_dig_actions_pending_delivery;
                     DELETE FROM schema_migrations WHERE name='index_pending_dig_deliveries';",
                )
                .unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        assert!(
            report
                .newly_applied
                .iter()
                .any(|name| name == "index_pending_dig_deliveries")
        );
        let connection = open_runtime_connection(database.path()).unwrap();
        for (detail, created_at) in [(delivered, 1), (owed, 2), (delivered, 3)] {
            connection
                .execute(
                    "INSERT INTO dig_actions(
                         guild_id,actor_id,action_type,depth_before,depth_after,detail,created_at
                     ) VALUES (1,2,'dig',0,1,?1,?2)",
                    params![detail, created_at],
                )
                .unwrap();
        }
        let indexed = connection
            .prepare(
                "SELECT created_at FROM dig_actions INDEXED BY idx_dig_actions_pending_delivery
                 WHERE guild_id=1 AND action_type='dig'
                   AND json_valid(detail)
                   AND json_type(detail,'$.delivery')='object'
                   AND (
                       COALESCE(json_extract(detail,'$.delivery.blood_pact'),'Pending')='Pending'
                       OR json_extract(detail,'$.delivery.main_delivered_at') IS NULL
                       OR (json_extract(detail,'$.delivery.render.kind')='Event'
                           AND json_extract(detail,'$.delivery.event_delivered_at') IS NULL)
                   )
                 ORDER BY created_at",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, i64>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(indexed, vec![2], "only owed deliveries are indexed");
        drop(connection);
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .was_current()
        );
    }
}

#[test]
fn wrapped_item_facts_backfill_from_enrichment_data() {
    let payload = serde_json::json!({
        "players": [
            {"account_id": 555, "buyback_count": 2, "purchase_log": [
                {"key": "magic_wand"}, {"key": "magic_wand"}, {"key": "blink"},
                {"key": "ward_observer"}, {"key": "rapier"}
            ]},
            {"account_id": 556, "purchase_log": [{"key": "ward_observer"}]},
            {"account_id": 557}
        ]
    })
    .to_string();
    let read = |connection: &Connection, discord_id: i64| {
        connection
            .query_row(
                "SELECT buybacks, item_counts FROM wrapped_enrichment_facts
                  WHERE guild_id=10 AND match_id=1 AND discord_id=?1",
                [discord_id],
                |row| {
                    Ok((
                        row.get::<_, Option<i64>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ))
                },
            )
            .unwrap()
    };
    for upgrade in [false, true] {
        let database = empty_database();
        initialize_or_migrate(database.path()).unwrap();
        let connection = open_runtime_connection(database.path()).unwrap();
        connection
            .execute_batch(
                "INSERT INTO players(discord_id,guild_id,discord_username,steam_id)
                   VALUES(1,10,'a',555),(2,10,'b',556),(3,10,'c',557);
                 INSERT INTO matches(match_id,guild_id,valve_match_id,team1_players,team2_players)
                   VALUES(1,10,900,'[1,2,3]','[]');
                 INSERT INTO match_participants(match_id,guild_id,discord_id,team_number,won,side)
                   VALUES(1,10,1,1,1,'radiant'),(1,10,2,1,1,'radiant'),(1,10,3,1,1,'radiant');",
            )
            .unwrap();
        connection
            .execute(
                "UPDATE matches SET enrichment_data=?1 WHERE match_id=1",
                [&payload],
            )
            .unwrap();
        if upgrade {
            connection
                .execute_batch(
                    "ALTER TABLE wrapped_enrichment_facts DROP COLUMN buybacks;
                     ALTER TABLE wrapped_enrichment_facts DROP COLUMN item_counts;
                     DELETE FROM schema_migrations WHERE name='add_wrapped_item_facts';",
                )
                .unwrap();
        }
        let report = initialize_or_migrate(database.path()).unwrap();
        if upgrade {
            assert!(
                report
                    .newly_applied
                    .iter()
                    .any(|name| name == "add_wrapped_item_facts")
            );
        } else {
            connection
                .execute(
                    "DELETE FROM schema_migrations WHERE name='add_wrapped_item_facts'",
                    [],
                )
                .unwrap();
            initialize_or_migrate(database.path()).unwrap();
        }
        let expected = (
            Some(2),
            Some(r#"{"blink":1,"magic_wand":2,"rapier":1,"ward_observer":1}"#.to_owned()),
        );
        assert_eq!(read(&connection, 1), expected);
        assert_eq!(
            read(&connection, 2),
            (None, Some(r#"{"ward_observer":1}"#.to_owned()))
        );
        assert_eq!(read(&connection, 3), (None, None));
        assert!(
            initialize_or_migrate(database.path())
                .unwrap()
                .newly_applied
                .is_empty()
        );
        assert_eq!(read(&connection, 1), expected);
    }
}

#[test]
fn player_trivia_publication_migration_preserves_existing_questions() {
    let file = empty_database();
    initialize_or_migrate(file.path()).unwrap();
    let connection = Connection::open(file.path()).unwrap();
    connection.execute_batch(
        "INSERT INTO player_trivia_sessions(session_id,discord_id,started_at) VALUES (1,42,100);
         INSERT INTO player_trivia_questions(session_id,question_number,question_key,category,question_text,options_json,correct_index)
         VALUES (1,1,'key','category','question','[]',0);
         ALTER TABLE player_trivia_questions DROP COLUMN answer_deadline_ms;
         DELETE FROM schema_migrations WHERE name='add_player_trivia_question_publication';",
    ).unwrap();
    assert_eq!(
        initialize_or_migrate(file.path()).unwrap().newly_applied,
        ["add_player_trivia_question_publication"]
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT question_text,answer_deadline_ms FROM player_trivia_questions",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
            )
            .unwrap(),
        ("question".to_owned(), None)
    );
    assert!(
        initialize_or_migrate(file.path())
            .unwrap()
            .newly_applied
            .is_empty()
    );
}

#[test]
fn full_wrapped_item_counts_backfill_recounts_existing_facts_only() {
    const MIGRATION: &str = "backfill_full_wrapped_item_counts";
    type Fact = (
        Option<f64>,
        Option<i64>,
        Option<i64>,
        i64,
        Option<i64>,
        Option<f64>,
        Option<f64>,
        Option<i64>,
        Option<String>,
    );
    fn facts(connection: &Connection) -> BTreeMap<(i64, i64, i64), Fact> {
        connection
            .prepare(
                "SELECT guild_id,match_id,discord_id,actions_per_min,courier_kills,pings,
                        rapier_count,lane_role,comeback,throw,buybacks,item_counts
                   FROM wrapped_enrichment_facts",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    (row.get(0)?, row.get(1)?, row.get(2)?),
                    (
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                    ),
                ))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
    fn make_pending(connection: &Connection) {
        connection
            .execute("DELETE FROM schema_migrations WHERE name=?1", [MIGRATION])
            .unwrap();
    }
    let payload = serde_json::json!({
        "players": [
            {"account_id": 555, "purchase_log": [
                {"key": "tango"}, {"key": "tpscroll"}, {"key": "tango"},
                {"key": "blink"}, {"key": "recipe_bracer"}, {"key": ""}, {"time": 9}
            ]},
            {"account_id": 556, "purchase_log": []},
            {"account_id": 557}
        ]
    })
    .to_string();

    let database = empty_database();
    let fresh = initialize_or_migrate(database.path()).unwrap();
    assert!(fresh.newly_applied.iter().any(|name| name == MIGRATION));
    let connection = open_runtime_connection(database.path()).unwrap();
    assert!(facts(&connection).is_empty());

    // Facts as the eight-item writers left them. Match 1 has a payload, match
    // 2 has none, match 3's is malformed, and match 4 belongs to guild 20.
    connection
        .execute_batch(
            "INSERT INTO players(discord_id,guild_id,discord_username,steam_id)
               VALUES(1,10,'a',555),(2,10,'b',556),(3,10,'c',557),(4,10,'d',NULL),
                     (1,20,'a',555);
             INSERT INTO matches(match_id,guild_id,valve_match_id,team1_players,team2_players)
               VALUES(1,10,901,'[]','[]'),(2,10,902,'[]','[]'),(3,10,903,'[]','[]'),
                     (4,20,904,'[]','[]');
             INSERT INTO match_participants(match_id,guild_id,discord_id,team_number,won,side)
               VALUES(1,10,1,1,1,'radiant'),(1,10,2,1,1,'radiant'),(1,10,3,1,1,'radiant'),
                     (1,10,4,1,1,'radiant'),(2,10,1,1,1,'radiant'),(2,10,2,1,1,'radiant'),
                     (3,10,1,1,1,'radiant'),(4,20,1,1,1,'radiant');
             INSERT INTO wrapped_enrichment_facts(
                 guild_id,match_id,discord_id,actions_per_min,courier_kills,pings,
                 rapier_count,lane_role,comeback,throw,buybacks,item_counts)
               VALUES(10,1,1,321.5,2,44,7,2,9000.0,4000.0,3,'{\"blink\":1}'),
                     (10,1,2,NULL,NULL,NULL,0,NULL,9000.0,4000.0,NULL,'{}'),
                     (10,1,3,NULL,NULL,NULL,0,NULL,9000.0,4000.0,NULL,NULL),
                     (10,1,4,NULL,NULL,NULL,0,NULL,9000.0,4000.0,NULL,NULL),
                     (10,2,1,NULL,NULL,NULL,0,NULL,NULL,NULL,NULL,'{\"blink\":1}'),
                     (10,2,2,NULL,NULL,NULL,0,NULL,NULL,NULL,NULL,NULL),
                     (10,3,1,NULL,NULL,NULL,0,NULL,NULL,NULL,NULL,'{\"dust\":1}'),
                     (20,4,1,NULL,NULL,NULL,0,NULL,NULL,NULL,NULL,'{\"blink\":1}'),
                     (10,4,1,NULL,NULL,NULL,0,NULL,NULL,NULL,NULL,'{\"blink\":1}');",
        )
        .unwrap();
    connection
        .execute(
            "UPDATE matches SET enrichment_data=?1 WHERE match_id IN (1,4)",
            [&payload],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE matches SET enrichment_data='not json' WHERE match_id=3",
            [],
        )
        .unwrap();
    let before = facts(&connection);
    make_pending(&connection);

    let upgraded = initialize_or_migrate(database.path()).unwrap();
    assert_eq!(upgraded.newly_applied, [MIGRATION]);
    let after = facts(&connection);
    let recounted = Some(r#"{"blink":1,"recipe_bracer":1,"tango":2,"tpscroll":1}"#.to_owned());
    let mut expected = before.clone();
    // Every key of a stored purchase log is counted, in the match's own guild.
    expected.get_mut(&(10, 1, 1)).unwrap().8 = recounted.clone();
    expected.get_mut(&(20, 4, 1)).unwrap().8 = recounted;
    assert_eq!(after, expected, "only item_counts of payload rows changes");
    assert_eq!(after[&(10, 1, 2)].8.as_deref(), Some("{}"), "empty log");
    assert_eq!(after[&(10, 1, 3)].8, None, "no purchase log stays unknown");
    assert_eq!(
        after[&(10, 1, 4)].8,
        None,
        "no linked account stays unknown"
    );
    assert_eq!(after[&(10, 2, 2)].8, None, "no payload stays unknown");

    assert!(
        initialize_or_migrate(database.path())
            .unwrap()
            .was_current()
    );
    assert_eq!(facts(&connection), expected);
    make_pending(&connection);
    initialize_or_migrate(database.path()).unwrap();
    assert_eq!(facts(&connection), expected, "a rerun recounts identically");
}

#[test]
fn inflation_target_override_column_supports_fresh_upgrade_and_idempotent_retry() {
    fn override_rows(path: &Path) -> Vec<(i64, f64, Option<f64>)> {
        Connection::open(path)
            .expect("open policy database")
            .prepare(
                "SELECT guild_id,target_annual_rate,target_annual_rate_override
                 FROM economy_policy_state ORDER BY guild_id",
            )
            .expect("prepare policy rows")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("read policy rows")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect policy rows")
    }

    let file = empty_database();
    initialize_or_migrate(file.path()).expect("initialize fresh policy schema");
    let connection = Connection::open(file.path()).expect("open fresh policy fixture");
    connection
        .execute(
            "INSERT INTO economy_policy_state(guild_id,updated_at) VALUES(6,100)",
            [],
        )
        .unwrap();
    assert_eq!(override_rows(file.path()), [(6, 0.05, None)]);

    connection
        .execute_batch(
            "ALTER TABLE economy_policy_state DROP COLUMN target_annual_rate_override;
             INSERT INTO economy_policy_state(guild_id,mode,target_annual_rate,updated_at)
             VALUES (7,'normal',0.03,100);",
        )
        .expect("simulate a database predating the override column");
    initialize_or_migrate(file.path()).expect("upgrade policy schema");
    assert_eq!(
        override_rows(file.path()),
        [(6, 0.05, None), (7, 0.03, None)]
    );
    assert!(initialize_or_migrate(file.path()).unwrap().was_current());

    // Servers that already supported overrides had a 2% SQL default and a ceiling.
    let prior = empty_database();
    let connection = Connection::open(prior.path()).expect("open old policy fixture");
    connection
        .execute_batch(
            "CREATE TABLE economy_policy_state (
                 guild_id INTEGER PRIMARY KEY,
                 mode TEXT NOT NULL DEFAULT 'normal' CHECK(mode IN ('recovery','normal','disabled')),
                 target_annual_rate REAL NOT NULL DEFAULT 0.02,
                 inflation_ceiling REAL NOT NULL DEFAULT 0.02,
                 recovery_started_at INTEGER, stable_since INTEGER, updated_at INTEGER NOT NULL,
                 target_annual_rate_override REAL
             );
             INSERT INTO economy_policy_state(guild_id,target_annual_rate,target_annual_rate_override,updated_at)
             VALUES(7,0.19,0.19,100);",
        )
        .unwrap();
    initialize_or_migrate(prior.path()).expect("upgrade policy with a pinned guild");
    connection
        .execute(
            "INSERT INTO economy_policy_state(guild_id,updated_at) VALUES(8,100)",
            [],
        )
        .unwrap();
    assert_eq!(
        override_rows(prior.path()),
        [(7, 0.19, Some(0.19)), (8, 0.05, None)]
    );
    assert!(initialize_or_migrate(prior.path()).unwrap().was_current());
}

fn equipped_ids(connection: &Connection, discord_id: i64) -> Vec<i64> {
    let mut statement = connection
        .prepare(
            "SELECT id FROM dig_artifacts
              WHERE discord_id=?1 AND guild_id=0 AND equipped=1
              ORDER BY id",
        )
        .expect("prepare equipped relics");
    statement
        .query_map([discord_id], |row| row.get(0))
        .expect("query equipped relics")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect equipped relics")
}

fn trim_notice(connection: &Connection, discord_id: i64) -> i64 {
    connection
        .query_row(
            "SELECT relic_trim_notice FROM tunnels WHERE discord_id=?1 AND guild_id=0",
            [discord_id],
            |row| row.get(0),
        )
        .expect("trim notice")
}

/// Miners above the six-relic cap keep their six newest equipped relics and get
/// the trim notice; nobody else changes.
#[test]
fn relic_cap_migration_trims_only_over_cap_loadouts_to_the_six_newest() {
    let file = NamedTempFile::new().expect("relic cap fixture");
    initialize_or_migrate(file.path()).expect("initialize schema");
    let connection = Connection::open(file.path()).expect("open fixture");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match runtime SQLite compatibility mode");
    let mut ids = BTreeMap::new();
    for (discord_id, relics) in [(1_i64, 8_i64), (2, 3), (5, 6)] {
        connection
            .execute(
                "INSERT INTO tunnels (discord_id, guild_id) VALUES (?1, 0)",
                [discord_id],
            )
            .expect("insert tunnel");
        let rows = (0..relics)
            .map(|found_at| {
                connection
                    .execute(
                        "INSERT INTO dig_artifacts
                            (discord_id,guild_id,artifact_id,found_at,is_relic,equipped)
                         VALUES (?1,0,?2,?3,1,1)",
                        params![discord_id, format!("relic_{found_at}"), found_at],
                    )
                    .expect("insert equipped relic");
                connection.last_insert_rowid()
            })
            .collect::<Vec<_>>();
        ids.insert(discord_id, rows);
    }
    connection
        .execute(
            "DELETE FROM schema_migrations WHERE name='relic_loadout_cap_and_streak'",
            [],
        )
        .expect("mark the relic cap migration pending");
    drop(connection);

    let report = initialize_or_migrate(file.path()).expect("rerun migration");

    assert!(
        report
            .newly_applied
            .iter()
            .any(|name| name == "relic_loadout_cap_and_streak")
    );
    let connection = Connection::open(file.path()).expect("reopen fixture");
    assert_eq!(equipped_ids(&connection, 1), ids[&1][2..]);
    assert_eq!(trim_notice(&connection, 1), 1);
    assert_eq!(equipped_ids(&connection, 2), ids[&2]);
    assert_eq!(trim_notice(&connection, 2), 0);
    assert_eq!(equipped_ids(&connection, 5), ids[&5]);
    assert_eq!(trim_notice(&connection, 5), 0);
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM dig_artifacts", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("artifact count"),
        17,
        "trimming unequips; it never deletes inventory"
    );
}

#[test]
fn pet_tables_reject_rows_that_break_their_invariants() {
    let file = NamedTempFile::new().expect("pet constraint fixture");
    crate::test_support::copy_migrated_database(file.path()).expect("copy migrated schema");
    let connection = Connection::open(file.path()).expect("open fixture");
    let pet = |owner: i64, guild: i64, name: &str, active: bool, died_at: Option<i64>| {
        connection.execute(
            "INSERT INTO pets (
                 discord_id, guild_id, name, species, adopted_at, hatched_at, adopt_fee,
                 last_fed_at, hunger_at_last_fed, died_at, death_cause, is_active
             ) VALUES (?1, ?2, ?3, 'common_cama', 1000, 2000, 20, 2000, 100, ?4,
                       CASE WHEN ?4 IS NULL THEN NULL ELSE 'starvation' END, ?5)",
            params![owner, guild, name, died_at, active],
        )
    };

    pet(1, 100, "Active", true, None).expect("active pet");
    pet(1, 100, "Stabled", false, None).expect("a stabled pet beside the active one");
    assert!(pet(1, 100, "Second active", true, None).is_err());
    pet(1, 200, "Other guild", true, None).expect("one active pet per guild");
    pet(2, 100, "Old", false, Some(90_000)).expect("dead pet");
    pet(2, 100, "New", true, None).expect("a dead pet does not block adoption");
    assert!(pet(3, 100, "", true, None).is_err());
    for (label, broken) in [
        ("hunger above the cap", "hunger_at_last_fed=101"),
        ("hatched before adoption", "hatched_at=999"),
        ("announced death of a living pet", "death_announced_at=5000"),
    ] {
        assert!(
            connection
                .execute(
                    &format!("UPDATE pets SET {broken} WHERE discord_id=1 AND guild_id=200"),
                    [],
                )
                .is_err(),
            "{label}"
        );
    }

    let defaults = connection
        .query_row(
            "SELECT training_xp, training_str, training_int, training_dex,
                    solo_training_sessions, solo_training_recharged_at
             FROM pets WHERE name='Active'",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                ))
            },
        )
        .expect("training defaults");
    assert_eq!(defaults, (0, 0, 0, 0, 3, None));

    for (label, sql) in [
        (
            "negative supply count",
            "INSERT INTO pet_supplies (discord_id, guild_id, item_id, qty, updated_at)
             VALUES (1, 100, 'tango', -1, 0)",
        ),
        (
            "upbringing day outside the week",
            "INSERT INTO pet_evolution_daily (
                 pet_id, guild_id, upbringing_day, instinct, score, first_activity, first_source_key
             ) VALUES (1, 100, 7, 'social', 1, 'tip', 'one')",
        ),
    ] {
        assert!(connection.execute(sql, []).is_err(), "{label}");
    }

    let claim_week = |total: i64| {
        connection.execute(
            "INSERT INTO pet_refund_windows (guild_id, week_key, paid_at, total_paid)
             VALUES (100, '2026-W30', 1, ?1)",
            [total],
        )
    };
    claim_week(50).expect("first refund claim of the week");
    assert!(claim_week(60).is_err());
}

#[test]
fn pet_brawls_reject_self_challenges_unknown_statuses_and_outside_winners() {
    let file = NamedTempFile::new().expect("brawl constraint fixture");
    crate::test_support::copy_migrated_database(file.path()).expect("copy migrated schema");
    let connection = Connection::open(file.path()).expect("open fixture");
    let brawl = |challenger: i64, recipient: i64, status: &str, winner: Option<i64>| {
        connection.execute(
            "INSERT INTO pet_brawls (
                 guild_id, channel_id, challenger_id, recipient_id, challenger_pet_id,
                 status, created_at, expires_at, winner_id
             ) VALUES (100, 5, ?1, ?2, 10, ?3, 1000, 1300, ?4)",
            params![challenger, recipient, status, winner],
        )
    };
    brawl(1, 2, "pending", None).expect("valid brawl");
    assert!(brawl(3, 3, "pending", None).is_err());
    assert!(brawl(4, 5, "brewing", None).is_err());
    assert!(brawl(6, 7, "done", Some(8)).is_err());
    let defaults = connection
        .query_row(
            "SELECT wager, fee, challenger_xp_delta, recipient_xp_delta, personality_event_key
             FROM pet_brawls WHERE challenger_id=1",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .expect("brawl defaults");
    assert_eq!(defaults, (0, 0, 0, 0, None));
}

#[test]
fn lobby_baits_schema_supports_fresh_upgrade_and_idempotent_retry() {
    let file = NamedTempFile::new().expect("lobby baits fixture");
    let fresh = initialize_or_migrate(file.path()).expect("fresh migration");
    assert!(
        fresh
            .newly_applied
            .contains(&"create_lobby_baits".to_owned())
    );
    assert!(
        fresh
            .newly_applied
            .contains(&"create_lobby_bait_catches".to_owned())
    );

    let connection = Connection::open(file.path()).expect("open fixture");
    // Check constraints reject invalid lobby_kind, negative bounty, and invalid status.
    for (label, sql) in [
        (
            "invalid lobby_kind",
            "INSERT INTO lobby_baits (guild_id, lobby_kind, channel_id, poster_id, headline, body, button_label, created_at)
             VALUES (1, 'ranked', 2, 3, 'H', 'B', 'Btn', 100)",
        ),
        (
            "negative bounty",
            "INSERT INTO lobby_baits (guild_id, lobby_kind, channel_id, poster_id, bounty_amount, headline, body, button_label, created_at)
             VALUES (1, 'open', 2, 3, -5, 'H', 'B', 'Btn', 100)",
        ),
        (
            "invalid status",
            "INSERT INTO lobby_baits (guild_id, lobby_kind, channel_id, poster_id, headline, body, button_label, status, created_at)
             VALUES (1, 'open', 2, 3, 'H', 'B', 'Btn', 'bogus', 100)",
        ),
    ] {
        assert!(connection.execute(sql, []).is_err(), "{label}");
    }

    // Simulate an older database before create_lobby_baits / create_lobby_bait_catches and verify upgrade + idempotent retry.
    connection
        .execute_batch(
            "DROP TABLE lobby_bait_catches;
             DROP TABLE lobby_baits;
             DELETE FROM schema_migrations WHERE name IN ('create_lobby_baits', 'create_lobby_bait_catches');",
        )
        .expect("simulate pre-lobby_baits database");
    drop(connection);

    let upgraded = initialize_or_migrate(file.path()).expect("upgrade migration");
    assert_eq!(
        upgraded.newly_applied,
        vec![
            "create_lobby_baits".to_owned(),
            "create_lobby_bait_catches".to_owned()
        ]
    );
    let retry = initialize_or_migrate(file.path()).expect("idempotent retry");
    assert!(retry.newly_applied.is_empty());
}
