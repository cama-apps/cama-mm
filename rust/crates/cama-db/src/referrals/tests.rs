use std::collections::BTreeSet;
use std::sync::Barrier;
use std::thread;

use cama_db_core::profit_deductions::OwnedProfitDeductionPolicy;
use cama_domain::bankruptcy::BankruptcyPenaltyPolicy;
use rusqlite::{Connection, params};
use tempfile::NamedTempFile;

use super::{ReferralRepository, ReferralRepositoryError};
use crate::core_repositories::{
    CoreMatchRecord, CoreRepositoryError, MatchRecord, MatchRepository,
};
use crate::test_support::{
    FastTestDatabase, copy_migrated_database, fast_migrated_database, open_test_database,
};

const GUILD: i64 = 7_001;
const OTHER_GUILD: i64 = 7_002;
const NOW: i64 = 1_786_051_200;

enum FixtureDatabase {
    Fast(FastTestDatabase),
    Durable(NamedTempFile),
}

impl FixtureDatabase {
    fn path(&self) -> &std::path::Path {
        match self {
            Self::Fast(database) => database.path(),
            Self::Durable(database) => database.path(),
        }
    }
}

struct Fixture {
    database: FixtureDatabase,
    repository: ReferralRepository,
    matches: MatchRepository,
}

impl Fixture {
    fn new() -> Self {
        let database = FixtureDatabase::Fast(fast_migrated_database());
        Self {
            repository: ReferralRepository::new(database.path()),
            matches: MatchRepository::new(database.path()),
            database,
        }
    }

    fn disk_new() -> Self {
        let database = NamedTempFile::new().expect("temporary referral database");
        copy_migrated_database(database.path()).expect("copy migrated database");
        let database = FixtureDatabase::Durable(database);
        Self {
            repository: ReferralRepository::new(database.path()),
            matches: MatchRepository::new(database.path()),
            database,
        }
    }

    fn connection(&self) -> Connection {
        open_test_database(self.database.path())
    }

    fn add_player(&self, discord_id: i64, guild_id: i64) {
        self.connection()
            .execute(
                "INSERT INTO players (discord_id, guild_id, discord_username, jopacoin_balance)
                 VALUES (?1, ?2, 'player', 3)",
                params![discord_id, guild_id],
            )
            .expect("seed player");
    }

    fn enroll(&self, referrer_id: i64, referred_id: i64, guild_id: i64) {
        self.repository
            .create_referral(referrer_id, referred_id, Some(guild_id))
            .expect("enroll referred player");
    }

    fn enroll_then_register(&self, referrer_id: i64, referred_id: i64) {
        self.add_player(referrer_id, GUILD);
        self.enroll(referrer_id, referred_id, GUILD);
        self.add_player(referred_id, GUILD);
    }

    /// Record a Radiant win. Repeating a pending match ID retries it.
    fn try_record(
        &self,
        radiant_ids: &[i64],
        dire_ids: &[i64],
        guild_id: i64,
        pending_match_id: i64,
        deductions: OwnedProfitDeductionPolicy,
    ) -> Result<i64, CoreRepositoryError> {
        self.connection()
            .execute(
                "INSERT OR IGNORE INTO pending_matches (pending_match_id, guild_id, payload)
                 VALUES (?1, ?2, '{}')",
                params![pending_match_id, guild_id],
            )
            .expect("seed pending match");
        let mut core = CoreMatchRecord::new(
            MatchRecord::new(radiant_ids.to_vec(), dire_ids.to_vec(), 1, Some(guild_id)),
            "2026-08-05T00:00:00+00:00",
        );
        core.pending_match_id = Some(pending_match_id);
        core.winning_ids = radiant_ids.to_vec();
        core.losing_ids = dire_ids.to_vec();
        core.settle_referrals_at = Some(NOW);
        core.referral_deductions = deductions;
        self.matches.record_match_core_atomic(&core)
    }

    fn record(&self, radiant_ids: &[i64], dire_ids: &[i64], pending_match_id: i64) -> i64 {
        self.try_record(
            radiant_ids,
            dire_ids,
            GUILD,
            pending_match_id,
            OwnedProfitDeductionPolicy::default(),
        )
        .expect("record match")
    }

