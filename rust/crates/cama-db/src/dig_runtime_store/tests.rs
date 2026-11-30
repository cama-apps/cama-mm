use rusqlite::Connection;
use tempfile::NamedTempFile;

use super::*;
use crate::test_support::copy_migrated_database;

const USER: i64 = 91_001;
const GUILD: i64 = 91_002;

fn fixture() -> NamedTempFile {
    let database = NamedTempFile::new().expect("temporary database");
    copy_migrated_database(database.path()).expect("migrated schema");
    let connection = Connection::open(database.path()).expect("fixture connection");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match runtime foreign-key behavior");
    connection
        .execute(
            "INSERT INTO players
                (discord_id,guild_id,discord_username,jopacoin_balance)
             VALUES (?1,?2,'runtime-store',100)",
            rusqlite::params![USER, GUILD],
        )
        .expect("player");
    database
}

fn open(database: &NamedTempFile) -> Connection {
    let connection = Connection::open(database.path()).expect("connection");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("pragma");
    connection
}

#[test]
fn tunnel_roundtrips_through_insert_and_full_select() {
    let database = fixture();
    let connection = open(&database);
    assert_eq!(tunnel(&connection, USER, GUILD).expect("select"), None);

    let mut row = DigRuntimeTunnel::new(USER, GUILD, "The Test Burrow");
    row.depth = 12;
    row.max_depth = 20;
    row.total_digs = 3;
    row.last_dig_at = Some(1_699_999_000);
    row.stat_survival = 7;
    row.auto_buy_torch = true;
    row.mutations = Some("[\"gills\"]".to_owned());
    assert_eq!(insert_tunnel(&connection, &row).expect("insert"), 1);

    let loaded = tunnel(&connection, USER, GUILD)
        .expect("select")
        .expect("tunnel row");
    assert_eq!(loaded, row);
}

#[test]
fn null_tunnel_name_loads_as_unnamed_tunnel_without_the_owner_id() {
    let database = fixture();
    let connection = open(&database);
    insert_tunnel(
        &connection,
        &DigRuntimeTunnel::new(USER, GUILD, "The Test Burrow"),
    )
    .expect("insert");
    connection
        .execute(
            "UPDATE tunnels SET tunnel_name=NULL WHERE discord_id=?1 AND guild_id=?2",
            rusqlite::params![USER, GUILD],
        )
        .expect("clear name");
    let loaded = tunnel(&connection, USER, GUILD)
        .expect("select")
        .expect("tunnel row");
    assert_eq!(loaded.tunnel_name, "Unnamed Tunnel");
    assert!(!loaded.tunnel_name.contains(&USER.to_string()));
}

#[test]
fn update_tunnel_cas_requires_the_expected_version() {
    let database = fixture();
    let connection = open(&database);
    let mut row = DigRuntimeTunnel::new(USER, GUILD, "The Test Burrow");
    insert_tunnel(&connection, &row).expect("insert");

    row.depth = 5;
    row.total_digs = 1;
    row.last_dig_at = Some(9);
    assert_eq!(
        update_tunnel_cas(&connection, &row, Some(99), Some(99), Some(99)).expect("stale cas"),
        0
    );
    assert_eq!(
        update_tunnel_cas(&connection, &row, Some(0), Some(0), None).expect("cas"),
        1
    );
    let loaded = tunnel(&connection, USER, GUILD)
        .expect("select")
        .expect("tunnel row");
    assert_eq!(loaded.depth, 5);
    assert_eq!(loaded.last_dig_at, Some(9));
}

