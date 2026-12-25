use std::sync::{Arc, Barrier};
use std::thread;

use rusqlite::{Connection, params};
use tempfile::NamedTempFile;

use super::*;
use crate::core_repositories::{NewPlayer, PlayerRepository};
use crate::test_support::{FastTestDatabase, copy_migrated_database, fast_migrated_database};

const PLAYER: i64 = 83_001;
const GUILD: i64 = 83_002;
const KEY: DigBossRuntimeKey = DigBossRuntimeKey {
    discord_id: PLAYER,
    guild_id: GUILD,
};

fn seed_fixture(path: &std::path::Path) {
    PlayerRepository::new(path)
        .add(&NewPlayer::new(PLAYER, "boss-runtime", Some(GUILD)))
        .expect("player");
    let connection = Connection::open(path).expect("open fixture");
    connection
        .execute(
            "UPDATE players SET jopacoin_balance=100
              WHERE discord_id=?1 AND guild_id=?2",
            params![PLAYER, GUILD],
        )
        .expect("player balance");
    connection
        .execute(
            "INSERT INTO tunnels
             (discord_id,guild_id,depth,max_depth,prestige_level,boss_progress,
              boss_attempts,luminosity,stat_points,stat_survival,tunnel_name,cheer_data)
             VALUES (?1,?2,24,24,0,?3,2,80,5,6,'Boss Runtime',?4)",
            params![
                PLAYER,
                GUILD,
                r#"{"25":{"boss_id":"grothak","status":"active","active_prep":{"item":"whetstone"},"future_field":17}}"#,
                r#"[{"user_id":9,"expires_at":999999}]"#,
            ],
        )
        .expect("tunnel");
}

fn fixture() -> FastTestDatabase {
    let database = fast_migrated_database();
    seed_fixture(database.path());
    database
}

fn disk_fixture() -> NamedTempFile {
    let database = NamedTempFile::new().expect("boss runtime database");
    copy_migrated_database(database.path()).expect("canonical schema");
    seed_fixture(database.path());
    database
}

fn victory_state(snapshot: &DigBossRuntimeSnapshot) -> DigBossRuntimeState {
    let mut state = DigBossRuntimeState::from(snapshot);
    state.depth = 25;
    state.max_depth = 25;
    state.balance = 165;
    state.boss_progress_json =
        Some(r#"{"25":{"boss_id":"grothak","status":"defeated","future_field":17}}"#.to_owned());
    state.boss_attempts = 0;
    state.last_dig_at = Some(1_700_000_000);
    state.cheer_data_json = None;
    state
}

fn victory_commit<'a>(
    snapshot: &'a DigBossRuntimeSnapshot,
    state: &'a DigBossRuntimeState,
) -> DigBossRuntimeCommit<'a> {
    DigBossRuntimeCommit {
        expected: snapshot,
        proposed: state,
        audit: Some(DigBossRuntimeAudit {
            action_type: "boss_fight",
            loss_to_reserve: 0,
            target_id: None,
            detail_json: r#"{"boss_id":"grothak","won":true,"gross_jc":100}"#,
            created_at: 1_700_000_000,
        }),
        echo: Some(DigBossRuntimeEcho {
            boss_id: "grothak",
            depth: 25,
            killer_id: PLAYER,
            weakened_until: 1_700_086_400,
        }),
        artifact: None,
        bankruptcy_penalty: 0,
        vanity_tax: 0,
        low_priority_tax: 0,
        consume_lantern_id: None,
        save_duel: None,
        abandon_duel: None,
    }
}

fn seed_queued_preparation(database: &FastTestDatabase, item_type: &str) -> i64 {
    let connection = Connection::open(database.path()).expect("inventory DB");
    connection
        .execute(
            "INSERT INTO dig_inventory
             (discord_id,guild_id,item_type,queued,created_at)
             VALUES (?1,?2,?3,1,100)",
            params![PLAYER, GUILD, item_type],
        )
        .expect("queued preparation");
    connection.last_insert_rowid()
}

#[test]
fn boss_state_repairs_stale_maximum_without_reducing_historical_depth() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let mut snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    assert_eq!(snapshot.stat_survival, 6);
    for (stored, expected) in [(0, 24), (24, 24), (100, 100)] {
        snapshot.max_depth = stored;
        let proposed = DigBossRuntimeState::from(&snapshot);
        assert_eq!(proposed.max_depth, expected);
        assert_eq!(
            snapshot.max_depth, stored,
            "keep the CAS snapshot unchanged"
        );
        validate_state(&snapshot, &proposed).expect("valid proposed progression");
    }
}

