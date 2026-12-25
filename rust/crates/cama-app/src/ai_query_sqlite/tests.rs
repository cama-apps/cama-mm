use std::sync::Arc;

use crate::test_support::copy_migrated_database;
use rusqlite::{Connection, params};

use super::*;
use crate::ai_services::{GeneratedSql, SQLQueryService, SqlGenerationPort, SqlGenerationRequest};

struct FixedSql {
    sql: &'static str,
}

impl SqlGenerationPort for FixedSql {
    fn generate_sql(&self, _request: &SqlGenerationRequest) -> Option<GeneratedSql> {
        Some(GeneratedSql {
            sql: self.sql.to_owned(),
            explanation: "fixture".to_owned(),
        })
    }
}

fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let directory = tempfile::tempdir().expect("temporary database directory");
    let path = directory.path().join("cama.db");
    copy_migrated_database(&path).expect("copy migrated database");
    let connection = Connection::open(&path).expect("open fixture");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match production foreign-key mode");
    connection
        .execute(
            "INSERT INTO players
                 (discord_id, guild_id, discord_username, wins, jopacoin_balance)
             VALUES (?1, 11, 'Guild Eleven', 9, 100),
                    (?2, 22, 'Guild Twenty Two', 99, 200)",
            params![101_i64, 202_i64],
        )
        .expect("insert cross-guild players");
    (directory, path)
}

#[test]
fn migrated_schema_metadata_and_parameterized_read_match_python_contract() {
    let (_directory, path) = fixture();
    let repository = SqliteAIQueryRepository::new(&path);
    let snapshot = repository
        .get_schema_metadata()
        .expect("read schema metadata");
    let players = snapshot
        .tables
        .iter()
        .find(|table| table.name == "players")
        .expect("players metadata");
    assert!(
        players
            .columns
            .iter()
            .any(|column| column.name == "guild_id")
    );

    let rows = repository
        .execute_readonly_guild_scoped(
            "SELECT discord_username FROM players WHERE discord_id = ?",
            Some(11),
            &[Value::Integer(101)],
            25,
        )
        .expect("parameterized read");
    assert_eq!(
        rows[0].get("discord_username"),
        Some(&Value::Text("Guild Eleven".to_owned()))
    );
}

#[test]
fn guild_scoped_temp_views_hide_other_guild_without_trusting_generated_sql() {
    let (_directory, path) = fixture();
    let repository = SqliteAIQueryRepository::new(&path);
    let rows = repository
        .execute_readonly_guild_scoped(
            "SELECT discord_username, wins FROM players ORDER BY wins DESC",
            Some(11),
            &[],
            25,
        )
        .expect("guild-scoped query");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("discord_username"),
        Some(&Value::Text("Guild Eleven".to_owned()))
    );
}

#[test]
fn scoped_sqlite_rejects_direct_reads_and_impersonated_views() {
    let (_directory, path) = fixture();
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE json_tree(private_value TEXT);")
        .unwrap();
    let repository = SqliteAIQueryRepository::new(&path);
    for sql in [
        r#"SELECT 1 AS "team's", wins FROM main.players"#,
        "SELECT wins FROM (WITH players AS (SELECT wins FROM main.players) SELECT wins FROM players)",
        "SELECT count(*) FROM main.players",
        "SELECT count(*) FROM disburse_votes",
        "SELECT private_value FROM json_tree",
        "SELECT wins FROM (WITH __CAMA_GUILD_FILTERED_ROWS AS (SELECT wins FROM main.players) SELECT wins FROM __CAMA_GUILD_FILTERED_ROWS)",
    ] {
        assert!(
            repository
                .execute_readonly_guild_scoped(sql, Some(11), &[], 25)
                .is_err(),
            "{sql}"
        );
    }
    for sql in [
        "SELECT count(*) FROM players",
        "SELECT wins FROM (WITH roster AS (SELECT wins FROM players) SELECT wins FROM roster)",
        "SELECT value FROM json_each('[11]')",
    ] {
        assert_eq!(
            repository
                .execute_readonly_guild_scoped(sql, Some(11), &[], 25)
                .unwrap()
                .len(),
            1,
            "{sql}"
        );
    }
}

#[test]
fn generated_queries_bound_values_and_total_bytes_before_copying() {
    let (_directory, path) = fixture();
    let repository = SqliteAIQueryRepository::new(&path);
    for sql in [
        "SELECT zeroblob(4)",
        "SELECT CAST(X'80' AS TEXT)",
        "SELECT length(zeroblob(1000000))",
        "SELECT printf('%0200000d', 1) FROM (SELECT 1 UNION ALL SELECT 2)",
    ] {
        assert!(
            repository
                .execute_readonly_guild_scoped(sql, Some(11), &[], 25)
                .is_err(),
            "{sql}"
        );
    }
}

