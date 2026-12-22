use std::path::Path;
use std::sync::Barrier;
use std::thread;

use rusqlite::{Connection, params};
use tempfile::NamedTempFile;

use super::{
    RecalibrationConfig, RecalibrationOutcome, RecalibrationRejection, RecalibrationRepository,
    RecalibrationSuccess,
};
use crate::test_support::{
    FastTestDatabase, copy_migrated_database, fast_migrated_database, open_test_database,
};

const GUILD: i64 = 987_654_321;
const OTHER_GUILD: i64 = 987_654_322;
const PLAYER: i64 = 12_345;
const NOW: i64 = 10_000;
const COOLDOWN: i64 = 3_600;
const MANA_DAY: &str = "2026-02-03";
/// A configured OpenSkill system's fingerprint, distinct from the default.
const CONFIGURED_FINGERPRINT: &str = "0123456789abcdef";

fn recalibrations(path: &Path) -> RecalibrationRepository {
    RecalibrationRepository::new(
        path,
        RecalibrationConfig {
            cooldown_seconds: COOLDOWN,
            initial_rd: 350.0,
            initial_volatility: 0.06,
            openskill_algorithm_fingerprint: CONFIGURED_FINGERPRINT.to_owned(),
        },
    )
}

struct Fixture {
    database: FastTestDatabase,
    recalibrations: RecalibrationRepository,
}

impl Fixture {
    fn new() -> Self {
        let database = fast_migrated_database();
        let recalibrations = recalibrations(database.path());
        Self {
            database,
            recalibrations,
        }
    }

    /// A fixture holding one player who has played enough games.
    fn with_player(rating: f64, rd: f64, os_sigma: Option<f64>) -> Self {
        let fixture = Self::new();
        seed_player(&fixture.connection(), GUILD, rating, rd, os_sigma, 5);
        fixture
    }

    fn connection(&self) -> Connection {
        open_test_database(self.database.path())
    }

    fn last_recalibration(&self, at: i64, total: i64) {
        self.connection()
            .execute(
                "INSERT INTO recalibration_state (
                     discord_id,guild_id,last_recalibration_at,total_recalibrations
                 ) VALUES (?1,?2,?3,?4)",
                params![PLAYER, GUILD, at, total],
            )
            .expect("seed recalibration state");
    }

    fn recalibrate_at(&self, now: i64) -> RecalibrationOutcome {
        self.recalibrations
            .recalibrate(PLAYER, GUILD, now)
            .expect("recalibration transaction")
    }

    fn recalibrated(&self) -> RecalibrationSuccess {
        self.recalibrate_at(NOW).expect("eligible player")
    }

    fn rejection(&self) -> RecalibrationRejection {
        self.recalibrate_at(NOW).expect_err("ineligible player")
    }

    /// The stored rating, deviation, volatility and OpenSkill sigma.
    fn stored_rating(&self) -> (f64, f64, f64, Option<f64>) {
        self.connection()
            .query_row(
                "SELECT glicko_rating,glicko_rd,glicko_volatility,os_sigma
                 FROM players WHERE discord_id=?1 AND guild_id=?2",
                params![PLAYER, GUILD],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .expect("read stored rating")
    }
}

fn seed_player(
    connection: &Connection,
    guild_id: i64,
    rating: f64,
    rd: f64,
    os_sigma: Option<f64>,
    wins: i64,
) {
    connection
        .execute(
            "INSERT INTO players (
                 discord_id,guild_id,discord_username,glicko_rating,
                 glicko_rd,glicko_volatility,os_sigma,wins,jopacoin_balance
             ) VALUES (?1,?2,'player',?3,?4,0.05,?5,?6,100)",
            params![PLAYER, guild_id, rating, rd, os_sigma, wins],
        )
        .expect("seed recalibration player");
}