#[test]
fn preparation_activation_consumes_exact_row_with_guarded_progress_update() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let selected_id = seed_queued_preparation(&database, "tempered_whetstone");
    let untouched_id = seed_queued_preparation(&database, "rescue_line");
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let progress = r#"{"25":{"boss_id":"grothak","status":"active","active_prep":{"item_type":"tempered_whetstone","used":false},"future_field":17}}"#;
    assert_eq!(
        repository
            .activate_preparation(DigBossPreparationActivation {
                expected: &snapshot,
                inventory_item_id: selected_id,
                item_type: "tempered_whetstone",
                proposed_boss_progress_json: progress,
            })
            .expect("activation"),
        DigBossPreparationActivationOutcome::Applied
    );
    let connection = Connection::open(database.path()).expect("verify DB");
    assert_eq!(
        connection
            .query_row(
                "SELECT boss_progress FROM tunnels
                  WHERE discord_id=?1 AND guild_id=?2",
                params![PLAYER, GUILD],
                |row| row.get::<_, String>(0),
            )
            .expect("boss progress"),
        progress
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM dig_inventory WHERE id=?1",
                [selected_id],
                |row| row.get::<_, i64>(0),
            )
            .expect("selected count"),
        0
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT item_type FROM dig_inventory WHERE id=?1",
                [untouched_id],
                |row| row.get::<_, String>(0),
            )
            .expect("untouched item"),
        "rescue_line"
    );
}

#[test]
fn preparation_activation_rolls_back_inventory_when_tunnel_update_fails() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let item_id = seed_queued_preparation(&database, "warding_salts");
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let before = snapshot.boss_progress_json.clone();
    Connection::open(database.path())
        .expect("trigger DB")
        .execute_batch(
            "CREATE TRIGGER fail_prep_progress BEFORE UPDATE OF boss_progress ON tunnels
             BEGIN SELECT RAISE(ABORT,'injected preparation failure'); END;",
        )
        .expect("failure trigger");
    assert!(
        repository
            .activate_preparation(DigBossPreparationActivation {
                expected: &snapshot,
                inventory_item_id: item_id,
                item_type: "warding_salts",
                proposed_boss_progress_json: r#"{"25":{"active_prep":{"item_type":"warding_salts","used":false}}}"#,
            })
            .is_err()
    );
    let after = repository.snapshot(KEY).expect("after").expect("player");
    assert_eq!(after.boss_progress_json, before);
    assert_eq!(
        Connection::open(database.path())
            .expect("verify DB")
            .query_row(
                "SELECT queued FROM dig_inventory WHERE id=?1",
                [item_id],
                |row| row.get::<_, i64>(0),
            )
            .expect("queued row"),
        1
    );
}

#[test]
fn full_victory_commits_tunnel_balance_audit_ledger_and_echo_together() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let state = victory_state(&snapshot);
    let outcome = repository
        .commit(victory_commit(&snapshot, &state))
        .expect("victory");
    let DigBossRuntimeCommitOutcome::Applied(receipt) = outcome else {
        panic!("expected applied victory, got {outcome:?}");
    };
    assert_eq!(receipt.balance_after, 165);
    assert!(receipt.action_id.is_some());
    assert_eq!(receipt.artifact_database_id, None);

    let connection = Connection::open(database.path()).expect("verify DB");
    let row = connection
        .query_row(
            "SELECT t.depth,t.max_depth,t.boss_progress,
                    CAST(COALESCE(t.boss_attempts,0) AS INTEGER),
                    t.cheer_data,p.jopacoin_balance
               FROM tunnels t JOIN players p USING(discord_id,guild_id)
              WHERE t.discord_id=?1 AND t.guild_id=?2",
            params![PLAYER, GUILD],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )
        .expect("persisted victory");
    assert_eq!((row.0, row.1, row.3, row.4, row.5), (25, 25, 0, None, 165));
    assert!(row.2.contains("future_field"));
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM dig_actions
                  WHERE actor_id=?1 AND guild_id=?2 AND action_type='boss_fight'
                    AND jc_delta=65",
                params![PLAYER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .expect("audit count"),
        1
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM economy_ledger_entries
                  WHERE account_id=?1 AND guild_id=?2 AND source='dig' AND delta=65",
                params![PLAYER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .expect("ledger count"),
        1
    );
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM economy_ledger_context", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("context count"),
        0
    );
    assert_eq!(
        repository
            .active_echo(GUILD, "grothak", 1_700_000_001)
            .expect("echo"),
        Some((25, PLAYER, 1_700_086_400))
    );
}

#[test]
fn pinnacle_victory_fuses_generated_relic_with_state_balance_and_audit() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let state = victory_state(&snapshot);
    let mut commit = victory_commit(&snapshot, &state);
    commit.artifact = Some(DigBossRuntimeArtifactGrant {
        artifact_id: "pinnacle:Crown:Scales and Tribute:hp_plus_1:boss_payout_5",
        found_at: 1_700_000_000,
        is_relic: true,
        only_if_unowned: false,
    });
    let DigBossRuntimeCommitOutcome::Applied(receipt) =
        repository.commit(commit).expect("pinnacle victory")
    else {
        panic!("expected applied pinnacle victory");
    };
    let artifact_database_id = receipt
        .artifact_database_id
        .expect("atomic artifact receipt");
    let connection = Connection::open(database.path()).expect("verify DB");
    assert_eq!(
        connection
            .query_row(
                "SELECT artifact_id,is_relic,equipped FROM dig_artifacts WHERE id=?1",
                [artifact_database_id],
                |row| Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?
                )),
            )
            .expect("artifact row"),
        (
            "pinnacle:Crown:Scales and Tribute:hp_plus_1:boss_payout_5".to_owned(),
            1,
            0,
        )
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT jopacoin_balance FROM players WHERE discord_id=?1 AND guild_id=?2",
                params![PLAYER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .expect("balance"),
        165
    );
}