#[test]
fn player_balance_helpers_apply_the_exact_cas_semantics() {
    let database = fixture();
    let mut db = open(&database);
    let connection = db.transaction().unwrap();
    assert_eq!(
        player_balance(&connection, USER, GUILD).expect("balance"),
        Some(100)
    );
    assert!(player_exists(&connection, USER, GUILD).expect("exists"));
    assert_eq!(
        update_player_balance_coalesce_cas(&connection, 90, USER, GUILD, 99).expect("stale cas"),
        0
    );
    assert_eq!(
        update_player_balance_coalesce_cas(&connection, 80, USER, GUILD, 100).expect("cas"),
        1
    );
    assert_eq!(
        debit_player_balance(&connection, 30, USER, GUILD).expect("debit"),
        1
    );
    assert_eq!(
        player_balance(&connection, USER, GUILD).expect("balance"),
        Some(50)
    );
    let collected = connection
        .query_row(
            "SELECT total_collected FROM nonprofit_fund WHERE guild_id=?1",
            [GUILD],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(collected, 50);
}

#[test]
fn dig_action_insert_returns_the_row_id_and_detail_updates_are_scoped() {
    let database = fixture();
    let connection = open(&database);
    let action_id = insert_dig_action(
        &connection,
        GUILD,
        USER,
        None,
        "dig",
        0,
        1,
        7,
        "{\"kind\":\"test\"}",
        1_700_000_100,
    )
    .expect("insert");
    assert!(action_id > 0);
    assert_eq!(
        dig_action_detail(&connection, action_id).expect("detail"),
        Some(Some("{\"kind\":\"test\"}".to_owned()))
    );
    assert!(
        dig_action_exists_for_actor(&connection, action_id, USER, GUILD).expect("actor exists")
    );
    assert!(
        !dig_action_exists_for_actor(&connection, action_id, USER + 1, GUILD).expect("wrong actor")
    );
    assert!(
        !dig_action_exists_for_actor(&connection, action_id, USER, GUILD + 1).expect("wrong guild")
    );
    assert_eq!(
        update_dig_action_detail_for_actor(&connection, "{}", action_id, USER + 1, GUILD)
            .expect("scoped update"),
        0
    );
    assert_eq!(
        update_dig_action_detail_for_actor(&connection, "{}", action_id, USER, GUILD)
            .expect("scoped update"),
        1
    );
    assert!(
        dig_action_details_for_delivery(&connection, GUILD, Some(USER), None, 10)
            .expect("pending")
            .is_empty(),
        "a detail without a delivery projection is never a delivery candidate"
    );
}

#[test]
fn delivery_scan_window_covers_pending_rows_not_the_oldest_actions() {
    let database = fixture();
    let connection = open(&database);
    let delivered = r#"{"delivery":{"blood_pact":{"Applied":{"skimmed":0}},"render":{"kind":"Normal"},"main_delivered_at":1700000001,"event_delivered_at":null}}"#;
    for index in 0..12 {
        insert_dig_action(
            &connection,
            GUILD,
            USER,
            None,
            "dig",
            index,
            index + 1,
            1,
            delivered,
            1_700_000_000 + index,
        )
        .expect("delivered row");
    }
    let candidates = [
        // Main part still owed.
        r#"{"delivery":{"blood_pact":"Skipped","render":{"kind":"Normal"},"main_delivered_at":null,"event_delivered_at":null}}"#,
        // Blood Pact effect not yet settled.
        r#"{"delivery":{"blood_pact":"Pending","render":{"kind":"Normal"},"main_delivered_at":1700000001,"event_delivered_at":null}}"#,
        // Row written before Blood Pact admission: no key reads as Pending.
        r#"{"delivery":{"render":{"kind":"Normal"},"main_delivered_at":1700000001,"event_delivered_at":null}}"#,
        // Event render still owes its event part.
        r#"{"delivery":{"blood_pact":"Skipped","render":{"kind":"Event"},"main_delivered_at":1700000001,"event_delivered_at":null}}"#,
    ];
    for (index, detail) in candidates.iter().enumerate() {
        insert_dig_action(
            &connection,
            GUILD,
            USER,
            None,
            "dig",
            20,
            21,
            1,
            detail,
            1_700_000_100 + index as i64,
        )
        .expect("pending row");
    }
    // Fully delivered non-event rows and rows of other action types are not candidates.
    insert_dig_action(
        &connection,
        GUILD,
        USER,
        None,
        "help",
        20,
        21,
        1,
        candidates[0],
        1_700_000_200,
    )
    .expect("other action type");

    let found = dig_action_details_for_delivery(&connection, GUILD, Some(USER), None, 10)
        .expect("pending scan");
    assert_eq!(
        found,
        candidates
            .iter()
            .map(|detail| Some((*detail).to_owned()))
            .collect::<Vec<_>>(),
        "every pending row must be found past twelve delivered ones, oldest first"
    );
    assert_eq!(
        dig_action_details_for_delivery(&connection, GUILD, Some(USER), None, 2)
            .expect("bounded scan")
            .len(),
        2,
        "the limit bounds the pending rows returned"
    );
    assert!(
        dig_action_details_for_delivery(&connection, GUILD, Some(USER + 1), None, 10)
            .expect("other actor")
            .is_empty()
    );
}

#[test]
fn ledger_context_is_installed_and_cleared() {
    let database = fixture();
    let connection = open(&database);
    set_ledger_context(
        &connection,
        "dig",
        USER,
        "event",
        "test",
        "dig paid cost",
        "{}",
    )
    .expect("set");
    let row: (String, i64) = connection
        .query_row(
            "SELECT source, actor_id FROM economy_ledger_context WHERE id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("context row");
    assert_eq!(row, ("dig".to_owned(), USER));
    clear_ledger_context(&connection).expect("clear");
    let count: i64 = connection
        .query_row("SELECT COUNT(*) FROM economy_ledger_context", [], |row| {
            row.get(0)
        })
        .expect("count");
    assert_eq!(count, 0);
}

#[test]
fn inventory_artifact_and_gear_sync_upsert_by_row_id() {
    let database = fixture();
    let connection = open(&database);
    sync_inventory(
        &connection,
        &[DigRuntimeInventoryItem {
            id: 0,
            item_type: "torch".to_owned(),
            queued: true,
        }],
        USER,
        GUILD,
        1_700_000_000,
    )
    .expect("insert path");
    let items = inventory(&connection, USER, GUILD).expect("inventory");
    assert_eq!(items.len(), 1);
    assert!(items[0].queued);
    assert!(inventory_item_exists(&connection, items[0].id, USER, GUILD).expect("exists"));

    let mut updated = items[0].clone();
    updated.queued = false;
    sync_inventory(&connection, &[updated], USER, GUILD, 1_700_000_001).expect("update path");
    let items = inventory(&connection, USER, GUILD).expect("inventory");
    assert_eq!(items.len(), 1);
    assert!(!items[0].queued);
    assert_eq!(
        delete_inventory_item(&connection, items[0].id, USER, GUILD).expect("delete"),
        1
    );

    sync_artifacts(
        &connection,
        &[DigRuntimeArtifact {
            id: 0,
            artifact_id: "old_boot".to_owned(),
            is_relic: false,
            equipped: false,
        }],
        USER,
        GUILD,
        1_700_000_000,
    )
    .expect("artifact insert");
    assert_eq!(
        artifacts(&connection, USER, GUILD)
            .expect("artifacts")
            .len(),
        1
    );

    sync_gear(
        &connection,
        &[DigRuntimeGear {
            id: 0,
            slot: "armor".to_owned(),
            tier: 1,
            durability: 10,
            equipped: true,
            acquired_at: 0,
            source: "shop".to_owned(),
            item_id: None,
        }],
        USER,
        GUILD,
        1_700_000_000,
    )
    .expect("gear insert");
    let gear_rows = gear(&connection, USER, GUILD).expect("gear");
    assert_eq!(gear_rows.len(), 1);
    // A zero acquisition timestamp is replaced by `now` on insert.
    assert_eq!(gear_rows[0].acquired_at, 1_700_000_000);

    assert_eq!(
        insert_starter_weapon(&connection, USER, GUILD, 2, 1_700_000_002).expect("starter"),
        1
    );
    assert_eq!(
        insert_starter_weapon(&connection, USER, GUILD, 2, 1_700_000_003).expect("duplicate"),
        0
    );
}

#[test]
fn leaderboard_projections_keep_their_ordering() {
    let database = fixture();
    let connection = open(&database);
    for (offset, depth, prestige, best_run) in [(0, 10, 0, 5), (1, 30, 0, 0), (2, 20, 1, 9)] {
        let mut row = DigRuntimeTunnel::new(USER + offset, GUILD, "The Test Burrow");
        row.depth = depth;
        row.prestige_level = prestige;
        row.best_run_score = best_run;
        insert_tunnel(&connection, &row).expect("insert");
    }

    let by_depth = top_tunnel_depth_rows(&connection, GUILD).expect("depth rows");
    assert_eq!(
        by_depth
            .iter()
            .map(|row| (row.2, row.3))
            .collect::<Vec<_>>(),
        vec![(USER + 1, 0), (USER + 2, 1), (USER, 0)]
    );
    assert_eq!(
        by_depth.iter().map(|row| row.1).collect::<Vec<_>>(),
        vec![30, 20, 10]
    );
    let fame_runtime = hall_of_fame_depth_rows(&connection, GUILD).expect("fame runtime");
    assert_eq!(
        fame_runtime.iter().map(|row| row.1).collect::<Vec<_>>(),
        vec![USER + 2, USER]
    );
}

#[test]
fn slow_drip_claim_cas_and_insert_race_semantics() {
    let database = fixture();
    let connection = open(&database);
    assert_eq!(
        update_slow_drip_claim_cas(&connection, 5, 100, USER, GUILD, "2026-09-01", 0, 0)
            .expect("missing row"),
        0
    );
    assert_eq!(
        insert_slow_drip_claim(&connection, USER, GUILD, "2026-09-01", 5, 100).expect("insert"),
        1
    );
    assert_eq!(
        insert_slow_drip_claim(&connection, USER, GUILD, "2026-09-01", 9, 300)
            .expect("conflict insert"),
        0
    );
    assert_eq!(
        update_slow_drip_claim_cas(&connection, 5, 200, USER, GUILD, "2026-09-01", 5, 100)
            .expect("cas"),
        1
    );
}

#[test]
fn pending_delivery_scan_searches_the_pending_delivery_index() {
    let database = fixture();
    let connection = open(&database);
    let mut statement = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {PENDING_DIG_DELIVERY_SQL}"))
        .expect("explain pending delivery scan");
    let plan = statement
        .query_map(
            params![
                GUILD,
                Option::<i64>::None,
                Option::<i64>::None,
                Option::<i64>::None,
                10_i64
            ],
            |row| row.get::<_, String>(3),
        )
        .expect("query plan rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("query plan text")
        .join("\n");
    assert!(
        plan.contains("USING INDEX idx_dig_actions_pending_delivery"),
        "READY recovery and /dig go must only visit undelivered rows: {plan}"
    );
    assert!(!plan.contains("SCAN dig_actions"), "{plan}");
    assert!(
        !plan.contains("TEMP B-TREE FOR ORDER BY"),
        "the index must serve the scan order so LIMIT stops early instead of \
         sorting every dig row of the guild: {plan}"
    );
}

#[test]
fn delivery_scan_cost_does_not_grow_with_delivered_history() {
    let delivered = r#"{"delivery":{"blood_pact":"Skipped","render":{"kind":"Normal"},"main_delivered_at":1700000001,"event_delivered_at":null}}"#;
    let pending = r#"{"delivery":{"blood_pact":"Skipped","render":{"kind":"Normal"},"main_delivered_at":null,"event_delivered_at":null}}"#;
    let scan_steps = |delivered_rows: i64| {
        let database = fixture();
        let connection = open(&database);
        for index in 0..delivered_rows {
            insert_dig_action(
                &connection,
                GUILD,
                USER,
                None,
                "dig",
                index,
                index + 1,
                1,
                delivered,
                1_700_000_000 + index,
            )
            .expect("delivered row");
        }
        insert_dig_action(
            &connection,
            GUILD,
            USER,
            None,
            "dig",
            0,
            1,
            1,
            pending,
            1_800_000_000,
        )
        .expect("pending row");
        let mut statement = connection
            .prepare(PENDING_DIG_DELIVERY_SQL)
            .expect("prepare scan");
        let rows = statement
            .query_map(
                params![
                    GUILD,
                    Some(USER),
                    Option::<i64>::None,
                    Option::<i64>::None,
                    10_i64
                ],
                |row| row.get::<_, Option<String>>(0),
            )
            .expect("scan")
            .collect::<Result<Vec<_>, _>>()
            .expect("scan rows");
        assert_eq!(rows, vec![Some(pending.to_owned())]);
        statement.get_status(rusqlite::StatementStatus::VmStep)
    };
    let without_history = scan_steps(0);
    let with_history = scan_steps(500);
    assert_eq!(
        with_history, without_history,
        "delivered rows must not be visited or JSON-parsed by the pending scan"
    );
}

#[test]
fn delivery_scan_cursor_resumes_after_the_previous_page() {
    let database = fixture();
    let connection = open(&database);
    let pending = r#"{"delivery":{"blood_pact":"Skipped","render":{"kind":"Normal"},"main_delivered_at":null,"event_delivered_at":null}}"#;
    // Three rows share one second, so the cursor must break ties on id.
    let created_at = [1_700_000_000, 1_700_000_000, 1_700_000_000, 1_700_000_001];
    let mut ids = Vec::new();
    for (index, created_at) in created_at.into_iter().enumerate() {
        let index = i64::try_from(index).expect("index");
        ids.push(
            insert_dig_action(
                &connection,
                GUILD,
                USER,
                None,
                "dig",
                index,
                index + 1,
                1,
                pending,
                created_at,
            )
            .expect("pending row"),
        );
    }
    let page = |after: Option<(i64, i64)>, limit: i64| {
        dig_action_details_for_delivery(&connection, GUILD, None, after, limit)
            .expect("paged scan")
            .len()
    };
    assert_eq!(page(None, 2), 2);
    assert_eq!(page(Some((created_at[1], ids[1])), 2), 2);
    assert_eq!(page(Some((created_at[2], ids[2])), 2), 1);
    assert_eq!(page(Some((created_at[3], ids[3])), 2), 0);
    assert_eq!(
        page(Some((created_at[0] - 1, i64::MAX)), 10),
        4,
        "a cursor before the first row's second still finds every row"
    );
}

#[test]
fn placeholder_tunnel_names_are_repaired_once_and_chosen_names_are_kept() {
    let database = fixture();
    let mut connection = open(&database);
    let rows = [
        (USER, GUILD, format!("Miner {USER}")),
        (-USER, GUILD, format!("Miner {}", -USER)),
        // Another player's ID, a near miss, and a chosen name stay as they are.
        (USER + 1, GUILD, format!("Miner {USER}")),
        (USER + 2, GUILD, format!("Miner {} ", USER + 2)),
        (USER + 3, GUILD, "Miner Joe".to_owned()),
    ];
    for (discord_id, guild_id, name) in &rows {
        let mut row = DigRuntimeTunnel::new(*discord_id, *guild_id, name.clone());
        row.depth = 3;
        insert_tunnel(&connection, &row).expect("insert");
    }
    let mut counter = 0;
    let renamed = repair_placeholder_tunnel_names(&mut connection, || {
        counter += 1;
        format!("The Repaired Burrow {counter}")
    })
    .expect("repair");
    assert_eq!(renamed, 2);
    let name = |discord_id: i64| -> String {
        connection
            .query_row(
                "SELECT tunnel_name FROM tunnels WHERE discord_id=?1 AND guild_id=?2",
                rusqlite::params![discord_id, GUILD],
                |row| row.get(0),
            )
            .expect("tunnel name")
    };
    assert!(name(USER).starts_with("The Repaired Burrow"));
    assert!(name(-USER).starts_with("The Repaired Burrow"));
    assert_eq!(name(USER + 1), format!("Miner {USER}"));
    assert_eq!(name(USER + 2), format!("Miner {} ", USER + 2));
    assert_eq!(name(USER + 3), "Miner Joe");
    assert_eq!(
        repair_placeholder_tunnel_names(&mut connection, || unreachable!("nothing left"))
            .expect("idempotent retry"),
        0
    );
}
