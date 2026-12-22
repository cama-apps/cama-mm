use crate::test_support::copy_migrated_database as initialize_or_migrate;
use cama_domain::mana::{Land, ManaEffects};
use rusqlite::Connection;
use tempfile::NamedTempFile;

use super::*;

const GUILD: i64 = 700;
const USER: i64 = 701;
const NOW: i64 = 1_800_000_000;

fn migrated_database() -> NamedTempFile {
    let file = NamedTempFile::new().expect("temporary database");
    initialize_or_migrate(file.path()).expect("migrate database");
    file
}

#[test]
fn dig_reminder_reads_mana_on_the_day_the_mana_service_assigned_it() {
    const WITH_MANA: i64 = 711;
    const WITHOUT_MANA: i64 = 712;
    let file = migrated_database();
    let store = SqliteReminderStore::new(file.path(), 20);
    let reduction = ManaEffects::for_land(Land::Forest).dig_cooldown_reduction_seconds;
    assert!(reduction > 0);
    // 04:30 PDT (summer) and 04:30 PST (winter).
    for instant in ["2026-07-18T11:30:00Z", "2026-01-15T12:30:00Z"] {
        let now = chrono::DateTime::parse_from_rfc3339(instant)
            .expect("valid instant")
            .timestamp();
        let connection = Connection::open(file.path()).expect("open migrated database");
        connection
            .pragma_update(None, "foreign_keys", false)
            .expect("match runtime SQLite compatibility mode");
        for user in [WITH_MANA, WITHOUT_MANA] {
            connection
                .execute(
                    "INSERT INTO tunnels (discord_id,guild_id,last_dig_at) VALUES (?1,?2,?3)
                     ON CONFLICT(discord_id,guild_id) DO UPDATE SET last_dig_at=excluded.last_dig_at",
                    (user, GUILD, now),
                )
                .expect("seed dig anchor");
        }
        connection
            .execute(
                "INSERT INTO player_mana
                    (discord_id,guild_id,current_land,assigned_date,consumed_today)
                 VALUES (?1,?2,'Forest',?3,0)
                 ON CONFLICT(discord_id,guild_id) DO UPDATE SET
                    assigned_date=excluded.assigned_date",
                (WITH_MANA, GUILD, mana_day_label_at(now)),
            )
            .expect("seed mana");
        drop(connection);
        let ready = |user: i64| {
            store
                .dig_ready_times(&[UserId(user)], GuildId(GUILD), now)
                .expect("dig ready times")[&UserId(user)]
        };
        assert_eq!(
            ready(WITHOUT_MANA) - ready(WITH_MANA),
            reduction,
            "{instant}"
        );
    }
}

#[test]
fn pet_warning_waits_for_a_hatched_species() {
    let file = migrated_database();
    let connection = Connection::open(file.path()).expect("open migrated database");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match runtime SQLite compatibility mode");
    connection
        .execute(
            "INSERT INTO pets
                (discord_id,guild_id,name,species,adopted_at,hatched_at,adopt_fee,
                 last_fed_at,hunger_at_last_fed,dig_work_at)
             VALUES (?1,?2,'Later',?3,?4,?4,0,?4,100,?4)",
            (USER, GUILD, cama_domain::pet::UNHATCHED_SPECIES, NOW - 60),
        )
        .expect("seed egg");
    let store = SqliteReminderStore::new(file.path(), 20);
    let warning = |store: &SqliteReminderStore| {
        store
            .pet_warning(UserId(USER), GuildId(GUILD), NOW)
            .expect("pet warning")
    };
    assert!(warning(&store).is_none(), "an unhatched egg has no warning");

    connection
        .execute(
            "UPDATE pets SET species='common_cama' WHERE discord_id=?1 AND guild_id=?2",
            (USER, GUILD),
        )
        .expect("resolve species");
    let resolved = warning(&store).expect("hatched pet warning");
    assert_eq!(resolved.pet_name, "Later");
}

#[test]
fn every_stored_cooldown_input_reaches_its_reminder() {
    let file = migrated_database();
    let connection = Connection::open(file.path()).expect("open migrated database");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match runtime SQLite compatibility mode");
    connection
        .execute(
            "INSERT INTO players
                (discord_id,guild_id,discord_username,last_wheel_spin,last_trivia_session)
             VALUES (?1,?2,'reminder-user',?3,?4)",
            (USER, GUILD, NOW - 30, NOW - 60),
        )
        .expect("seed player anchors");
    connection
        .execute(
            "INSERT INTO tunnels
                (discord_id,guild_id,last_dig_at,mutations,injury_state,
                 stat_stamina,temp_curses)
             VALUES (?1,?2,?3,?4,?5,10,?6)",
            (
                USER,
                GUILD,
                NOW,
                r#"[{"id":"restless"}]"#,
                r#"{"type":"slower_cooldown","digs_remaining":2}"#,
                r#"{"id":"hex","name":"Hex","digs_remaining":2,"effect":{"cooldown_penalty":0.25}}"#,
            ),
        )
        .expect("seed dig anchor");
    connection
        .execute(
            "INSERT INTO player_mana
                (discord_id,guild_id,current_land,assigned_date,consumed_today)
             VALUES (?1,?2,'Forest',?3,0)",
            (USER, GUILD, mana_day_label_at(NOW)),
        )
        .expect("seed mana");
    connection
        .execute(
            "INSERT INTO pets
                (discord_id,guild_id,name,species,adopted_at,hatched_at,adopt_fee,
                 last_fed_at,hunger_at_last_fed,dig_work_at)
             VALUES (?1,?2,'Alpaca','common_cama',?3,?3,0,?3,100,?3)",
            (USER, GUILD, NOW),
        )
        .expect("seed pet");
    drop(connection);

    let store = SqliteReminderStore::new(file.path(), 20);
    let user = UserId(USER);
    let guild = GuildId(GUILD);
    assert_eq!(
        store
            .cooldown_anchors(&[user], guild)
            .expect("wheel and trivia anchors"),
        [(
            user,
            ReminderTimestamps {
                last_wheel_spin: Some(NOW - 30),
                last_trivia_session: Some(NOW - 60),
            }
        )]
    );

    // Injury override (6h), then 40% stamina reduction, 25% curse, and the
    // active Forest-mana 30-second reduction: 21600*0.6*1.25-30 = 16170.
    assert_eq!(
        store
            .dig_ready_times(&[user], guild, NOW)
            .expect("dig ready times"),
        [(user, NOW + 16_170)].into()
    );

    let warning = store
        .pet_warning(user, guild, NOW)
        .expect("pet warning")
        .expect("living pet warning");
    let pet = store
        .pets
        .get_active_pet(USER, Some(GUILD))
        .expect("read pet")
        .expect("seeded pet");
    assert_eq!(warning.pet_name, "Alpaca");
    assert_eq!(
        warning.warning_at,
        pet.hunger_crossing_time(WARNING_HUNGER, 20)
            .expect("warning crossing")
    );
}