/// A signature trophy is fused into the victory and never duplicates: when
/// the player already owns it, the rest of the settlement still applies.
#[test]
fn unowned_only_artifact_grant_skips_an_owned_trophy_but_settles_the_victory() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let trophy = DigBossRuntimeArtifactGrant {
        artifact_id: "weeping_fang",
        found_at: 1_700_000_000,
        is_relic: true,
        only_if_unowned: true,
    };
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let state = victory_state(&snapshot);
    let mut commit = victory_commit(&snapshot, &state);
    commit.artifact = Some(trophy);
    let DigBossRuntimeCommitOutcome::Applied(first) = repository.commit(commit).expect("first")
    else {
        panic!("expected the first victory to apply");
    };
    assert!(
        first.artifact_database_id.is_some(),
        "an unowned trophy carves"
    );

    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let mut state = DigBossRuntimeState::from(&snapshot);
    state.balance += 10;
    let mut commit = victory_commit(&snapshot, &state);
    commit.artifact = Some(trophy);
    let DigBossRuntimeCommitOutcome::Applied(second) = repository.commit(commit).expect("second")
    else {
        panic!("expected the second victory to apply");
    };
    assert_eq!(
        second.artifact_database_id, None,
        "an owned trophy is skipped"
    );
    let connection = Connection::open(database.path()).expect("verify DB");
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM dig_artifacts WHERE artifact_id='weeping_fang'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("trophy count"),
        1
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT jopacoin_balance FROM players WHERE discord_id=?1 AND guild_id=?2",
                params![PLAYER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .expect("balance"),
        175,
        "the settlement still applies without the duplicate"
    );
}

#[test]
fn pinnacle_relic_insert_failure_rolls_back_entire_victory() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let state = victory_state(&snapshot);
    Connection::open(database.path())
        .expect("trigger DB")
        .execute_batch(
            "CREATE TRIGGER fail_pinnacle_relic BEFORE INSERT ON dig_artifacts
             BEGIN SELECT RAISE(ABORT,'injected pinnacle relic failure'); END;",
        )
        .expect("failure trigger");
    let mut commit = victory_commit(&snapshot, &state);
    commit.artifact = Some(DigBossRuntimeArtifactGrant {
        artifact_id: "pinnacle:Crown:Scales and Tribute:hp_plus_1:boss_payout_5",
        found_at: 1_700_000_000,
        is_relic: true,
        only_if_unowned: false,
    });
    assert!(repository.commit(commit).is_err());
    assert_eq!(
        repository.snapshot(KEY).expect("after").expect("player"),
        snapshot
    );
    let connection = Connection::open(database.path()).expect("verify DB");
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM dig_artifacts", [], |row| row
                .get::<_, i64>(0))
            .expect("artifact count"),
        0
    );
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM dig_actions", [], |row| row
                .get::<_, i64>(0))
            .expect("audit count"),
        0
    );
}

