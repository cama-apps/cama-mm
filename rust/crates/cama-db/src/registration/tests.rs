use rusqlite::{Connection, params};
use tempfile::NamedTempFile;

use super::*;

const GUILD: i64 = 42_424;

struct Fixture {
    database: NamedTempFile,
    repository: RegistrationRepository,
}

impl Fixture {
    fn new() -> Self {
        let database = NamedTempFile::new().expect("temporary registration database");
        Connection::open(database.path())
            .expect("open fixture")
            .execute_batch(FIXTURE_SCHEMA)
            .expect("create disposable schema");
        let repository = RegistrationRepository::new(database.path());
        Self {
            database,
            repository,
        }
    }

    fn connection(&self) -> Connection {
        Connection::open(self.database.path()).expect("open fixture")
    }

    fn roles(&self, discord_id: i64) -> Option<Vec<String>> {
        self.connection()
            .query_row(
                "SELECT preferred_roles FROM players WHERE discord_id = ?1 AND guild_id = ?2",
                params![discord_id, GUILD],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .expect("read roles")
            .map(|raw| raw.map_or_else(Vec::new, |raw| decode_roles(&raw)))
    }

    fn primary_steam_id(&self, discord_id: i64) -> Option<i64> {
        self.connection()
            .query_row(
                "SELECT steam_id FROM player_steam_ids WHERE discord_id = ?1 AND is_primary = 1",
                [discord_id],
                |row| row.get(0),
            )
            .optional()
            .expect("read primary Steam ID")
    }

    fn add_player(&self, discord_id: i64, roles: Option<&str>) {
        self.connection()
            .execute(
                "INSERT INTO players
                     (discord_id, guild_id, discord_username, preferred_roles)
                 VALUES (?1, ?2, ?3, ?4)",
                params![discord_id, GUILD, format!("P{discord_id}"), roles],
            )
            .expect("insert player");
    }
}

fn roles(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn request(discord_id: i64, steam_id: i64) -> RegisterPlayerRequest<'static> {
    RegisterPlayerRequest {
        discord_id,
        guild_id: Some(GUILD),
        discord_username: "Registrant",
        steam_id,
        dotabuff_url: "https://www.dotabuff.com/players/76561197960389184",
        initial_mmr: 3_000,
        glicko_rating: 1_500.0,
        glicko_rd: 350.0,
        glicko_volatility: 0.06,
        os_mu: 40.0,
        os_sigma: 8.333,
        os_rating_version: 5,
        os_algorithm_fingerprint: "1d0f22e19add165d",
        exclusion_count: 4,
        added_at: 1_700_000_000,
    }
}

#[test]
fn test_set_roles_persists_to_database() {
    let fixture = Fixture::new();
    fixture.add_player(12_346, None);
    let desired = roles(&["1", "2", "3"]);
    assert_eq!(
        fixture
            .repository
            .set_roles_atomic(12_346, Some(GUILD), &desired)
            .expect("set roles"),
        SetRolesOutcome::Updated(desired.clone())
    );
    assert_eq!(fixture.roles(12_346), Some(desired));
}

#[test]
fn test_set_roles_updates_existing_roles() {
    let fixture = Fixture::new();
    fixture.add_player(12_347, Some("[\"1\",\"2\"]"));
    let desired = roles(&["4", "5"]);
    fixture
        .repository
        .set_roles_atomic(12_347, Some(GUILD), &desired)
        .expect("update roles");
    assert_eq!(fixture.roles(12_347), Some(desired));
}

#[test]
fn test_set_roles_unregistered_player_raises() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture
            .repository
            .set_roles_atomic(99_999, Some(GUILD), &roles(&["1", "2"]))
            .expect("missing player is a typed outcome"),
        SetRolesOutcome::MissingPlayer
    );
}

#[test]
fn nonpositive_discord_ids_cannot_register_or_claim_a_steam_id() {
    let fixture = Fixture::new();
    for id in [-1, 0] {
        assert!(
            fixture
                .repository
                .register_player_atomic(&request(id, 123_456))
                .is_err()
        );
        assert!(!fixture.repository.player_exists(id, Some(GUILD)).unwrap());
        assert_eq!(fixture.primary_steam_id(id), None);
    }
}