#[test]
fn recent_rating_history_queries_use_chronology_indexes() {
    let fixture = Fixture::new();
    let connection = fixture.connection();
    let plan = |sql: &str| {
        connection
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("prepare history query plan")
            .query_map([], |row| row.get::<_, String>(3))
            .expect("explain history query")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect history query plan")
            .join("\n")
    };
    for (sql, index) in [
        (
            "SELECT * FROM rating_history WHERE guild_id = 1
             ORDER BY timestamp DESC LIMIT 2000",
            "idx_rating_history_guild_time",
        ),
        (
            "SELECT * FROM rating_history WHERE discord_id = 1 AND guild_id = 1
             ORDER BY timestamp DESC LIMIT 50",
            "idx_rating_history_guild_player_time",
        ),
    ] {
        let plan = plan(sql);
        assert!(plan.contains(index), "{plan}");
        assert!(!plan.contains("TEMP B-TREE FOR ORDER BY"), "{plan}");
    }
}

#[test]
fn ineligible_players_are_rejected_with_the_reason() {
    let fixture = Fixture::new();
    assert_eq!(fixture.rejection(), RecalibrationRejection::NotRegistered);

    seed_player(&fixture.connection(), GUILD, 1_500.0, 200.0, None, 4);
    assert_eq!(
        fixture.rejection(),
        RecalibrationRejection::InsufficientGames {
            games_played: 4,
            min_games: 5,
        }
    );

    fixture
        .connection()
        .execute("UPDATE players SET wins=5, glicko_rating=NULL", [])
        .expect("clear rating");
    assert_eq!(fixture.rejection(), RecalibrationRejection::NoRating);
}

#[test]
fn recalibration_resets_uncertainty_and_preserves_the_rating() {
    let fixture = Fixture::with_player(1_500.0, 80.0, Some(3.0));
    let success = fixture.recalibrated();
    assert_eq!(success.rating, 1_500.0);
    assert_eq!((success.old_rd, success.new_rd), (80.0, 250.0));
    assert_eq!(success.old_os_sigma, Some(3.0));
    assert_eq!(success.total_recalibrations, 1);
    assert_eq!(success.cooldown_ends_at, NOW + COOLDOWN);
    assert_eq!(success.cost, 0);

    let (rating, rd, volatility, sigma) = fixture.stored_rating();
    assert_eq!((rating, rd, volatility), (1_500.0, 250.0, 0.06));
    assert_eq!(sigma, success.new_os_sigma);
    assert!((sigma.expect("reset sigma") - 25.0 / 3.0).abs() < 1e-12);
    let snapshot: f64 = fixture
        .connection()
        .query_row(
            "SELECT rating_at_recalibration FROM recalibration_state",
            [],
            |row| row.get(0),
        )
        .expect("read rating snapshot");
    assert_eq!(snapshot, 1_500.0);
}

#[test]
fn recalibration_caps_a_legacy_deviation_before_display_and_persistence() {
    let fixture = Fixture::with_player(1_500.0, 350.0, None);
    let success = fixture.recalibrated();
    assert_eq!((success.old_rd, success.new_rd), (250.0, 250.0));
    assert_eq!(fixture.stored_rating().1, 250.0);
}