#[test]
fn vanity_tax_preserves_gross_and_tax_ledgers_while_audit_records_net_change() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let mut state = victory_state(&snapshot);
    state.balance = 155;
    let mut request = victory_commit(&snapshot, &state);
    request.vanity_tax = 10;

    let outcome = repository.commit(request).expect("taxed victory");
    let DigBossRuntimeCommitOutcome::Applied(receipt) = outcome else {
        panic!("expected applied victory, got {outcome:?}");
    };
    assert_eq!(receipt.balance_after, 155);

    let connection = Connection::open(database.path()).expect("verify DB");
    assert_eq!(
        connection
            .query_row(
                "SELECT jopacoin_balance FROM players
                  WHERE discord_id=?1 AND guild_id=?2",
                params![PLAYER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .expect("balance"),
        155
    );
    let ledger_rows = connection
        .prepare(
            "SELECT source,delta FROM economy_ledger_entries
              WHERE account_id=?1 AND guild_id=?2
                AND source IN ('dig','vanity_tax')
              ORDER BY source",
        )
        .expect("ledger query")
        .query_map(params![PLAYER, GUILD], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .expect("ledger rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("ledger values");
    assert_eq!(
        ledger_rows,
        vec![("dig".to_owned(), 65), ("vanity_tax".to_owned(), -10)]
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT jc_delta FROM dig_actions
                  WHERE actor_id=?1 AND guild_id=?2 AND action_type='boss_fight'",
                params![PLAYER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .expect("audit delta"),
        55
    );
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM economy_ledger_context", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("context count"),
        0
    );
}

#[test]
fn low_priority_tax_is_withheld_beside_the_vanity_tax_from_the_same_gross_credit() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let mut state = victory_state(&snapshot);
    state.balance = 145;
    let mut request = victory_commit(&snapshot, &state);
    request.vanity_tax = 10;
    request.low_priority_tax = 10;

    let outcome = repository.commit(request).expect("taxed victory");
    let DigBossRuntimeCommitOutcome::Applied(receipt) = outcome else {
        panic!("expected applied victory, got {outcome:?}");
    };
    assert_eq!(receipt.balance_after, 145);

    let connection = Connection::open(database.path()).expect("verify DB");
    assert_eq!(
        connection
            .query_row(
                "SELECT jopacoin_balance FROM players
                  WHERE discord_id=?1 AND guild_id=?2",
                params![PLAYER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .expect("balance"),
        145
    );
    let ledger_rows = connection
        .prepare(
            "SELECT source,delta FROM economy_ledger_entries
              WHERE account_id=?1 AND guild_id=?2
                AND source IN ('dig','vanity_tax','low_priority_tax')
              ORDER BY source",
        )
        .expect("ledger query")
        .query_map(params![PLAYER, GUILD], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .expect("ledger rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("ledger values");
    assert_eq!(
        ledger_rows,
        vec![
            ("dig".to_owned(), 65),
            ("low_priority_tax".to_owned(), -10),
            ("vanity_tax".to_owned(), -10),
        ]
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT jc_delta FROM dig_actions
                  WHERE actor_id=?1 AND guild_id=?2 AND action_type='boss_fight'",
                params![PLAYER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .expect("audit delta"),
        45
    );
}

#[test]
fn stale_actor_snapshot_rolls_back_every_boss_side_effect() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let state = victory_state(&snapshot);
    Connection::open(database.path())
        .expect("racer")
        .execute(
            "UPDATE tunnels SET depth=23 WHERE discord_id=?1 AND guild_id=?2",
            params![PLAYER, GUILD],
        )
        .expect("race");
    assert_eq!(
        repository
            .commit(victory_commit(&snapshot, &state))
            .expect("conflict"),
        DigBossRuntimeCommitOutcome::Conflict
    );
    let connection = Connection::open(database.path()).expect("verify DB");
    assert_eq!(
        connection
            .query_row(
                "SELECT jopacoin_balance FROM players
                  WHERE discord_id=?1 AND guild_id=?2",
                params![PLAYER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .expect("balance"),
        100
    );
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM dig_actions", [], |row| row
                .get::<_, i64>(0))
            .expect("audits"),
        0
    );
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM dig_boss_echoes", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("echoes"),
        0
    );
}

#[test]
fn concurrent_victory_and_loss_from_one_snapshot_commit_exactly_one_outcome() {
    let database = disk_fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let victory = victory_state(&snapshot);
    let mut loss = DigBossRuntimeState::from(&snapshot);
    loss.depth = 20;
    loss.boss_progress_json = Some(
        r#"{"25":{"boss_id":"grothak","status":"active","hp_remaining":3,"future_field":17}}"#
            .to_owned(),
    );
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = [(victory, true), (loss, false)]
        .into_iter()
        .map(|(state, won)| {
            let repository = repository.clone();
            let snapshot = snapshot.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let mut commit = victory_commit(&snapshot, &state);
                if !won {
                    commit.echo = None;
                    commit.audit = Some(DigBossRuntimeAudit {
                        action_type: "boss_fight",
                        loss_to_reserve: 0,
                        target_id: None,
                        detail_json: r#"{"boss_id":"grothak","won":false}"#,
                        created_at: 1_700_000_000,
                    });
                }
                barrier.wait();
                repository.commit(commit).expect("boss outcome commit")
            })
        })
        .collect();
    let outcomes: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("boss outcome thread"))
        .collect();
    let applied: Vec<_> = outcomes
        .iter()
        .map(|outcome| matches!(outcome, DigBossRuntimeCommitOutcome::Applied(_)))
        .collect();
    assert_eq!(applied.iter().filter(|applied| **applied).count(), 1);
    assert!(outcomes.contains(&DigBossRuntimeCommitOutcome::Conflict));
    let victory_applied = applied[0];
    let connection = Connection::open(database.path()).expect("verify DB");
    let (audits, echoes, balance, depth): (i64, i64, i64, i64) = connection
        .query_row(
            "SELECT (SELECT COUNT(*) FROM dig_actions WHERE action_type='boss_fight'),
                    (SELECT COUNT(*) FROM dig_boss_echoes),
                    (SELECT jopacoin_balance FROM players
                      WHERE discord_id=?1 AND guild_id=?2),
                    (SELECT depth FROM tunnels WHERE discord_id=?1 AND guild_id=?2)",
            params![PLAYER, GUILD],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("single boss outcome");
    assert_eq!(audits, 1);
    assert_eq!(echoes, i64::from(victory_applied));
    assert_eq!(
        (balance, depth),
        if victory_applied {
            (165, 25)
        } else {
            (100, 20)
        }
    );
}

#[test]
fn audit_failure_rolls_back_actor_balance_tunnel_echo_and_ledger() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let state = victory_state(&snapshot);
    Connection::open(database.path())
        .expect("trigger DB")
        .execute_batch(
            "CREATE TRIGGER fail_boss_audit BEFORE INSERT ON dig_actions
             WHEN NEW.action_type='boss_fight'
             BEGIN SELECT RAISE(ABORT,'injected boss audit failure'); END;",
        )
        .expect("failure trigger");
    assert!(
        repository
            .commit(victory_commit(&snapshot, &state))
            .is_err()
    );
    let persisted = repository
        .snapshot(KEY)
        .expect("persisted")
        .expect("player");
    assert_eq!(persisted.depth, 24);
    assert_eq!(persisted.balance, 100);
    assert_eq!(persisted.boss_attempts, 2);
    assert!(persisted.cheer_data_json.is_some());
    let connection = Connection::open(database.path()).expect("verify DB");
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM economy_ledger_entries
                  WHERE account_id=?1 AND guild_id=?2 AND source='dig' AND delta=65",
                params![PLAYER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .expect("ledger"),
        0
    );
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM dig_boss_echoes", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("echo"),
        0
    );
}

fn paused_duel() -> DigBossPausedDuelRow {
    DigBossPausedDuelRow {
        key: KEY,
        boss_id: "grothak".to_owned(),
        boundary: 25,
        mechanic_id: "grothak_earthquake".to_owned(),
        risk_tier: "bold".to_owned(),
        wager: 20,
        player_hp: 3,
        boss_hp: 4,
        round_num: 2,
        round_log_json: r#"[{"round":1}]"#.to_owned(),
        pending_prompt_json: Some(r#"{"title":"Brace"}"#.to_owned()),
        rng_state: "seed:17".to_owned(),
        status_effects_json:
            r#"{"gear_snapshot_ids":[1,2],"armor_snapshot_id":2,"pet_boss_assist":{"bonus_pct":12}}"#
                .to_owned(),
        echo_applied: true,
        echo_killer_id: Some(90),
        player_hit: 0.42,
        player_damage: 2,
        boss_hit: 0.45,
        boss_damage: 1,
        critical_chance: 0.15,
        critical_bonus: 1,
        created_at: 1_700_000_000,
        last_interaction_at: 1_700_000_001,
    }
}

#[test]
fn paused_duel_survives_repository_recreation_and_is_claimed_once() {
    let database = fixture();
    DigBossRuntimeRepository::new(database.path())
        .restore_claimed_duel(&paused_duel())
        .expect("save duel");
    let recovered = DigBossRuntimeRepository::new(database.path())
        .active_duel(KEY)
        .expect("read duel")
        .expect("durable duel");
    assert_eq!(recovered, paused_duel());
    let repository = DigBossRuntimeRepository::new(database.path());
    assert_eq!(
        repository.claim_active_duel(KEY).expect("first claim"),
        Some(paused_duel())
    );
    assert_eq!(
        repository.claim_active_duel(KEY).expect("second claim"),
        None
    );
}

#[test]
fn deadline_claim_takes_only_a_pause_saved_by_its_cutoff_and_only_once() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    repository
        .restore_claimed_duel(&paused_duel())
        .expect("save duel");
    assert_eq!(
        repository
            .claim_active_duel_saved_by(KEY, 1_699_999_999)
            .expect("early claim"),
        None,
        "a pause saved after the cutoff is newer than the deadline"
    );
    assert!(repository.active_duel(KEY).expect("still paused").is_some());
    assert_eq!(
        repository
            .claim_active_duel_saved_by(KEY, 1_700_000_000)
            .expect("due claim"),
        Some(paused_duel())
    );
    assert_eq!(
        repository
            .claim_active_duel_saved_by(KEY, i64::MAX)
            .expect("second claim"),
        None
    );
}

fn stake_commit<'a>(
    snapshot: &'a DigBossRuntimeSnapshot,
    state: &'a DigBossRuntimeState,
    save_duel: Option<&'a DigBossPausedDuelRow>,
    abandon_duel: Option<&'a DigBossPausedDuelRow>,
) -> DigBossRuntimeCommit<'a> {
    DigBossRuntimeCommit {
        expected: snapshot,
        proposed: state,
        audit: (state.balance != snapshot.balance).then_some(DigBossRuntimeAudit {
            action_type: "boss_wager_escrow",
            loss_to_reserve: 0,
            target_id: None,
            detail_json: r#"{"boss_id":"grothak","wager":40}"#,
            created_at: 1_700_000_000,
        }),
        echo: None,
        artifact: None,
        bankruptcy_penalty: 0,
        vanity_tax: 0,
        low_priority_tax: 0,
        consume_lantern_id: None,
        save_duel,
        abandon_duel,
    }
}