    /// The net referral change stored per beneficiary on the match.
    fn referral_changes(&self, match_id: i64) -> Vec<(i64, i64)> {
        self.matches
            .get_match(match_id, Some(GUILD))
            .expect("load match")
            .expect("match exists")
            .jc_changes
            .into_iter()
            .map(|(discord_id, changes)| (discord_id, changes["referral"]))
            .collect()
    }

    fn balance(&self, discord_id: i64, guild_id: i64) -> i64 {
        self.connection()
            .query_row(
                "SELECT jopacoin_balance FROM players WHERE discord_id = ?1 AND guild_id = ?2",
                params![discord_id, guild_id],
                |row| row.get(0),
            )
            .expect("player balance")
    }

    /// The match, amount and time a referral was rewarded with.
    fn claim(&self, referred_id: i64) -> (Option<i64>, Option<i64>, Option<i64>) {
        self.connection()
            .query_row(
                "SELECT rewarded_match_id, reward_amount, rewarded_at FROM referrals
                 WHERE referred_id = ?1 AND guild_id = ?2",
                params![referred_id, GUILD],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("referral row")
    }

    fn ledger(&self) -> Vec<(i64, String, i64)> {
        self.connection()
            .prepare(
                "SELECT account_id, source, delta FROM economy_ledger_entries
                 WHERE related_type = 'referral' ORDER BY ledger_id",
            )
            .expect("prepare ledger")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query ledger")
            .collect::<Result<_, _>>()
            .expect("ledger rows")
    }

    fn count(&self, table: &str) -> i64 {
        self.connection()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count rows")
    }
}

fn deductions(vanity: &[i64], low_priority: &[i64]) -> OwnedProfitDeductionPolicy {
    OwnedProfitDeductionPolicy {
        bankruptcy: Some(BankruptcyPenaltyPolicy {
            rate_per_game: 0.05,
        }),
        vanity_tax_rate: 0.10,
        vanity_taxable_ids: BTreeSet::from_iter(vanity.iter().copied()),
        low_priority_tax_rate: 0.25,
        low_priority_taxable_ids: BTreeSet::from_iter(low_priority.iter().copied()),
    }
}

fn row(account_id: i64, source: &str, delta: i64) -> (i64, String, i64) {
    (account_id, source.to_owned(), delta)
}

#[test]
fn enrollment_needs_a_registered_referrer_and_a_target_without_games() {
    let fixture = Fixture::new();
    let enroll = |referrer_id, referred_id| {
        fixture
            .repository
            .create_referral(referrer_id, referred_id, Some(GUILD))
    };
    assert!(matches!(
        enroll(10, 20),
        Err(ReferralRepositoryError::ReferrerNotRegistered)
    ));
    fixture.add_player(10, GUILD);
    assert!(matches!(
        enroll(10, 10),
        Err(ReferralRepositoryError::SelfReferral)
    ));
    enroll(10, 20).expect("unregistered target");
    assert!(matches!(
        enroll(10, 20),
        Err(ReferralRepositoryError::AlreadyReferred)
    ));

    for discord_id in [21, 22, 23] {
        fixture.add_player(discord_id, GUILD);
    }
    enroll(10, 21).expect("registered target without games");
    fixture
        .connection()
        .execute_batch(
            "UPDATE players SET wins = 1 WHERE discord_id = 22;
             UPDATE players SET losses = 1 WHERE discord_id = 23;",
        )
        .expect("seed recorded games");
    for played in [22, 23] {
        assert!(matches!(
            enroll(10, played),
            Err(ReferralRepositoryError::ReferredAlreadyPlayed)
        ));
    }
}

#[test]
fn enrollment_is_isolated_by_guild() {
    let fixture = Fixture::new();
    for guild_id in [GUILD, OTHER_GUILD, 0] {
        fixture.add_player(10, guild_id);
        fixture.enroll(10, 20, guild_id);
    }
    assert_eq!(fixture.count("referrals"), 3);
    assert!(matches!(
        fixture.repository.create_referral(10, 20, None),
        Err(ReferralRepositoryError::AlreadyReferred)
    ));
}

#[test]
fn exactly_one_concurrent_enrollment_succeeds() {
    let fixture = Fixture::disk_new();
    fixture.add_player(10, GUILD);
    let barrier = Barrier::new(2);
    let outcomes = thread::scope(|scope| {
        let threads = [(); 2].map(|()| {
            scope.spawn(|| {
                barrier.wait();
                fixture.repository.create_referral(10, 20, Some(GUILD))
            })
        });
        threads.map(|thread| thread.join().expect("enrollment thread"))
    });
    assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(
        outcomes
            .iter()
            .any(|result| matches!(result, Err(ReferralRepositoryError::AlreadyReferred)))
    );
}

#[test]
fn the_first_recorded_match_rewards_both_accounts_once() {
    let fixture = Fixture::new();
    fixture.enroll_then_register(10, 20);
    fixture.add_player(30, GUILD);
    let first = fixture.record(&[20], &[30], 1_001);
    let paid = [
        row(20, "referral_reward", 100),
        row(10, "referral_reward", 100),
    ];
    let assert_paid_once = || {
        assert_eq!(fixture.ledger(), paid);
        assert_eq!(fixture.balance(10, GUILD), 103);
        assert_eq!(fixture.balance(20, GUILD), 103);
        assert_eq!(fixture.claim(20), (Some(first), Some(100), Some(NOW)));
    };
    assert_paid_once();
    assert_eq!(fixture.referral_changes(first), [(10, 100), (20, 100)]);
    assert_eq!(fixture.count("economy_ledger_context"), 0);
    let roles = fixture
        .connection()
        .prepare(
            "SELECT related_id || ':' || json_extract(metadata, '$.beneficiary_role')
             FROM economy_ledger_entries WHERE related_type = 'referral' ORDER BY ledger_id",
        )
        .expect("prepare ledger metadata")
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query ledger metadata")
        .collect::<Result<Vec<_>, _>>()
        .expect("ledger metadata");
    assert_eq!(roles, ["20:referred", "20:referrer"]);

    assert_eq!(fixture.record(&[20], &[30], 1_001), first, "retry");
    assert_paid_once();
    let later = fixture.record(&[20], &[30], 1_002);
    assert_ne!(later, first);
    assert_paid_once();
    assert!(fixture.referral_changes(later).is_empty());
}

#[test]
fn rewards_withhold_the_scaled_bankruptcy_penalty_and_taxes() {
    let fixture = Fixture::new();
    // Referrer 10 has one penalty game left, referrer 11 six, referrer 12 is in
    // low priority, and referred 21 is vanity taxable.
    for (referrer_id, referred_id) in [(10, 20), (11, 21), (12, 22)] {
        fixture.enroll_then_register(referrer_id, referred_id);
    }
    fixture.add_player(30, GUILD);
    for (discord_id, remaining) in [(10, 1), (11, 6)] {
        fixture
            .connection()
            .execute(
                "INSERT INTO bankruptcy_state (
                     discord_id, guild_id, penalty_games_remaining, bankruptcy_count
                 ) VALUES (?1, ?2, ?3, 1)",
                params![discord_id, GUILD, remaining],
            )
            .expect("seed bankruptcy state");
    }
    let match_id = fixture
        .try_record(&[20, 21, 22], &[30], GUILD, 1_101, deductions(&[21], &[12]))
        .expect("record taxed referral match");
    // 100 JC basis at 5% per outstanding game: one game withholds 5 and six
    // games 30. The vanity share is 10% and the low-priority share 25%.
    let kept = [(10, 95), (11, 70), (12, 75), (20, 100), (21, 90), (22, 100)];
    assert_eq!(fixture.referral_changes(match_id), kept);
    for (discord_id, net) in kept {
        assert_eq!(fixture.balance(discord_id, GUILD), 3 + net, "{discord_id}");
    }
    assert_eq!(
        fixture.ledger(),
        [
            row(20, "referral_reward", 100),
            row(10, "referral_reward", 100),
            row(10, "referral_reward", -5),
            row(GUILD, "referral_reward", 5),
            row(21, "referral_reward", 100),
            row(21, "vanity_tax", -10),
            row(GUILD, "vanity_tax", 10),
            row(11, "referral_reward", 100),
            row(11, "referral_reward", -30),
            row(GUILD, "referral_reward", 30),
            row(22, "referral_reward", 100),
            row(12, "referral_reward", 100),
            row(12, "low_priority_tax", -25),
            row(GUILD, "low_priority_tax", 25),
        ]
    );
    assert_eq!(fixture.count("economy_ledger_context"), 0);
}