#[test]
fn recalibration_stamps_the_configured_openskill_fingerprint() {
    let fixture = Fixture::with_player(1_500.0, 200.0, Some(4.0));
    fixture.recalibrated();
    let stamps: (String, String) = fixture
        .connection()
        .query_row(
            "SELECT p.os_algorithm_fingerprint, e.os_algorithm_fingerprint
             FROM players p JOIN openskill_rating_events e USING (discord_id, guild_id)
             WHERE discord_id=?1 AND guild_id=?2",
            params![PLAYER, GUILD],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read stamps");
    assert_eq!(
        stamps,
        (
            CONFIGURED_FINGERPRINT.to_owned(),
            CONFIGURED_FINGERPRINT.to_owned()
        )
    );
}

#[test]
fn cooldown_blocks_until_it_ends_and_is_scoped_to_the_guild() {
    let fixture = Fixture::with_player(1_500.0, 80.0, None);
    seed_player(&fixture.connection(), OTHER_GUILD, 1_500.0, 80.0, None, 5);
    fixture.last_recalibration(NOW, 2);
    let cooldown_ends_at = NOW + COOLDOWN;
    assert_eq!(
        fixture.recalibrate_at(cooldown_ends_at - 1),
        Err(RecalibrationRejection::OnCooldown { cooldown_ends_at })
    );
    assert_eq!(fixture.stored_rating().1, 80.0);
    let other_guild = fixture
        .recalibrations
        .recalibrate(PLAYER, OTHER_GUILD, NOW)
        .expect("recalibration transaction");
    assert_eq!(other_guild.expect("no cooldown").total_recalibrations, 1);

    let success = fixture
        .recalibrate_at(cooldown_ends_at)
        .expect("cooldown over");
    assert_eq!(success.total_recalibrations, 3);
}

/// `/admin resetrecalibrationcooldown` stores zero instead of clearing the row.
#[test]
fn a_reset_cooldown_allows_the_next_recalibration() {
    let fixture = Fixture::with_player(1_500.0, 80.0, None);
    fixture.last_recalibration(0, 1);
    let success = fixture.recalibrate_at(1).expect("cooldown was reset");
    assert_eq!(success.total_recalibrations, 2);
}

#[test]
fn purchases_charge_the_player_and_reject_an_unaffordable_price() {
    let fixture = Fixture::with_player(1_500.0, 80.0, None);
    let purchase = |base_cost| {
        fixture
            .recalibrations
            .purchase(PLAYER, GUILD, NOW, base_cost, MANA_DAY)
            .expect("recalibration transaction")
    };
    assert_eq!(
        purchase(101),
        Err(RecalibrationRejection::InsufficientBalance {
            cost: 101,
            balance: 100,
        })
    );
    assert_eq!(fixture.stored_rating().1, 80.0);

    fixture
        .connection()
        .execute(
            "INSERT INTO player_mana(
                 discord_id,guild_id,current_land,assigned_date,consumed_today
             ) VALUES (?1,?2,'Island',?3,0)",
            params![PLAYER, GUILD, MANA_DAY],
        )
        .expect("draw an Island");
    assert_eq!(purchase(101).expect("discounted purchase").cost, 90);
    let balances: (i64, i64) = fixture
        .connection()
        .query_row(
            "SELECT jopacoin_balance,
                    (SELECT total_collected FROM nonprofit_fund WHERE guild_id=?2)
             FROM players WHERE discord_id=?1 AND guild_id=?2",
            params![PLAYER, GUILD],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read balances");
    assert_eq!(balances, (10, 90));
}

#[test]
fn concurrent_recalibrations_bump_the_counter_once() {
    let database = NamedTempFile::new().expect("create on-disk database");
    copy_migrated_database(database.path()).expect("copy migrated database");
    let connection = open_test_database(database.path());
    seed_player(&connection, GUILD, 1_500.0, 200.0, Some(4.0), 5);

    let repository = recalibrations(database.path());
    let barrier = Barrier::new(5);
    let results = thread::scope(|scope| {
        let threads = (0..5)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    repository
                        .recalibrate(PLAYER, GUILD, NOW)
                        .expect("recalibration transaction")
                })
            })
            .collect::<Vec<_>>();
        threads
            .into_iter()
            .map(|thread| thread.join().expect("recalibration thread"))
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(
        results
            .iter()
            .filter_map(|result| result.err())
            .all(|rejection| matches!(rejection, RecalibrationRejection::OnCooldown { .. }))
    );

    let (total, revision): (i64, i64) = connection
        .query_row(
            "SELECT (SELECT total_recalibrations FROM recalibration_state),
                    (SELECT revision FROM openskill_rating_revisions WHERE guild_id=?1)",
            [GUILD],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read counters");
    assert_eq!((total, revision), (1, 1));
    let events = connection
        .prepare("SELECT event_type,value,reason,actor_id FROM openskill_rating_events")
        .expect("prepare rating events")
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("query rating events")
        .collect::<Result<Vec<(String, f64, String, i64)>, _>>()
        .expect("collect rating events");
    assert_eq!(
        events,
        [(
            "set_sigma".to_owned(),
            25.0 / 3.0,
            "player_recalibration".to_owned(),
            PLAYER
        )]
    );
}