fn balance(database: &FastTestDatabase) -> i64 {
    Connection::open(database.path())
        .expect("balance DB")
        .query_row(
            "SELECT jopacoin_balance FROM players WHERE discord_id=?1 AND guild_id=?2",
            params![PLAYER, GUILD],
            |row| row.get(0),
        )
        .expect("balance")
}

#[test]
fn escrowed_stake_and_its_paused_duel_commit_together() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let mut state = DigBossRuntimeState::from(&snapshot);
    state.balance -= 40;
    let mut duel = paused_duel();
    duel.wager = 40;
    let outcome = repository
        .commit(stake_commit(&snapshot, &state, Some(&duel), None))
        .expect("escrow");
    assert!(matches!(outcome, DigBossRuntimeCommitOutcome::Applied(_)));
    assert_eq!(balance(&database), 60);
    assert_eq!(repository.active_duel(KEY).expect("read"), Some(duel));
    let ledger: i64 = Connection::open(database.path())
        .expect("ledger DB")
        .query_row(
            "SELECT COUNT(*) FROM dig_actions
              WHERE actor_id=?1 AND guild_id=?2 AND action_type='boss_wager_escrow'
                AND jc_delta=-40",
            params![PLAYER, GUILD],
            |row| row.get(0),
        )
        .expect("escrow audit");
    assert_eq!(ledger, 1);
}

