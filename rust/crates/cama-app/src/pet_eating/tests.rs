use std::collections::BTreeSet;

use cama_domain::pet::ADULT_AGE_SECONDS;
use rusqlite::{Connection, params};

use super::*;
use crate::test_support::{FastTestDatabase, fast_migrated_database, open_test_database};

const T0: i64 = 1_800_000_000;
const OWNER: i64 = 100;
const GUILD: i64 = 77;

struct Fixture {
    database: FastTestDatabase,
    repository: PetEatingRepository,
}

impl Fixture {
    fn new() -> Self {
        let database = fast_migrated_database();
        let repository = PetEatingRepository::new(database.path());
        let fixture = Self {
            database,
            repository,
        };
        fixture
            .connection()
            .execute(
                "INSERT INTO players (discord_id, guild_id, discord_username, jopacoin_balance)
                 VALUES (?1, ?2, 'Owner', 1000)",
                [OWNER, GUILD],
            )
            .unwrap();
        fixture
    }

    fn with_pet(age: i64) -> Self {
        let fixture = Self::new();
        let hatched_at = T0 - age;
        fixture
            .connection()
            .execute(
                "INSERT INTO pets (
                     discord_id, guild_id, name, species, adopted_at, hatched_at,
                     adopt_fee, last_fed_at, hunger_at_last_fed
                 ) VALUES (?1, ?2, 'Blep', 'common_cama', ?3, ?4, 20, ?5, 100)",
                params![OWNER, GUILD, hatched_at - 86_400, hatched_at, T0],
            )
            .unwrap();
        fixture
    }

    fn connection(&self) -> Connection {
        open_test_database(self.database.path())
    }

    fn feed(&self) {
        self.connection()
            .execute("UPDATE pets SET last_fed_at = last_fed_at + 1", [])
            .unwrap();
    }

    fn eat(&self, roll: impl FnMut(i64, i64) -> i64) -> Result<PetMeal, PetEatingError> {
        let nobody = BTreeSet::new();
        eat_pet(
            &self.repository,
            OWNER,
            GUILD,
            T0,
            &ProfitDeductionPolicy {
                bankruptcy: None,
                vanity_tax_rate: 0.0,
                vanity_taxable_ids: &nobody,
                low_priority_tax_rate: 0.0,
                low_priority_taxable_ids: &nobody,
            },
            roll,
        )
    }
}

fn no_roll(_: i64, _: i64) -> i64 {
    panic!("a refused meal must not roll")
}

#[test]
fn owner_without_a_pet_is_refused() {
    assert!(matches!(
        Fixture::new().eat(no_roll),
        Err(PetEatingError::NoPet)
    ));
}

#[test]
fn baby_is_refused() {
    assert!(matches!(
        Fixture::with_pet(ADULT_AGE_SECONDS - 1).eat(no_roll),
        Err(PetEatingError::NotAdult)
    ));
}

#[test]
fn open_brawl_is_refused() {
    let fixture = Fixture::with_pet(ADULT_AGE_SECONDS);
    fixture
        .connection()
        .execute(
            "INSERT INTO pet_brawls (
                 guild_id, channel_id, challenger_id, recipient_id, challenger_pet_id,
                 created_at, expires_at
             ) VALUES (?1, 1, ?2, 200, 1, ?3, ?3 + 60)",
            [GUILD, OWNER, T0],
        )
        .unwrap();
    assert!(matches!(fixture.eat(no_roll), Err(PetEatingError::InBrawl)));
}

#[test]
fn meal_rolls_the_inclusive_reward_and_penalty_ranges() {
    let fixture = Fixture::with_pet(ADULT_AGE_SECONDS);
    let mut ranges = Vec::new();
    let meal = fixture
        .eat(|minimum, maximum| {
            ranges.push((minimum, maximum));
            minimum
        })
        .unwrap();
    assert_eq!(
        ranges,
        [
            (PET_EAT_REWARD_MIN, PET_EAT_REWARD_MAX),
            (PET_EAT_PENALTY_GAMES_MIN, PET_EAT_PENALTY_GAMES_MAX),
        ]
    );
    assert_eq!(meal.reward, PET_EAT_REWARD_MIN);
    assert_eq!(meal.penalty_games_added, PET_EAT_PENALTY_GAMES_MIN);
    assert_eq!(
        meal.outcome.penalty_games_remaining,
        PET_EAT_PENALTY_GAMES_MIN
    );
    assert_eq!(meal.outcome.new_balance, 1_000 + PET_EAT_REWARD_MIN);
    assert_eq!(meal.outcome.pet.death_cause.as_deref(), Some("eaten"));
}

#[test]
fn pet_that_changes_mid_meal_is_read_once_more() {
    let fixture = Fixture::with_pet(ADULT_AGE_SECONDS);
    let mut rolls = 0;
    let meal = fixture
        .eat(|minimum, _| {
            rolls += 1;
            if rolls == 1 {
                fixture.feed();
            }
            minimum
        })
        .unwrap();
    assert_eq!(rolls, 4);
    assert_eq!(meal.outcome.pet.last_fed_at, T0 + 1);

    let fixture = Fixture::with_pet(ADULT_AGE_SECONDS);
    assert!(matches!(
        fixture.eat(|minimum, _| {
            fixture.feed();
            minimum
        }),
        Err(PetEatingError::PetChanged)
    ));
}
