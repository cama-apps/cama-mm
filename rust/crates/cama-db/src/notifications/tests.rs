use std::sync::Barrier;
use std::thread;

use tempfile::NamedTempFile;

use super::*;
use crate::test_support::{FastTestDatabase, copy_migrated_database, fast_migrated_database};

const GUILD: i64 = 9_000;
const OTHER_GUILD: i64 = 9_001;
const TARGET: i64 = 10;

#[allow(dead_code)]
enum FixtureDatabase {
    Fast(FastTestDatabase),
    Disk(NamedTempFile),
}

struct Fixture {
    _database: FixtureDatabase,
    repository: NotificationRepository,
}

impl Fixture {
    fn new() -> Self {
        let database = fast_migrated_database();
        let repository = NotificationRepository::new(database.path());
        Self {
            _database: FixtureDatabase::Fast(database),
            repository,
        }
    }

    fn disk() -> Self {
        let database = NamedTempFile::new().expect("temporary notification database");
        copy_migrated_database(database.path()).expect("migrated notification database");
        let repository = NotificationRepository::new(database.path());
        Self {
            _database: FixtureDatabase::Disk(database),
            repository,
        }
    }

    fn watch(&self, subscriber: i64, target: i64, guild: i64, created_at_ns: i64) -> bool {
        self.repository
            .add_lobby_target_subscription(subscriber, target, Some(guild), created_at_ns)
            .expect("add watch")
    }

    fn watches(&self, subscriber: i64, target: i64, guild: i64) -> bool {
        self.repository
            .has_lobby_target_subscription(subscriber, target, Some(guild))
            .expect("read watch")
    }

    fn claim(&self, target: i64, guild: i64, cutoff_ns: i64) -> Vec<i64> {
        self.repository
            .claim_lobby_target_subscribers(target, Some(guild), cutoff_ns)
            .expect("claim watches")
    }
}

#[test]
fn reminder_preferences_are_stored_per_kind_player_and_guild() {
    let fixture = Fixture::new();
    let set = |player, guild, kind, enabled| {
        fixture
            .repository
            .set_preference(player, Some(guild), kind, enabled, 1)
            .expect("set preference");
    };
    let subscribers = |guild, kind| {
        fixture
            .repository
            .enabled_users(Some(guild), kind)
            .expect("subscribers")
    };
    set(3, GUILD, ReminderKind::Lobby, true);
    set(1, GUILD, ReminderKind::Lobby, true);
    set(1, GUILD, ReminderKind::Wheel, true);
    set(1, GUILD, ReminderKind::Wheel, false);
    set(2, OTHER_GUILD, ReminderKind::Lobby, true);

    let stored = fixture
        .repository
        .get_preferences(1, Some(GUILD))
        .expect("stored preferences");
    assert_eq!(
        stored,
        ReminderPreferences {
            lobby_enabled: true,
            ..ReminderPreferences::default()
        }
    );
    assert!(stored.enabled(ReminderKind::Lobby));
    assert_eq!(subscribers(GUILD, ReminderKind::Lobby), [1, 3]);
    assert_eq!(subscribers(OTHER_GUILD, ReminderKind::Lobby), [2]);
    assert!(subscribers(GUILD, ReminderKind::Wheel).is_empty());
}

#[test]
fn a_repeated_watch_is_stored_and_claimed_once() {
    let fixture = Fixture::new();
    assert!(fixture.watch(1, TARGET, GUILD, 100));
    assert!(!fixture.watch(1, TARGET, GUILD, 200));
    assert!(fixture.watches(1, TARGET, GUILD));

    assert_eq!(fixture.claim(TARGET, GUILD, i64::MAX), [1]);
    assert!(!fixture.watches(1, TARGET, GUILD));
    assert!(fixture.claim(TARGET, GUILD, i64::MAX).is_empty());
    assert_eq!(
        fixture
            .repository
            .get_preferences(1, Some(GUILD))
            .expect("standing reminders"),
        ReminderPreferences::default(),
        "a one-shot watch never turns on the standing lobby reminder"
    );
}

#[test]
fn watches_are_claimed_per_target_and_guild_in_creation_order() {
    let fixture = Fixture::new();
    fixture.watch(2, TARGET, GUILD, 120);
    fixture.watch(1, TARGET, GUILD, 150);
    fixture.watch(1, 11, GUILD, 110);
    fixture.watch(1, TARGET, OTHER_GUILD, 100);

    assert_eq!(fixture.claim(TARGET, GUILD, i64::MAX), [2, 1]);
    assert!(fixture.watches(1, 11, GUILD));
    assert!(fixture.watches(1, TARGET, OTHER_GUILD));
    assert_eq!(fixture.claim(11, GUILD, i64::MAX), [1]);
    assert_eq!(fixture.claim(TARGET, OTHER_GUILD, i64::MAX), [1]);
}

#[test]
fn watches_created_after_the_join_wait_for_the_next_one() {
    let fixture = Fixture::new();
    fixture.watch(1, TARGET, GUILD, 100);
    fixture.watch(2, TARGET, GUILD, 200);
    assert_eq!(fixture.claim(TARGET, GUILD, 150), [1]);
    assert_eq!(fixture.claim(TARGET, GUILD, 300), [2]);
}

#[test]
fn concurrent_claims_have_one_winner() {
    let fixture = Fixture::disk();
    fixture.watch(1, TARGET, GUILD, 100);
    let start = Barrier::new(2);
    let mut claims = thread::scope(|scope| {
        let claims = [(); 2].map(|()| {
            scope.spawn(|| {
                start.wait();
                fixture.claim(TARGET, GUILD, i64::MAX)
            })
        });
        claims.map(|claim| claim.join().expect("claim thread"))
    });
    claims.sort_by_key(Vec::len);
    assert_eq!(claims, [vec![], vec![1]]);
}