#[test]
fn a_failed_claim_rolls_back_the_match_and_the_reward() {
    let fixture = Fixture::new();
    fixture.enroll_then_register(100, 101);
    fixture.add_player(102, GUILD);
    fixture
        .connection()
        .execute_batch(
            "CREATE TRIGGER abort_referral_claim
             BEFORE UPDATE OF rewarded_match_id ON referrals
             BEGIN SELECT RAISE(ABORT, 'fixture claim failure'); END;",
        )
        .expect("install failure trigger");
    let error = fixture
        .try_record(
            &[101],
            &[102],
            GUILD,
            1_006,
            OwnedProfitDeductionPolicy::default(),
        )
        .expect_err("claim failure");
    assert!(error.to_string().contains("fixture claim failure"));
    assert_eq!(fixture.count("matches"), 0);
    assert_eq!(fixture.balance(100, GUILD), 3);
    assert_eq!(fixture.balance(101, GUILD), 3);
    assert!(fixture.ledger().is_empty());
    assert_eq!(fixture.count("economy_ledger_context"), 0);
    assert_eq!(fixture.claim(101), (None, None, None));
}

#[test]
fn a_missing_account_skips_the_reward_but_records_the_match() {
    let fixture = Fixture::new();
    fixture.enroll_then_register(70, 71);
    fixture
        .connection()
        .execute("DELETE FROM players WHERE discord_id = 70", [])
        .expect("remove referrer");
    fixture.add_player(73, GUILD);
    fixture.enroll(73, 74, GUILD);
    fixture.add_player(75, GUILD);
    let match_id = fixture.record(&[71, 74], &[75], 1_007);
    assert!(fixture.referral_changes(match_id).is_empty());
    assert!(fixture.ledger().is_empty());
    assert_eq!(fixture.balance(71, GUILD), 3);
    assert_eq!(fixture.balance(73, GUILD), 3);
    assert_eq!(fixture.claim(71), (None, None, None));
    assert_eq!(fixture.claim(74), (None, None, None));
}

