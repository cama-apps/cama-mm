use std::collections::BTreeSet;

use rusqlite::Params;

use super::*;
use crate::dig_service::FREE_DIG_COOLDOWN_SECONDS;
use crate::test_support::{FastTestDatabase, fast_migrated_database, open_test_database};

const NOW: i64 = 1_800_000_000;
const TRIVIA_COOLDOWN: i64 = 21_600;
const PET_HUNGER_DECAY: i64 = 20;
const GUILD: GuildId = GuildId(700);
const OTHER_GUILD: GuildId = GuildId(701);
const PLAYER: UserId = UserId(1);
const OTHER_PLAYER: UserId = UserId(2);
const COOLDOWN_KINDS: [ReminderKind; 4] = [
    ReminderKind::Wheel,
    ReminderKind::Trivia,
    ReminderKind::Dig,
    ReminderKind::Pet,
];

struct Fixture {
    database: FastTestDatabase,
    service: ReminderService,
}

impl Fixture {
    fn new() -> Self {
        let database = fast_migrated_database();
        let store = SqliteReminderStore::new(database.path(), PET_HUNGER_DECAY);
        Self {
            database,
            service: ReminderService::new(store, TRIVIA_COOLDOWN),
        }
    }

    fn execute(&self, sql: &str, params: impl Params) {
        open_test_database(self.database.path())
            .execute(sql, params)
            .expect("seed reminder database");
    }

    fn set(&self, key: ReminderTaskKey, enabled: bool) {
        self.service
            .store
            .set_preference(key, enabled)
            .expect("store preference");
    }

    fn enable(&self, key: ReminderTaskKey) {
        self.set(key, true);
    }

    /// Start every cooldown a reminder can wait on at `at`.
    fn start_cooldowns(&self, user_id: UserId, guild_id: GuildId, at: i64) {
        let ids = (user_id.0, guild_id.0, at);
        self.execute(
            "INSERT INTO players
                (discord_id,guild_id,discord_username,last_wheel_spin,last_trivia_session)
             VALUES (?1,?2,'player',?3,?3)
             ON CONFLICT(discord_id,guild_id) DO UPDATE SET
                last_wheel_spin=?3,last_trivia_session=?3",
            ids,
        );
        self.execute(
            "INSERT INTO tunnels (discord_id,guild_id,last_dig_at) VALUES (?1,?2,?3)
             ON CONFLICT(discord_id,guild_id) DO UPDATE SET last_dig_at=?3",
            ids,
        );
        self.execute(
            "DELETE FROM pets WHERE discord_id=?1 AND guild_id=?2",
            (user_id.0, guild_id.0),
        );
        self.execute(
            "INSERT INTO pets
                (discord_id,guild_id,name,species,adopted_at,hatched_at,adopt_fee,
                 last_fed_at,hunger_at_last_fed,dig_work_at)
             VALUES (?1,?2,'Alpaca','common_cama',?3,?3,0,?3,100,?3)",
            ids,
        );
    }

    fn rearm(&mut self, key: ReminderTaskKey, now: i64) {
        self.service.rearm(key, now).expect("rearm reminder");
    }

    fn due_at(&self, key: ReminderTaskKey) -> Option<i64> {
        self.service.task(key).map(|task| task.due_at)
    }
}

fn key(user_id: UserId, guild_id: GuildId, kind: ReminderKind) -> ReminderTaskKey {
    ReminderTaskKey::new(user_id, guild_id, kind)
}

#[test]
fn each_reminder_is_due_when_its_stored_cooldown_ends() {
    let mut fixture = Fixture::new();
    fixture.start_cooldowns(PLAYER, GUILD, NOW);
    let warning_at = fixture
        .service
        .store
        .pet_warning(PLAYER, GUILD, NOW)
        .expect("read pet")
        .expect("living pet")
        .warning_at;
    for (kind, due_at, message) in [
        (
            ReminderKind::Wheel,
            next_wheel_reset_at(NOW),
            "Your wheel cooldown has expired! You can `/gamba` again now.",
        ),
        (
            ReminderKind::Trivia,
            NOW + TRIVIA_COOLDOWN,
            "Your trivia cooldown has expired! You can `/trivia` again now.",
        ),
        (
            ReminderKind::Dig,
            NOW + FREE_DIG_COOLDOWN_SECONDS,
            "Your free dig cooldown has expired! You can `/dig go` again now.",
        ),
        (
            ReminderKind::Pet,
            warning_at,
            "🦙 **Alpaca** is getting hungry! Check `/pet status` and feed it before it starves.",
        ),
    ] {
        let key = key(PLAYER, GUILD, kind);
        fixture.enable(key);
        fixture.rearm(key, NOW);
        let task = fixture.service.task(key).expect("armed reminder");
        assert_eq!(task.due_at, due_at, "{kind}");
        assert_eq!(task.message, message);
    }
}