#[test]
fn escrow_never_replaces_an_active_duel_and_rolls_its_stake_back() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    assert!(
        repository
            .restore_claimed_duel(&paused_duel())
            .expect("existing duel")
    );
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let mut state = DigBossRuntimeState::from(&snapshot);
    state.balance -= 40;
    let mut newer = paused_duel();
    newer.wager = 40;
    assert!(matches!(
        repository.commit(stake_commit(&snapshot, &state, Some(&newer), None)),
        Err(DigBossRuntimeRepositoryError::DuelAlreadyActive)
    ));
    assert_eq!(balance(&database), 100);
    assert_eq!(
        repository.active_duel(KEY).expect("read"),
        Some(paused_duel())
    );
}

#[test]
fn abandoning_a_duel_deletes_exactly_that_row_in_the_settlement() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let state = DigBossRuntimeState::from(&snapshot);
    assert!(matches!(
        repository
            .commit(stake_commit(&snapshot, &state, None, Some(&paused_duel())))
            .expect("missing duel"),
        DigBossRuntimeCommitOutcome::Conflict
    ));
    assert!(
        repository
            .restore_claimed_duel(&paused_duel())
            .expect("paused duel")
    );
    assert!(matches!(
        repository
            .commit(stake_commit(&snapshot, &state, None, Some(&paused_duel())))
            .expect("abandon"),
        DigBossRuntimeCommitOutcome::Applied(_)
    ));
    assert_eq!(repository.active_duel(KEY).expect("read"), None);
}

#[test]
fn restoring_a_claimed_duel_never_overwrites_a_newer_pause() {
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    assert!(
        repository
            .restore_claimed_duel(&paused_duel())
            .expect("save")
    );
    let claimed = repository
        .claim_active_duel(KEY)
        .expect("claim")
        .expect("claimed duel");
    assert!(repository.restore_claimed_duel(&claimed).expect("restore"));
    assert_eq!(repository.active_duel(KEY).expect("read"), Some(claimed));
    repository.claim_active_duel(KEY).expect("claim again");

    let mut newer = paused_duel();
    newer.wager = 55;
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let state = DigBossRuntimeState::from(&snapshot);
    repository
        .commit(stake_commit(&snapshot, &state, Some(&newer), None))
        .expect("newer pause");
    assert!(
        !repository
            .restore_claimed_duel(&paused_duel())
            .expect("stale restore")
    );
    assert_eq!(repository.active_duel(KEY).expect("read"), Some(newer));
}

// tests/test_dig_pinnacle_combat.py::test_resumed_pinnacle_loss_ticks_snapshot_armor_after_swap
#[test]
fn resolution_wear_ticks_snapshot_loadout_and_loss_armor_after_swap() {
    let database = fixture();
    let connection = Connection::open(database.path()).expect("gear DB");
    for (slot, durability) in [("weapon", 3), ("armor", 2)] {
        connection
            .execute(
                "INSERT INTO dig_gear
                 (discord_id,guild_id,slot,tier,durability,equipped,acquired_at,source)
                 VALUES (?1,?2,?3,1,?4,1,100,'fixture')",
                params![PLAYER, GUILD, slot, durability],
            )
            .expect("snapshot gear");
    }
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository.gear_snapshot(KEY).expect("gear snapshot");
    assert_eq!(snapshot.gear_ids.len(), 2);
    connection
        .execute(
            "UPDATE dig_gear SET equipped=0 WHERE slot='armor' AND discord_id=?1 AND guild_id=?2",
            params![PLAYER, GUILD],
        )
        .expect("unequip old armor");
    connection
        .execute(
            "INSERT INTO dig_gear
             (discord_id,guild_id,slot,tier,durability,equipped,acquired_at,source)
             VALUES (?1,?2,'armor',2,9,1,101,'swap')",
            params![PLAYER, GUILD],
        )
        .expect("swap armor");
    let swapped_id = connection.last_insert_rowid();
    let receipt = repository
        .tick_gear_after_resolution(KEY, &snapshot, false)
        .expect("loss wear");
    assert_eq!(receipt.broken_ids, vec![snapshot.armor_id.expect("armor")]);
    assert_eq!(
        connection
            .query_row(
                "SELECT durability FROM dig_gear WHERE id=?1",
                [snapshot.gear_ids[0]],
                |row| row.get::<_, i64>(0),
            )
            .expect("weapon durability"),
        2
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT durability FROM dig_gear WHERE id=?1",
                [snapshot.armor_id.expect("armor")],
                |row| row.get::<_, i64>(0),
            )
            .expect("old armor durability"),
        0
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT durability FROM dig_gear WHERE id=?1",
                [swapped_id],
                |row| row.get::<_, i64>(0),
            )
            .expect("new armor durability"),
        9
    );
}