#[test]
fn settlement_ignores_referrals_of_other_guilds() {
    let fixture = Fixture::new();
    fixture.add_player(90, GUILD);
    fixture.enroll(90, 91, GUILD);
    for discord_id in [90, 91, 92] {
        fixture.add_player(discord_id, OTHER_GUILD);
    }
    fixture
        .try_record(
            &[91],
            &[92],
            OTHER_GUILD,
            1_010,
            OwnedProfitDeductionPolicy::default(),
        )
        .expect("other-guild match");
    assert!(fixture.ledger().is_empty());
    assert_eq!(fixture.balance(90, GUILD), 3);
    assert_eq!(fixture.balance(90, OTHER_GUILD), 3);
    assert_eq!(fixture.claim(91), (None, None, None));
}

#[test]
fn concurrent_recordings_credit_each_beneficiary_once() {
    let fixture = Fixture::disk_new();
    fixture.enroll_then_register(200, 201);
    fixture.add_player(202, GUILD);
    let barrier = Barrier::new(2);
    let recorded = thread::scope(|scope| {
        let threads = [(); 2].map(|()| {
            scope.spawn(|| {
                barrier.wait();
                fixture.record(&[201], &[202], 2_001)
            })
        });
        threads.map(|thread| thread.join().expect("record thread"))
    });
    assert_eq!(recorded[0], recorded[1]);
    assert_eq!(fixture.count("matches"), 1);
    assert_eq!(fixture.ledger().len(), 2);
    assert_eq!(fixture.balance(200, GUILD), 103);
    assert_eq!(fixture.balance(201, GUILD), 103);
}