#[test]
fn nothing_is_armed_while_a_reminder_is_off_or_nothing_is_cooling_down() {
    let mut fixture = Fixture::new();
    fixture.start_cooldowns(PLAYER, GUILD, NOW);
    for kind in COOLDOWN_KINDS {
        fixture.rearm(key(PLAYER, GUILD, kind), NOW);
        let idle = key(OTHER_PLAYER, GUILD, kind);
        fixture.enable(idle);
        fixture.rearm(idle, NOW);
        assert!(fixture.service.tasks().is_empty(), "{kind}");
    }
}

#[test]
fn match_and_lobby_reminders_are_never_scheduled() {
    let mut fixture = Fixture::new();
    fixture.start_cooldowns(PLAYER, GUILD, NOW);
    for kind in [ReminderKind::Betting, ReminderKind::Lobby] {
        let key = key(PLAYER, GUILD, kind);
        fixture.enable(key);
        fixture.rearm(key, NOW);
    }
    assert!(fixture.service.tasks().is_empty());
}

#[test]
fn toggling_flips_the_stored_preference_and_drops_the_pending_reminder() {
    let mut fixture = Fixture::new();
    fixture.start_cooldowns(PLAYER, GUILD, NOW);
    let dig = key(PLAYER, GUILD, ReminderKind::Dig);
    let enabled = |fixture: &Fixture| {
        fixture
            .service
            .preferences(PLAYER, GUILD)
            .expect("read preferences")
            .enabled(ReminderKind::Dig)
    };

    assert!(fixture.service.toggle_preference(dig).expect("switch on"));
    assert!(enabled(&fixture));
    fixture.rearm(dig, NOW);
    assert!(fixture.service.task(dig).is_some());

    assert!(!fixture.service.toggle_preference(dig).expect("switch off"));
    assert!(!enabled(&fixture));
    assert!(fixture.service.tasks().is_empty());
}

#[test]
fn rearming_replaces_the_pending_reminder_and_leaves_other_guilds_alone() {
    let mut fixture = Fixture::new();
    let dig = key(PLAYER, GUILD, ReminderKind::Dig);
    let elsewhere = key(PLAYER, OTHER_GUILD, ReminderKind::Dig);
    for key in [dig, elsewhere] {
        fixture.start_cooldowns(PLAYER, key.guild_id, NOW);
        fixture.enable(key);
        fixture.rearm(key, NOW);
    }
    let first = fixture.service.task(dig).expect("first reminder").id;
    let untouched = fixture.service.task(elsewhere).cloned();

    fixture.start_cooldowns(PLAYER, GUILD, NOW + 100);
    fixture.rearm(dig, NOW + 100);

    let second = fixture.service.task(dig).cloned().expect("second reminder");
    assert_ne!(second.id, first);
    assert_eq!(second.due_at, NOW + 100 + FREE_DIG_COOLDOWN_SECONDS);
    assert_eq!(fixture.service.task(elsewhere).cloned(), untouched);
    assert_eq!(fixture.service.claim_task(dig, first), None);
    assert_eq!(
        fixture.service.claim_task(dig, second.id),
        Some(second.clone())
    );
    assert_eq!(fixture.service.claim_task(dig, second.id), None);
}

#[test]
fn an_ended_cooldown_drops_a_stale_reminder_but_not_one_that_just_came_due() {
    let mut fixture = Fixture::new();
    fixture.start_cooldowns(PLAYER, GUILD, NOW);
    let dig = key(PLAYER, GUILD, ReminderKind::Dig);
    fixture.enable(dig);
    fixture.rearm(dig, NOW);
    let due_at = fixture.due_at(dig).expect("armed reminder");

    fixture.rearm(dig, due_at);
    assert_eq!(fixture.due_at(dig), Some(due_at));

    // An abandoned tunnel has no cooldown left to wait for.
    fixture.execute("DELETE FROM tunnels", ());
    fixture.rearm(dig, NOW);
    assert_eq!(fixture.due_at(dig), None);
}

#[test]
fn recovery_arms_subscribers_and_drops_everyone_else() {
    let mut fixture = Fixture::new();
    for user_id in [PLAYER, OTHER_PLAYER] {
        fixture.start_cooldowns(user_id, GUILD, NOW);
        for kind in COOLDOWN_KINDS {
            fixture.enable(key(user_id, GUILD, kind));
        }
    }
    assert!(fixture.service.reschedule_all(&[GUILD], NOW).is_empty());
    assert_eq!(fixture.service.tasks().len(), 8);

    for kind in COOLDOWN_KINDS {
        fixture.set(key(OTHER_PLAYER, GUILD, kind), false);
    }
    assert!(fixture.service.reschedule_all(&[GUILD], NOW).is_empty());
    assert_eq!(
        fixture
            .service
            .tasks()
            .keys()
            .copied()
            .collect::<BTreeSet<_>>(),
        COOLDOWN_KINDS.map(|kind| key(PLAYER, GUILD, kind)).into()
    );
}