#[test]
fn scouting_relic_read_only_includes_equipped_relics_for_the_player_and_guild() {
    let database = fixture();
    let connection = Connection::open(database.path()).expect("artifact DB");
    for (player, guild, relic, equipped, id) in [
        (PLAYER, GUILD, 1, 1, "pinnacle:king:Echoes:scout_free"),
        (PLAYER, GUILD, 1, 0, "unequipped"),
        (PLAYER, GUILD, 0, 1, "not_relic"),
        (PLAYER - 1, GUILD, 1, 1, "other_player"),
        (PLAYER, GUILD + 1, 1, 1, "other_guild"),
    ] {
        connection.execute(
            "INSERT INTO dig_artifacts (discord_id,guild_id,artifact_id,found_at,is_relic,equipped)
             VALUES (?1,?2,?3,100,?4,?5)",
            params![player, guild, id, relic, equipped],
        ).expect("artifact");
    }
    assert_eq!(
        DigBossRuntimeRepository::new(database.path())
            .equipped_relic_ids(KEY)
            .expect("equipped relics"),
        ["pinnacle:king:Echoes:scout_free"]
    );
}

#[test]
fn base_lantern_is_claimed_once_while_great_lantern_remains_persistent() {
    let database = fixture();
    let connection = Connection::open(database.path()).expect("inventory DB");
    for item in ["lantern", "lantern", "great_lantern"] {
        connection
            .execute(
                "INSERT INTO dig_inventory
                 (discord_id,guild_id,item_type,queued,created_at)
                 VALUES (?1,?2,?3,0,100)",
                params![PLAYER, GUILD, item],
            )
            .expect("inventory item");
    }
    let repository = DigBossRuntimeRepository::new(database.path());
    let (lanterns, great) = repository.lantern_state(KEY).expect("lantern state");
    assert_eq!(lanterns.len(), 2);
    assert!(great);
    assert!(repository.consume_lantern(KEY, lanterns[0]).expect("claim"));
    assert!(!repository.consume_lantern(KEY, lanterns[0]).expect("retry"));
    let (remaining, great) = repository.lantern_state(KEY).expect("remaining state");
    assert_eq!(remaining, vec![lanterns[1]]);
    assert!(great);
}