#[test]
fn implicit_joins_cannot_probe_forbidden_guild_fields() {
    let (_directory, path) = fixture();
    Connection::open(&path).unwrap().execute_batch(
        "CREATE TABLE private_probe(guild_id INTEGER, label TEXT, low_priority_gain_multiplier REAL);
         INSERT INTO private_probe VALUES(11,'ordinary',1.0),(11,'restricted',2.0);"
    ).unwrap();
    let repository = Arc::new(SqliteAIQueryRepository::new(path));
    let sql = "SELECT label FROM private_probe NATURAL JOIN (SELECT 2.0 AS 'low_priority_gain_multiplier')";
    let raw = repository
        .execute_readonly_guild_scoped(sql, Some(11), &[], 25)
        .unwrap();
    assert!(raw.is_empty());
    let service = SQLQueryService::new(repository);
    let result = service.query(&FixedSql { sql }, None, Some(11), "fixture", None);
    assert!(result.results.is_empty());
}

#[test]
fn ask_rejects_hidden_columns_in_quoted_aliases_and_row_sources() {
    let (_directory, path) = fixture();
    let service = SQLQueryService::new(Arc::new(SqliteAIQueryRepository::new(path)));
    for sql in [
        r#"SELECT 1 AS "from", players.* FROM players"#,
        "SELECT 1 AS 'from', discord_id FROM players",
        "SELECT (WITH ids(x) AS (VALUES(p.discord_id)) SELECT x FROM ids) FROM players p",
        "SELECT j.value FROM players p, json_each(json_array(p.discord_id)) j",
    ] {
        let result = service.query(&FixedSql { sql }, None, Some(11), "fixture", None);
        assert!(!result.success, "{sql}");
    }
}

#[test]
fn sql_query_service_executes_validated_projection_through_real_adapter() {
    let (_directory, path) = fixture();
    let repository: Arc<dyn AIQueryRepository> = Arc::new(SqliteAIQueryRepository::new(&path));
    let service = SQLQueryService::new(repository);
    let result = service.query(
        &FixedSql {
            sql: "SELECT discord_username, wins FROM players ORDER BY wins DESC",
        },
        None,
        Some(11),
        "who wins the most?",
        Some(101),
    );
    assert!(result.success, "{:?}", result.error);
    assert_eq!(result.row_count, 1);
    assert_eq!(
        result.results[0].get("discord_username"),
        Some(&Value::Text("Guild Eleven".to_owned()))
    );
}

#[test]
fn missing_database_and_write_sql_fail_without_creating_or_mutating() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let missing = directory.path().join("missing.db");
    let missing_repository = SqliteAIQueryRepository::new(&missing);
    assert!(missing_repository.get_schema_metadata().is_err());
    assert!(!missing.exists());

    let (_fixture_directory, path) = fixture();
    let repository = SqliteAIQueryRepository::new(&path);
    assert_eq!(
        repository.execute_readonly_guild_scoped("UPDATE players SET wins = 0", Some(11), &[], 25),
        Err(QueryRepositoryError::ReadOnlyViolation)
    );
    let wins: i64 = Connection::open(path)
        .expect("reopen fixture")
        .query_row(
            "SELECT wins FROM players WHERE discord_id = 101",
            [],
            |row| row.get(0),
        )
        .expect("read unchanged wins");
    assert_eq!(wins, 9);
}

#[test]
fn a_runaway_generated_query_is_aborted_instead_of_pinning_the_thread() {
    // The SQL reaching this repository is model-generated, so a cross join with
    // an ORDER BY can run effectively forever on the blocking thread that
    // executes it.
    let (_directory, path) = fixture();
    let connection = Connection::open(&path).expect("seed rows");
    connection
        .execute_batch(
            "CREATE TABLE runaway_probe (guild_id INTEGER, value INTEGER);
             WITH RECURSIVE counter(value) AS (
                 SELECT 1 UNION ALL SELECT value + 1 FROM counter WHERE value < 2000
             )
             INSERT INTO runaway_probe(guild_id, value) SELECT 11, value FROM counter;",
        )
        .expect("seed probe rows");
    drop(connection);

    let repository = SqliteAIQueryRepository::new(&path);
    assert_eq!(repository.progress_budget, GENERATED_QUERY_PROGRESS_BUDGET);
    let error = repository
        .with_progress_budget(25)
        .execute_readonly_guild_scoped(
            "SELECT a.value FROM runaway_probe a, runaway_probe b, runaway_probe c
             ORDER BY a.value * b.value * c.value",
            Some(11),
            &[],
            5,
        )
        .expect_err("a runaway query must be aborted");

    assert!(
        matches!(error, QueryRepositoryError::Storage(_)),
        "unexpected error: {error}"
    );
}

#[test]
fn json_table_functions_cannot_exfiltrate_hidden_columns() {
    let (_directory, path) = fixture();
    let service = SQLQueryService::new(Arc::new(SqliteAIQueryRepository::new(path)));
    for sql in [
        "SELECT j.value FROM players p, json_each j WHERE j.json = json_array(p.discord_id)",
        "SELECT j.value FROM json_each() j",
        "SELECT j.value FROM players p, json_each('[]') j WHERE j.json = json_array(p.discord_id)",
    ] {
        let result = service.query(&FixedSql { sql }, None, Some(11), "fixture", None);
        assert!(
            !result.success || result.results.is_empty(),
            "expected rejection or empty result for {sql}, got {result:?}"
        );
    }
}