#[test]
fn recovery_continues_past_a_broken_guild_and_can_be_retried() {
    let mut fixture = Fixture::new();
    let broken = key(PLAYER, GUILD, ReminderKind::Trivia);
    let healthy = key(PLAYER, OTHER_GUILD, ReminderKind::Trivia);
    for key in [broken, healthy] {
        fixture.start_cooldowns(PLAYER, key.guild_id, NOW);
        fixture.enable(key);
    }
    let set_last_dig = |fixture: &Fixture, value: rusqlite::types::Value| {
        fixture.execute(
            "UPDATE tunnels SET last_dig_at=?1 WHERE guild_id=?2",
            (value, GUILD.0),
        );
    };
    fixture.enable(key(PLAYER, GUILD, ReminderKind::Dig));
    set_last_dig(&fixture, "not a timestamp".to_owned().into());

    let failures = fixture.service.reschedule_all(&[GUILD, OTHER_GUILD], NOW);
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0, GUILD);
    assert!(matches!(failures[0].1, ReminderStoreError::Tunnels(_)));
    assert!(fixture.due_at(broken).is_some());
    assert!(fixture.due_at(healthy).is_some());

    set_last_dig(&fixture, NOW.into());
    assert!(fixture.service.reschedule_all(&[GUILD], NOW).is_empty());
    assert!(
        fixture
            .due_at(key(PLAYER, GUILD, ReminderKind::Dig))
            .is_some()
    );
}

#[test]
fn an_unreadable_pet_only_costs_its_owner_a_reminder() {
    let mut fixture = Fixture::new();
    for user_id in [PLAYER, OTHER_PLAYER] {
        fixture.start_cooldowns(user_id, GUILD, NOW);
        fixture.enable(key(user_id, GUILD, ReminderKind::Pet));
    }
    fixture.execute(
        "UPDATE pets SET last_fed_at='not a timestamp' WHERE discord_id=?1",
        [PLAYER.0],
    );
    let failures = fixture.service.reschedule_all(&[GUILD], NOW);
    assert_eq!(failures.len(), 1);
    assert_eq!(fixture.due_at(key(PLAYER, GUILD, ReminderKind::Pet)), None);
    assert!(
        fixture
            .due_at(key(OTHER_PLAYER, GUILD, ReminderKind::Pet))
            .is_some()
    );
}

#[test]
fn a_transfer_keeps_deadlines_and_prefers_reminders_already_armed() {
    let mut fixture = Fixture::new();
    let new_account = UserId(3);
    let wheel = key(PLAYER, GUILD, ReminderKind::Wheel);
    let trivia = key(PLAYER, GUILD, ReminderKind::Trivia);
    let bystander = key(OTHER_PLAYER, GUILD, ReminderKind::Trivia);
    for key in [wheel, trivia, bystander] {
        fixture.start_cooldowns(key.user_id, GUILD, NOW);
        fixture.enable(key);
        fixture.rearm(key, NOW);
    }
    let wheel_due = fixture.due_at(wheel);
    let new_wheel = ReminderTaskKey {
        user_id: new_account,
        ..wheel
    };
    let new_trivia = ReminderTaskKey {
        user_id: new_account,
        ..trivia
    };
    fixture.start_cooldowns(new_account, GUILD, NOW + 60);
    fixture.enable(new_trivia);
    fixture.rearm(new_trivia, NOW + 60);

    let changed = fixture.service.transfer_pending_tasks(PLAYER, new_account);

    assert_eq!(
        changed.into_iter().collect::<BTreeSet<_>>(),
        [wheel, new_wheel, trivia, new_trivia].into()
    );
    assert_eq!(fixture.due_at(new_wheel), wheel_due);
    assert_eq!(fixture.due_at(new_trivia), Some(NOW + 60 + TRIVIA_COOLDOWN));
    assert_eq!(
        fixture
            .service
            .tasks()
            .keys()
            .copied()
            .collect::<BTreeSet<_>>(),
        [new_wheel, new_trivia, bystander].into()
    );
}

#[test]
fn a_betting_delivery_names_the_match_and_reaches_the_guilds_subscribers() {
    let fixture = Fixture::new();
    for (user_id, guild_id) in [
        (OTHER_PLAYER, GUILD),
        (PLAYER, GUILD),
        (PLAYER, OTHER_GUILD),
    ] {
        fixture.enable(key(user_id, guild_id, ReminderKind::Betting));
    }
    let delivery = |guild_id, bet_lock_until| {
        fixture
            .service
            .betting_delivery(guild_id, LobbyKind::LowSkill, 55, bet_lock_until, NOW)
            .expect("betting delivery")
    };
    assert_eq!(
        delivery(GUILD, NOW + 659),
        ReminderDelivery {
            recipients: vec![PLAYER, OTHER_PLAYER],
            message: "A new 🧀 Whine & Cheese match (Match #55) has been shuffled! Betting is open for ~10 more minutes. Use `/bet` now!".to_owned(),
        }
    );
    assert!(delivery(GUILD, NOW - 1).message.contains("~0 more minutes"));
    assert!(delivery(GuildId(702), NOW).recipients.is_empty());
}