#[test]
fn cheer_commit_guards_both_tunnels_and_creates_cheerer_atomically() {
    let database = fixture();
    let cheerer = PLAYER - 1;
    PlayerRepository::new(database.path())
        .add(&NewPlayer::new(cheerer, "cheerer", Some(GUILD)))
        .expect("cheerer player");
    let repository = DigBossRuntimeRepository::new(database.path());
    let snapshot = repository
        .cheer_snapshot(cheerer, PLAYER, GUILD)
        .expect("cheer snapshot")
        .expect("target");
    assert!(!snapshot.cheerer_tunnel_exists);
    let encoded = r#"[{"cheerer_id":-83002,"expires_at":1700003600}]"#;
    assert_eq!(
        repository
            .commit_cheer(DigBossCheerCommit {
                expected: &snapshot,
                proposed_target_cheer_data_json: encoded,
                cheerer_last_cheer_at: 1_700_000_000,
                create_cheerer_tunnel_name: "Atomic Cheer",
            })
            .expect("commit cheer"),
        DigBossCheerCommitOutcome::Applied
    );
    assert_eq!(
        repository
            .commit_cheer(DigBossCheerCommit {
                expected: &snapshot,
                proposed_target_cheer_data_json: encoded,
                cheerer_last_cheer_at: 1_700_000_000,
                create_cheerer_tunnel_name: "Atomic Cheer",
            })
            .expect("stale retry"),
        DigBossCheerCommitOutcome::Conflict
    );
    let connection = Connection::open(database.path()).expect("verify cheer DB");
    let (name, last_cheer): (String, i64) = connection
        .query_row(
            "SELECT tunnel_name,last_cheer_at FROM tunnels
              WHERE discord_id=?1 AND guild_id=?2",
            params![cheerer, GUILD],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("cheerer tunnel");
    assert_eq!(name, "Atomic Cheer");
    assert_eq!(last_cheer, 1_700_000_000);
    assert_eq!(
        connection
            .query_row(
                "SELECT cheer_data FROM tunnels WHERE discord_id=?1 AND guild_id=?2",
                params![PLAYER, GUILD],
                |row| row.get::<_, String>(0),
            )
            .expect("target cheer data"),
        encoded
    );
}

#[test]
fn lantern_claim_rides_inside_the_guarded_settlement() {
    // The tunnel CAS compares only the tunnel and player snapshot, so a writer
    // that already claimed the Lantern does not fail it. Claiming the row in a
    // later transaction would report Conflict for a settlement that had
    // already committed, and callers read Conflict as "nothing was applied".
    let database = fixture();
    let connection = Connection::open(database.path()).expect("inventory DB");
    connection
        .execute(
            "INSERT INTO dig_inventory
             (discord_id,guild_id,item_type,queued,created_at)
             VALUES (?1,?2,'lantern',0,100)",
            params![PLAYER, GUILD],
        )
        .expect("seed lantern");
    drop(connection);
    let repository = DigBossRuntimeRepository::new(database.path());
    let (lanterns, _) = repository.lantern_state(KEY).expect("lantern state");
    let lantern_id = lanterns[0];
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let state = victory_state(&snapshot);

    let mut commit = victory_commit(&snapshot, &state);
    commit.consume_lantern_id = Some(lantern_id);
    let outcome = repository.commit(commit).expect("settlement");
    assert!(matches!(outcome, DigBossRuntimeCommitOutcome::Applied(_)));
    assert!(
        repository
            .lantern_state(KEY)
            .expect("remaining lanterns")
            .0
            .is_empty(),
        "the Lantern is claimed by the settlement itself"
    );
}

#[test]
fn a_lost_lantern_race_rolls_the_whole_settlement_back() {
    let database = fixture();
    let connection = Connection::open(database.path()).expect("inventory DB");
    connection
        .execute(
            "INSERT INTO dig_inventory
             (discord_id,guild_id,item_type,queued,created_at)
             VALUES (?1,?2,'lantern',0,100)",
            params![PLAYER, GUILD],
        )
        .expect("seed lantern");
    drop(connection);
    let repository = DigBossRuntimeRepository::new(database.path());
    let (lanterns, _) = repository.lantern_state(KEY).expect("lantern state");
    let lantern_id = lanterns[0];
    let snapshot = repository.snapshot(KEY).expect("snapshot").expect("player");
    let state = victory_state(&snapshot);
    let balance_before = snapshot.balance;

    // Another writer claims the Lantern first.
    assert!(repository.consume_lantern(KEY, lantern_id).expect("claim"));

    let mut commit = victory_commit(&snapshot, &state);
    commit.consume_lantern_id = Some(lantern_id);
    let outcome = repository.commit(commit).expect("settlement");

    assert!(
        matches!(outcome, DigBossRuntimeCommitOutcome::Conflict),
        "a lost Lantern race reports Conflict, got {outcome:?}"
    );
    let after = repository
        .snapshot(KEY)
        .expect("snapshot after")
        .expect("player");
    assert_eq!(
        after.balance, balance_before,
        "Conflict must mean nothing was applied"
    );
    assert_eq!(after.depth, snapshot.depth);
}

/// Boss echoes are keyed by guild and boss, expire at `weakened_until`, and a
/// newer kill overwrites the killer and restarts the window.
#[test]
fn boss_echoes_are_guild_and_boss_scoped_expire_and_overwrite() {
    const OTHER_GUILD: i64 = -83_003;
    let database = fixture();
    let repository = DigBossRuntimeRepository::new(database.path());
    assert_eq!(
        repository.active_echo(GUILD, "grothak", 1_000).unwrap(),
        None
    );
    let mut connection = Connection::open(database.path()).expect("echo connection");
    let transaction = connection.transaction().expect("echo transaction");
    for (guild_id, boss_id, depth, killer_id, weakened_until) in [
        (GUILD, "magmus_rex", 75, 111, 1_060),
        (GUILD, "magmus_rex", 75, 222, 4_610),
        (GUILD, "crystalia", 50, 2, 1_060),
        (OTHER_GUILD, "magmus_rex", 75, 333, 4_610),
    ] {
        upsert_echo(
            &transaction,
            guild_id,
            DigBossRuntimeEcho {
                boss_id,
                depth,
                killer_id,
                weakened_until,
            },
        )
        .expect("upsert echo");
    }
    transaction.commit().expect("commit echoes");

    assert_eq!(
        repository.active_echo(GUILD, "magmus_rex", 1_100).unwrap(),
        Some((75, 222, 4_610))
    );
    assert_eq!(
        repository.active_echo(GUILD, "crystalia", 1_001).unwrap(),
        Some((50, 2, 1_060))
    );
    assert_eq!(
        repository.active_echo(GUILD, "crystalia", 1_060).unwrap(),
        None
    );
    assert_eq!(
        repository.active_echo(GUILD, "grothak", 1_001).unwrap(),
        None
    );
    assert_eq!(
        repository
            .active_echo(OTHER_GUILD, "magmus_rex", 1_100)
            .unwrap(),
        Some((75, 333, 4_610))
    );
}