#[test]
fn test_duplicate_steam_id_rejected_across_players() {
    let fixture = Fixture::new();
    fixture
        .repository
        .register_player_atomic(&request(1, 123_456))
        .expect("first registration");
    assert!(matches!(
        fixture
            .repository
            .register_player_atomic(&request(2, 123_456)),
        Err(RegistrationRepositoryError::SteamAlreadyOwned {
            steam_id: 123_456,
            owner_id: 1
        })
    ));
    assert_eq!(
        fixture.repository.steam_owner(123_456).expect("owner"),
        Some(1)
    );
    assert!(
        !fixture
            .repository
            .player_exists(2, Some(GUILD))
            .expect("loser absent")
    );
}

#[test]
fn test_register_rolls_back_player_on_steam_link_failure() {
    let fixture = Fixture::new();
    // Fixture-only fault injection at the canonical transaction seam.
    fixture
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_registration_link
             BEFORE INSERT ON player_steam_ids
             WHEN NEW.steam_id = 98765
             BEGIN
                 SELECT RAISE(ABORT, 'simulated concurrent Steam claim');
             END;",
        )
        .expect("install fixture trigger");
    assert!(matches!(
        fixture
            .repository
            .register_player_atomic(&request(42, 98_765)),
        Err(RegistrationRepositoryError::Sqlite(_))
    ));
    assert!(
        !fixture
            .repository
            .player_exists(42, Some(GUILD))
            .expect("rollback")
    );
}

#[test]
fn test_register_populates_junction_table() {
    let fixture = Fixture::new();
    fixture
        .repository
        .register_player_atomic(&request(7, 222_333))
        .expect("register");
    assert_eq!(fixture.primary_steam_id(7), Some(222_333));
    let legacy: i64 = fixture
        .connection()
        .query_row(
            "SELECT steam_id FROM players WHERE discord_id = 7 AND guild_id = ?1",
            [GUILD],
            |row| row.get(0),
        )
        .expect("legacy Steam column");
    assert_eq!(legacy, 222_333);
    let rd: f64 = fixture
        .connection()
        .query_row(
            "SELECT glicko_rd FROM players WHERE discord_id = 7 AND guild_id = ?1",
            [GUILD],
            |row| row.get(0),
        )
        .expect("registered RD");
    assert_eq!(rd, 250.0);
}

#[test]
fn test_same_player_can_register_same_steam_id_in_multiple_guilds() {
    const SECOND_GUILD: i64 = GUILD + 1;
    let fixture = Fixture::new();
    fixture
        .repository
        .register_player_atomic(&request(7, 222_333))
        .expect("register first guild");
    let mut second = request(7, 222_333);
    second.guild_id = Some(SECOND_GUILD);
    fixture
        .repository
        .register_player_atomic(&second)
        .expect("register same Steam identity in second guild");

    let connection = fixture.connection();
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM players WHERE discord_id=7",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("guild player rows"),
        2
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM player_steam_ids
                 WHERE discord_id=7 AND steam_id=222333 AND is_primary=1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("single primary membership"),
        1
    );
}

#[test]
fn test_second_guild_registration_replaces_global_primary_and_syncs_legacy_rows() {
    const SECOND_GUILD: i64 = GUILD + 1;
    let fixture = Fixture::new();
    fixture
        .repository
        .register_player_atomic(&request(8, 111_111))
        .expect("register first guild");
    let mut second = request(8, 222_222);
    second.guild_id = Some(SECOND_GUILD);
    fixture
        .repository
        .register_player_atomic(&second)
        .expect("register second guild with a new primary");

    let connection = fixture.connection();
    let memberships = connection
        .prepare(
            "SELECT steam_id,is_primary FROM player_steam_ids
             WHERE discord_id=8 ORDER BY steam_id",
        )
        .expect("prepare memberships")
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?))
        })
        .expect("query memberships")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect memberships");
    assert_eq!(memberships, [(111_111, false), (222_222, true)]);

    let legacy_ids = connection
        .prepare("SELECT steam_id FROM players WHERE discord_id=8 ORDER BY guild_id")
        .expect("prepare legacy IDs")
        .query_map([], |row| row.get::<_, i64>(0))
        .expect("query legacy IDs")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect legacy IDs");
    assert_eq!(legacy_ids, [222_222, 222_222]);
}

#[test]
fn test_register_persists_openskill_algorithm_identity() {
    let fixture = Fixture::new();
    fixture
        .repository
        .register_player_atomic(&request(10, 333_333))
        .expect("register player");

    let identity = fixture
        .connection()
        .query_row(
            "SELECT os_rating_version,os_algorithm_fingerprint
             FROM players WHERE discord_id=10 AND guild_id=?1",
            [GUILD],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .expect("OpenSkill algorithm identity");
    assert_eq!(identity, (5, "1d0f22e19add165d".to_owned()));
}

#[test]
fn test_high_uint32_account_id_accepted() {
    let fixture = Fixture::new();
    let registered = fixture
        .repository
        .register_player_atomic(&request(9, 3_000_000_000))
        .expect("valid high uint32 account ID");
    assert_eq!(registered.initial_mmr, 3_000);
    assert_eq!(fixture.primary_steam_id(9), Some(3_000_000_000));
}

#[test]
fn test_exclusion_preferences_are_guild_scoped() {
    const SECONDARY_GUILD: i64 = 43;

    let fixture = Fixture::new();
    fixture.add_player(3, None);
    fixture
        .connection()
        .execute(
            "UPDATE players SET exclusion_count=4.5 WHERE discord_id=3 AND guild_id=?1",
            params![GUILD],
        )
        .expect("set primary guild exclusion count");
    fixture
        .connection()
        .execute(
            "INSERT INTO players (discord_id,guild_id,discord_username,exclusion_count)
             VALUES (?1,?2,?3,?4)",
            params![3, SECONDARY_GUILD, "P3", 1],
        )
        .expect("insert second guild player");

    assert_eq!(
        fixture
            .repository
            .player_preferences(3, Some(GUILD))
            .expect("read primary guild")
            .expect("primary guild row")
            .exclusion_count,
        4.5
    );
    assert_eq!(
        fixture
            .repository
            .player_preferences(3, Some(SECONDARY_GUILD))
            .expect("read secondary guild")
            .expect("secondary guild row")
            .exclusion_count,
        1.0
    );
}

#[test]
fn test_default_timezone_is_none() {
    let fixture = Fixture::new();
    fixture.add_player(1, None);

    assert_eq!(
        fixture
            .repository
            .timezone_of(1, Some(GUILD))
            .expect("read timezone"),
        None
    );
}

#[test]
fn test_update_and_read_timezone() {
    let fixture = Fixture::new();
    fixture.add_player(2, None);

    assert_eq!(
        fixture
            .repository
            .set_timezone(2, Some(GUILD), "Asia/Tokyo", chrono::Utc::now())
            .expect("update timezone"),
        Some(Vec::new())
    );

    assert_eq!(
        fixture
            .repository
            .timezone_of(2, Some(GUILD))
            .expect("read timezone"),
        Some("Asia/Tokyo".to_owned())
    );
}

#[test]
fn test_timezone_is_guild_scoped() {
    const SECONDARY_GUILD: i64 = 43;

    let fixture = Fixture::new();
    fixture.add_player(3, None);
    fixture
        .connection()
        .execute(
            "INSERT INTO players (discord_id, guild_id, discord_username) VALUES (?1, ?2, ?3)",
            params![3, SECONDARY_GUILD, "P3"],
        )
        .expect("insert secondary-guild player");

    fixture
        .repository
        .set_timezone(3, Some(GUILD), "Asia/Tokyo", chrono::Utc::now())
        .expect("update timezone");

    assert_eq!(
        fixture
            .repository
            .timezone_of(3, Some(GUILD))
            .expect("read primary timezone"),
        Some("Asia/Tokyo".to_owned())
    );
    assert_eq!(
        fixture
            .repository
            .timezone_of(3, Some(SECONDARY_GUILD))
            .expect("read secondary timezone"),
        None
    );
}

#[test]
fn test_dota_play_hours_default_is_none() {
    let fixture = Fixture::new();
    fixture.add_player(1, None);

    assert_eq!(
        fixture
            .repository
            .dota_play_hours_of(1, Some(GUILD))
            .expect("read play hours"),
        None
    );
}

#[test]
fn test_dota_play_hours_update_and_read() {
    let fixture = Fixture::new();
    fixture.add_player(2, None);

    assert!(
        fixture
            .repository
            .set_dota_play_hours(2, Some(GUILD), Some(&[18, 19, 20]))
            .expect("update play hours")
    );

    assert_eq!(
        fixture
            .repository
            .dota_play_hours_of(2, Some(GUILD))
            .expect("read play hours"),
        Some(vec![18, 19, 20])
    );
}

#[test]
fn test_dota_play_hours_clearing_with_none() {
    let fixture = Fixture::new();
    fixture.add_player(3, None);
    fixture
        .repository
        .set_dota_play_hours(3, Some(GUILD), Some(&[18, 19]))
        .expect("set play hours");

    fixture
        .repository
        .set_dota_play_hours(3, Some(GUILD), None)
        .expect("clear play hours");

    assert_eq!(
        fixture
            .repository
            .dota_play_hours_of(3, Some(GUILD))
            .expect("read play hours"),
        None
    );
}

#[test]
fn test_dota_play_hours_guild_scoped() {
    const SECONDARY_GUILD: i64 = 44;

    let fixture = Fixture::new();
    fixture.add_player(4, None);
    fixture.add_player(-1, None);
    fixture
        .connection()
        .execute(
            "INSERT INTO players (discord_id, guild_id, discord_username) VALUES (?1, ?2, ?3)",
            params![4, SECONDARY_GUILD, "P4"],
        )
        .expect("insert secondary-guild player");

    fixture
        .repository
        .set_dota_play_hours(4, Some(GUILD), Some(&[18]))
        .expect("set play hours");

    assert_eq!(
        fixture
            .repository
            .dota_play_hours_of(4, Some(GUILD))
            .expect("read primary play hours"),
        Some(vec![18])
    );
    assert_eq!(
        fixture
            .repository
            .dota_play_hours_of(4, Some(SECONDARY_GUILD))
            .expect("read secondary play hours"),
        None
    );
    assert_eq!(
        fixture
            .repository
            .play_hours_for_guild(Some(GUILD))
            .unwrap(),
        vec![(None, Some(vec![18]))]
    );
}

const FIXTURE_SCHEMA: &str = "
CREATE TABLE players (
    discord_id INTEGER NOT NULL,
    guild_id INTEGER NOT NULL DEFAULT 0,
    discord_username TEXT NOT NULL,
    dotabuff_url TEXT,
    steam_id INTEGER,
    initial_mmr INTEGER,
    current_mmr REAL,
    preferred_roles TEXT,
    open_preferred_roles TEXT,
    lowskill_preferred_roles TEXT,
    glicko_rating REAL,
    glicko_rd REAL,
    glicko_volatility REAL,
    os_mu REAL,
    os_sigma REAL,
    os_rating_version INTEGER NOT NULL DEFAULT 3,
    os_algorithm_fingerprint TEXT,
    exclusion_count INTEGER DEFAULT 0,
    jopacoin_balance INTEGER DEFAULT 3,
    updated_at TEXT DEFAULT CURRENT_TIMESTAMP,
    preferred_region TEXT,
    inferred_region TEXT,
    timezone TEXT,
    dota_play_hours TEXT,
    PRIMARY KEY (discord_id, guild_id)
);
CREATE TABLE deadlock_players (guild_id INTEGER NOT NULL,discord_id INTEGER NOT NULL,steam_id INTEGER NOT NULL,PRIMARY KEY(guild_id,discord_id));
CREATE TABLE player_steam_ids (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    discord_id INTEGER NOT NULL,
    steam_id INTEGER NOT NULL,
    is_primary INTEGER DEFAULT 0,
    added_at INTEGER NOT NULL,
    UNIQUE (discord_id, steam_id),
    UNIQUE (steam_id)
);
CREATE TABLE player_curfew_windows (
    discord_id INTEGER NOT NULL,
    guild_id INTEGER NOT NULL DEFAULT 0,
    name TEXT NOT NULL,
    start_hour INTEGER NOT NULL,
    start_minute INTEGER NOT NULL DEFAULT 0,
    end_hour INTEGER NOT NULL,
    end_minute INTEGER NOT NULL DEFAULT 0,
    timezone TEXT,
    days INTEGER,
    mode TEXT NOT NULL DEFAULT 'default',
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (discord_id, guild_id, name)
);
CREATE TABLE player_curfew_pending_changes (
    discord_id INTEGER NOT NULL,
    guild_id INTEGER NOT NULL DEFAULT 0,
    name TEXT NOT NULL,
    action TEXT NOT NULL,
    start_hour INTEGER,
    start_minute INTEGER,
    end_hour INTEGER,
    end_minute INTEGER,
    timezone TEXT,
    days INTEGER,
    mode TEXT,
    effective_at TIMESTAMP NOT NULL,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (discord_id, guild_id, name)
);
";

#[test]
fn wallet_only_identity_can_register_for_dota_without_resetting_balance() {
    let fixture = Fixture::new();
    fixture.add_player(12_346, None);
    fixture
        .connection()
        .execute(
            "UPDATE players SET jopacoin_balance=127 WHERE discord_id=12346",
            [],
        )
        .unwrap();
    assert!(
        fixture
            .repository
            .player_exists(12_346, Some(GUILD))
            .unwrap()
    );
    assert!(
        !fixture
            .repository
            .dota_player_exists(12_346, Some(GUILD))
            .unwrap()
    );
    fixture
        .repository
        .register_player_atomic(&request(12_346, 12_346))
        .unwrap();
    assert!(
        fixture
            .repository
            .dota_player_exists(12_346, Some(GUILD))
            .unwrap()
    );
    assert_eq!(
        fixture
            .connection()
            .query_row(
                "SELECT jopacoin_balance FROM players WHERE discord_id=12346",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        127
    );
    assert!(matches!(
        fixture
            .repository
            .register_player_atomic(&request(12_346, 12_346)),
        Err(RegistrationRepositoryError::DuplicatePlayer { .. })
    ));
}

#[test]
fn dota_signup_respects_orphaned_deadlock_ownership_across_guilds() {
    let fixture = Fixture::new();
    fixture
        .connection()
        .execute(
            "INSERT INTO deadlock_players(guild_id,discord_id,steam_id) VALUES(999,100,12345)",
            [],
        )
        .unwrap();
    assert!(matches!(
        fixture
            .repository
            .register_player_atomic(&request(200, 12345)),
        Err(RegistrationRepositoryError::SteamAlreadyOwned { owner_id: 100, .. })
    ));
    fixture
        .repository
        .register_player_atomic(&request(100, 12345))
        .unwrap();
    assert_eq!(fixture.repository.steam_owner(12345).unwrap(), Some(100));
}

#[test]
fn corrupt_mmr_prompts_report_a_typed_decode_error() {
    let fixture = Fixture::new();
    fixture
        .connection()
        .execute_batch(
            "CREATE TABLE app_kv (
                guild_id INTEGER NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
                PRIMARY KEY (guild_id, key)
            );",
        )
        .unwrap();
    let state = MmrPromptState {
        nonce: 7,
        discord_id: 100,
        guild_id: GUILD,
        steam_id: 12_345,
        attempts: 1,
        expires_at: 1_700_000_000,
        completed: false,
    };
    fixture.repository.save_mmr_prompt(&state).unwrap();
    assert_eq!(
        fixture.repository.mmr_prompt(GUILD, 7).unwrap(),
        Some(state)
    );
    fixture
        .connection()
        .execute(
            "UPDATE app_kv SET value='100:not-a-steam-id:1:0:0' WHERE key='registration:mmr:7'",
            [],
        )
        .unwrap();
    assert!(matches!(
        fixture.repository.mmr_prompt(GUILD, 7),
        Err(RegistrationRepositoryError::InvalidMmrPrompt { nonce: 7, ref value })
            if value == "100:not-a-steam-id:1:0:0"
    ));
}
