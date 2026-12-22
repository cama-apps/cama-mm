use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use cama_db::core_repositories::NewPlayer;
use cama_db::pet_eating_repository::EatAdultPetRequest;
use cama_domain::pet::ADULT_AGE_SECONDS;
use cama_domain::pet_evolution::PetActivity;
use rusqlite::params;

use super::*;
use crate::test_support::{FastTestDatabase, fast_migrated_database, open_test_database};

const T0: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const GUILD: i64 = 12_345;
const OWNER: i64 = 100;

#[derive(Clone)]
struct FakeClock(Rc<Cell<i64>>);

impl FakeClock {
    fn new(now: i64) -> Self {
        Self(Rc::new(Cell::new(now)))
    }

    fn set(&self, now: i64) {
        self.0.set(now);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> i64 {
        self.0.get()
    }
}

#[derive(Default)]
struct ScriptedRandom {
    weighted: VecDeque<String>,
    tiered: VecDeque<String>,
    integers: VecDeque<i64>,
    last_weighted: Vec<(String, i64)>,
    tier_weights: Vec<TierWeights>,
}

impl ScriptedRandom {
    fn push_weighted(&mut self, value: &str) {
        self.weighted.push_back(value.to_owned());
    }

    fn push_tiered(&mut self, value: &str) {
        self.tiered.push_back(value.to_owned());
    }

    fn push_integer(&mut self, value: i64) {
        self.integers.push_back(value);
    }
}

impl PetRandom for ScriptedRandom {
    fn weighted_id(&mut self, candidates: &[(&str, i64)]) -> String {
        self.last_weighted = candidates
            .iter()
            .map(|(id, weight)| ((*id).to_owned(), *weight))
            .collect();
        self.weighted.pop_front().unwrap_or_else(|| {
            candidates
                .iter()
                .find(|(_, weight)| *weight > 0)
                .map_or_else(String::new, |(id, _)| (*id).to_owned())
        })
    }

    fn tiered_species(&mut self, weights: TierWeights) -> String {
        self.tier_weights.push(weights);
        self.tiered.pop_front().unwrap_or_else(|| {
            let tier = if weights.uncommon > 0 {
                SpeciesTier::Uncommon
            } else if weights.rare > 0 {
                SpeciesTier::Rare
            } else if weights.legendary > 0 {
                SpeciesTier::Legendary
            } else {
                SpeciesTier::Common
            };
            species_ids_by_tier(tier)
                .first()
                .copied()
                .unwrap_or(UNHATCHED_SPECIES)
                .to_owned()
        })
    }

    fn integer(&mut self, minimum: i64, maximum: i64) -> i64 {
        self.integers
            .pop_front()
            .unwrap_or(minimum)
            .clamp(minimum, maximum)
    }
}

/// A database with one registered player who has 1,000 jopacoin.
fn owner_database() -> FastTestDatabase {
    let database = fast_migrated_database();
    let players = PlayerRepository::new(database.path());
    players
        .add(&NewPlayer::new(OWNER, "Pet Owner", Some(GUILD)))
        .expect("register pet owner");
    players
        .update_balance(OWNER, Some(GUILD), 1_000)
        .expect("fund pet owner");
    database
}

/// The pet service with a scripted clock and dice, and its database.
struct TestPets {
    service: PetService<ScriptedRandom, FakeClock>,
    database: FastTestDatabase,
}

impl Deref for TestPets {
    type Target = PetService<ScriptedRandom, FakeClock>;

    fn deref(&self) -> &Self::Target {
        &self.service
    }
}

impl DerefMut for TestPets {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.service
    }
}

impl TestPets {
    fn execute(&self, sql: &str, parameters: impl rusqlite::Params) {
        open_test_database(self.database.path())
            .execute(sql, parameters)
            .expect("change the pet database");
    }

    fn number(&self, sql: &str) -> i64 {
        open_test_database(self.database.path())
            .query_row(sql, [], |row| row.get(0))
            .expect("read the pet database")
    }

    fn pet_count(&self) -> i64 {
        self.number("SELECT COUNT(*) FROM pets")
    }

    fn supplies(&self) -> i64 {
        self.number("SELECT COALESCE(SUM(qty), 0) FROM pet_supplies")
    }

    fn set_balance(&self, balance: i64) {
        PlayerRepository::new(self.database.path())
            .update_balance(OWNER, Some(GUILD), balance)
            .expect("set the owner's balance");
    }

    fn fund_reserve(&self, amount: i64) {
        self.execute(
            "INSERT INTO nonprofit_fund (guild_id, total_collected) VALUES (?1, ?2)
             ON CONFLICT(guild_id) DO UPDATE SET total_collected = excluded.total_collected",
            [GUILD, amount],
        );
    }

    /// Fill the pet up at `now` without going through a feed.
    fn keep_fed(&self, pet_id: i64, now: i64) {
        self.execute(
            "UPDATE pets SET last_fed_at = ?1, hunger_at_last_fed = ?2, dig_work_at = ?1
             WHERE pet_id = ?3",
            [now, MAX_HUNGER, pet_id],
        );
    }

    /// The source of every care activity that earned upbringing points.
    fn care_activity(&self) -> Vec<String> {
        let connection = open_test_database(self.database.path());
        let mut statement = connection
            .prepare(
                "SELECT first_source_key FROM pet_evolution_daily
                 WHERE first_activity = 'pet_cared' ORDER BY first_source_key",
            )
            .expect("prepare care activity");
        statement
            .query_map([], |row| row.get(0))
            .expect("read care activity")
            .collect::<Result<_, _>>()
            .expect("care activity rows")
    }
}

fn fixture() -> (TestPets, FakeClock) {
    let database = owner_database();
    let clock = FakeClock::new(T0);
    let service = PetService::new(
        database.path(),
        ScriptedRandom::default(),
        clock.clone(),
        20,
    );
    (TestPets { service, database }, clock)
}

/// Enough digging after `hatched_at` for the pet to show a hint.
fn dig_twice(database_path: &Path, hatched_at: i64) {
    let evolution = PetEvolutionRepository::new(database_path);
    for (key, at) in [("dig:1", hatched_at + 10), ("dig:2", hatched_at + 20)] {
        evolution
            .record_activity(OWNER, Some(GUILD), PetActivity::DigCompleted, key, at)
            .expect("record upbringing activity");
    }
}

fn adopt_species(service: &mut TestPets, name: &str, species: &str, egg_tier: &str) -> Pet {
    let egg = service
        .adopt(OWNER, Some(GUILD), name, egg_tier)
        .unwrap()
        .pet;
    service
        .store
        .resolve_hatch_species(egg.pet_id, Some(GUILD), species, egg.hatched_at)
        .unwrap()
}

fn adopt_common(service: &mut TestPets, name: &str) -> Pet {
    adopt_species(service, name, "common_cama", "standard")
}

fn stored(service: &mut TestPets, pet_id: i64) -> Pet {
    service
        .store
        .get_pet_by_id(pet_id, Some(GUILD))
        .unwrap()
        .unwrap()
}

fn error_code<T>(result: &PetResult<T>) -> Option<&'static str> {
    result.as_ref().err().map(|refusal| refusal.code)
}

fn previous_week_key(now: i64) -> String {
    week_key_for_timestamp(now - 7 * DAY).unwrap()
}

fn keep_alive_until_previous_week(
    service: &mut TestPets,
    clock: &FakeClock,
    target_week: &str,
    item_id: &str,
) {
    for _ in 0..8 {
        if previous_week_key(clock.now()) == target_week {
            return;
        }
        clock.set(clock.now() + DAY);
        assert!(service.feed(OWNER, Some(GUILD), item_id).is_ok());
    }
    panic!("target care week did not become the previous game week");
}

mod adopt {
    use super::*;

    #[test]
    fn suspended_adoption_returns_reopening_time_without_charge() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Snack");
        service.execute(
            "UPDATE pets SET died_at = ?1, death_cause = 'eaten', is_active = 0
             WHERE pet_id = ?2",
            params![T0, pet.pet_id],
        );
        let balance = service.balance(OWNER, Some(GUILD));
        let result = service.adopt(OWNER, Some(GUILD), "Replacement", "gilded");
        assert_eq!(error_code(&result), Some(ADOPTION_SUSPENDED));
        let Err(PetRefusal { message: error, .. }) = result else {
            panic!("expected suspension")
        };
        assert!(error.contains(&format!("<t:{}:R>", T0 + DAY)));
        assert_eq!(service.balance(OWNER, Some(GUILD)), balance);
        assert_eq!(service.pet_count(), 1);
        clock.set(T0 + DAY);
        assert!(
            service
                .adopt(OWNER, Some(GUILD), "Reformed", "standard")
                .is_ok()
        );
    }

    #[test]
    fn adopt_creates_egg_and_charges_first_fee() {
        let (mut service, _clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");

        assert_eq!(pet.adopt_fee, 20);
        assert_eq!(pet.hatched_at, T0 + EGG_HATCH_SECONDS);
        let status = service.status(OWNER, Some(GUILD)).unwrap();
        assert_eq!(status.stage, Some(PetStage::Egg));
        assert_eq!(status.hunger, 100);
        assert_eq!(service.balance(OWNER, Some(GUILD)), Some(980));
    }

    #[test]
    fn adopt_over_a_starved_pet_claims_death_and_escalates_fee() {
        let (mut service, clock) = fixture();
        let first = adopt_common(&mut service, "Blep");
        clock.set(first.hatched_at + 9 * DAY);

        let second = adopt_common(&mut service, "Blep II");

        assert_eq!(second.adopt_fee, 50);
        let dead = stored(&mut service, first.pet_id);
        assert_eq!(dead.died_at, Some(first.hatched_at + 5 * DAY));
        assert_eq!(dead.death_cause.as_deref(), Some("starvation"));
    }

    #[test]
    fn species_roll_respects_tier_weights() {
        let (mut service, clock) = fixture();
        let egg = service
            .adopt(OWNER, Some(GUILD), "Weighted", "standard")
            .unwrap()
            .pet;
        assert_eq!(egg.species, UNHATCHED_SPECIES);
        assert_eq!(egg.egg_tier, "standard");
        clock.set(egg.hatched_at);
        service.random.push_weighted("rama");

        let status = service.status(OWNER, Some(GUILD)).unwrap();

        assert_eq!(status.pet.unwrap().species, "rama");
        let weights = &service.random.last_weighted;
        let by_id = weights.iter().cloned().collect::<BTreeMap<_, _>>();
        assert_eq!(by_id["common_cama"], 1_550);
        assert_eq!(by_id["embergear_cama"], 1_500);
        assert_eq!(by_id["riverglow_cama"], 750);
        assert_eq!(by_id["prismwool_cama"], 225);
        assert_eq!(by_id["rama"], 10);
        assert_eq!(by_id["moondrift_cama"], 20);
        assert_eq!(by_id["sunspun_cama"], 20);
        assert_eq!(
            weights.iter().map(|(_, weight)| weight).sum::<i64>(),
            10_000
        );
    }

    #[test]
    fn unregistered_player_rejected() {
        let (mut service, _clock) = fixture();
        let result = service.adopt(999, Some(GUILD), "Ghost", "standard");
        assert_eq!(error_code(&result), Some(PLAYER_NOT_FOUND));
        assert_eq!(service.pet_count(), 0);
    }

    #[test]
    fn name_validation() {
        let (mut service, _clock) = fixture();
        for name in [
            "",
            "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            "hi @everyone",
            "https://spam.example",
        ] {
            assert_eq!(
                error_code(&service.adopt(OWNER, Some(GUILD), name, "standard")),
                Some(VALIDATION_ERROR)
            );
        }
        assert_eq!(service.pet_count(), 0);
        assert_eq!(service.balance(OWNER, Some(GUILD)), Some(1_000));
    }
}

mod sacrifice {
    use super::*;

    #[test]
    fn test_rejects_petless_and_egg() {
        let (mut service, _clock) = fixture();

        let petless = service.sacrifice(OWNER, Some(GUILD), "Rebirth");
        assert_eq!(error_code(&petless), Some(NO_PET));
        assert_eq!(
            petless.unwrap_err().message,
            "You have no living pet to sacrifice."
        );

        let egg = service
            .adopt(OWNER, Some(GUILD), "Eggy", "standard")
            .unwrap()
            .pet;
        let result = service.sacrifice(OWNER, Some(GUILD), "Rebirth");

        assert_eq!(error_code(&result), Some(PET_EGG));
        assert_eq!(
            result.unwrap_err().message,
            "You can't sacrifice a mystery. Let it hatch first."
        );
        assert_eq!(stored(&mut service, egg.pet_id).died_at, None);
    }

    #[test]
    fn test_rejects_bad_name() {
        let (mut service, _clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");

        let result = service.sacrifice(OWNER, Some(GUILD), "join discord.gg/scam");

        assert_eq!(error_code(&result), Some(VALIDATION_ERROR));
        assert_eq!(stored(&mut service, pet.pet_id).died_at, None);
    }

    #[test]
    fn test_fee_counts_the_sacrificed_pet() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + 1);

        let preview = service.sacrifice_preview(OWNER, Some(GUILD)).unwrap();
        assert_eq!(preview.fee, cama_domain::pet::ADOPTION_FEES[1]);
        service.random.push_tiered("rama");

        let outcome = service.sacrifice(OWNER, Some(GUILD), "Rebirth").unwrap();

        assert_eq!(outcome.fee, cama_domain::pet::ADOPTION_FEES[1]);
        assert_eq!(outcome.dead_pet.death_cause.as_deref(), Some("sacrifice"));
        assert_eq!(outcome.new_pet.species, "rama");
        assert_eq!(outcome.new_pet.egg_tier, "standard");
        assert_eq!(service.balance(OWNER, Some(GUILD)), Some(930));
    }

    #[test]
    fn test_sacrifice_at_evolution_due_does_not_evolve() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        let due_at = pet.hatched_at + cama_domain::pet::ADULT_AGE_SECONDS;
        service.keep_fed(pet.pet_id, due_at);
        clock.set(due_at);
        service.random.push_tiered("rama");

        let outcome = service.sacrifice(OWNER, Some(GUILD), "Rebirth").unwrap();

        assert_eq!(outcome.dead_pet.died_at, Some(due_at));
        assert_eq!(outcome.dead_pet.evolved_at, None);
        assert_eq!(outcome.dead_pet.evolution_calling, None);
        assert!(service.evolution.unannounced(10).is_empty());
    }

    #[test]
    fn test_weights_follow_tier_and_stage() {
        let (mut service, clock) = fixture();
        let pet = adopt_species(&mut service, "Blep", "invoker_cama", "standard");
        clock.set(pet.hatched_at + 3_600);

        let baby = service.sacrifice_preview(OWNER, Some(GUILD)).unwrap();
        assert_eq!(baby.tier, SpeciesTier::Rare);
        assert!(!baby.was_adult);
        assert_eq!(
            baby.weights,
            sacrifice_tier_weights(SpeciesTier::Rare, false)
        );

        let adult_at = pet.hatched_at + cama_domain::pet::ADULT_AGE_SECONDS;
        service.keep_fed(pet.pet_id, adult_at);
        clock.set(adult_at);

        let adult = service.sacrifice_preview(OWNER, Some(GUILD)).unwrap();
        let expected = sacrifice_tier_weights(SpeciesTier::Rare, true);
        assert!(adult.was_adult);
        assert_eq!(adult.weights, expected);
        service.random.push_tiered("rama");

        let outcome = service.sacrifice(OWNER, Some(GUILD), "Rebirth").unwrap();
        assert_eq!(outcome.new_pet.species, "rama");
        assert_eq!(service.random.tier_weights.last(), Some(&expected));
    }

    #[test]
    fn test_sacrifice_excluded_from_pity() {
        let (mut service, clock) = fixture();
        for index in 0..3 {
            let pet = adopt_common(&mut service, &format!("Common {index}"));
            clock.set(pet.hatched_at + 9 * DAY);
            assert!(
                service
                    .living_pet(OWNER, Some(GUILD), clock.now())
                    .unwrap()
                    .is_none()
            );
        }
        assert!(service.pity_active(OWNER, Some(GUILD)).unwrap());

        let egg = service
            .adopt(OWNER, Some(GUILD), "Altar Fodder", "standard")
            .unwrap()
            .pet;
        clock.set(egg.hatched_at + 1);
        service.random.push_tiered("common_cama");
        service.random.push_tiered("banana_ears");

        let outcome = service.sacrifice(OWNER, Some(GUILD), "Rebirth").unwrap();

        assert_eq!(outcome.new_pet.species, "banana_ears");
        assert_eq!(
            service
                .store
                .recent_dead_species(OWNER, Some(GUILD), 10)
                .unwrap()
                .len(),
            3
        );
        assert!(service.pity_active(OWNER, Some(GUILD)).unwrap());
        assert_eq!(
            service.store.count_dead_pets(OWNER, Some(GUILD)).unwrap(),
            4
        );
    }

    #[test]
    fn test_blocked_while_in_brawl() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + 1);
        service.execute(
            "INSERT INTO pet_brawls (guild_id, channel_id, challenger_id, challenger_pet_id,
                                             recipient_id, status, created_at, expires_at)
             VALUES (?1, 1, ?2, ?3, 200, 'pending', ?4, ?4 + 100)",
            params![GUILD, OWNER, pet.pet_id, pet.hatched_at],
        );
        service.random.push_tiered("rama");

        let result = service.sacrifice(OWNER, Some(GUILD), "Rebirth");

        assert_eq!(error_code(&result), Some(BRAWL_BUSY));
        assert_eq!(stored(&mut service, pet.pet_id).died_at, None);
        assert_eq!(service.balance(OWNER, Some(GUILD)), Some(980));
    }
}

mod egg_hatch_and_upgrade {
    use super::*;

    #[test]
    fn second_gilded_adoption_creates_a_stabled_egg() {
        let (mut service, _clock) = fixture();
        let egg = service
            .adopt(OWNER, Some(GUILD), "Blep", "standard")
            .unwrap()
            .pet;

        let result = service
            .adopt(OWNER, Some(GUILD), "Goldie", "gilded")
            .unwrap();

        let second = result.pet;
        assert_ne!(second.pet_id, egg.pet_id);
        assert_eq!(second.name, "Goldie");
        assert!(!second.is_active);
        assert_eq!(second.stabled_at, Some(egg.adopted_at));
        assert_eq!(second.egg_tier, "gilded");
        assert_eq!(service.balance(OWNER, Some(GUILD)), Some(730));
        assert_eq!(service.pet_count(), 2);
    }

    #[test]
    fn explicit_upgrade_preserves_the_selected_eggs_name() {
        let (mut service, _clock) = fixture();
        let egg = service
            .adopt(OWNER, Some(GUILD), "Blep", "standard")
            .unwrap()
            .pet;
        let upgraded = service.upgrade(OWNER, Some(GUILD), egg.pet_id).unwrap();
        assert_eq!(upgraded.pet_id, egg.pet_id);
        assert_eq!(upgraded.name, "Blep");
        assert_eq!(upgraded.egg_tier, "gilded");
        assert_eq!(service.balance(OWNER, Some(GUILD)), Some(750));
    }

    #[test]
    fn sixth_living_pet_is_rejected_without_a_charge() {
        let (mut service, _clock) = fixture();
        for index in 0..5 {
            assert!(
                service
                    .adopt(OWNER, Some(GUILD), &format!("Pet {index}"), "standard")
                    .is_ok()
            );
        }
        let result = service.adopt(OWNER, Some(GUILD), "Too Many", "standard");
        assert_eq!(error_code(&result), Some(STABLE_FULL));
        assert_eq!(service.pet_count(), 5);
        assert_eq!(service.balance(OWNER, Some(GUILD)), Some(900));
    }

    #[test]
    fn hatch_resolution_is_stable_across_sweep_retries() {
        let (mut service, clock) = fixture();
        let egg = service
            .adopt(OWNER, Some(GUILD), "Stable", "standard")
            .unwrap()
            .pet;
        clock.set(egg.hatched_at);
        service.random.push_weighted("rama");
        let first = service.sweep().unwrap().hatches[0].pet.clone();
        service.random.push_weighted("common_cama");

        let retried = service.sweep().unwrap().hatches[0].pet.clone();

        assert_eq!(first.species, "rama");
        assert_eq!(retried.species, "rama");
        assert_eq!(service.random.weighted.len(), 1);
    }
}

mod feeding {
    use super::*;

    #[test]
    fn successful_feed_records_one_care_activity() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "tango", 1).is_ok());
        clock.set(pet.hatched_at + DAY);

        assert!(service.feed(OWNER, Some(GUILD), "tango").is_ok());

        assert_eq!(
            service.care_activity(),
            [format!("pet-care:{}:{}:1", pet.pet_id, clock.now())]
        );
    }

    #[test]
    fn feeding_works_when_the_activity_cannot_be_recorded() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "tango", 1).is_ok());
        clock.set(pet.hatched_at + DAY);
        service.execute("DROP TABLE pet_evolution_daily", []);

        assert!(service.feed(OWNER, Some(GUILD), "tango").is_ok());
    }

    #[test]
    fn feed_flow() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "tango", 5).is_ok());
        clock.set(pet.hatched_at + 2 * DAY);

        let outcome = service.feed(OWNER, Some(GUILD), "tango").unwrap();

        assert_eq!(outcome.old_hunger, 60);
        assert_eq!(outcome.new_hunger, 85);
        assert_eq!(outcome.remaining_qty, 4);
        assert_eq!(outcome.feeds_left_today, 3);
        assert_eq!(outcome.pet.times_fed, 1);
    }

    #[test]
    fn feed_egg_rejected() {
        let (mut service, _clock) = fixture();
        let _pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "tango", 1).is_ok());

        let result = service.feed(OWNER, Some(GUILD), "tango");

        assert_eq!(error_code(&result), Some(PET_EGG));
        assert_eq!(service.supplies(), 1);
    }

    #[test]
    fn feed_full_pet_rejected() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "tango", 1).is_ok());
        clock.set(pet.hatched_at);

        let result = service.feed(OWNER, Some(GUILD), "tango");

        assert_eq!(error_code(&result), Some(PET_FULL));
        assert_eq!(service.supplies(), 1);
    }

    #[test]
    fn feed_without_supplies() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + DAY);

        let result = service.feed(OWNER, Some(GUILD), "tango");

        assert_eq!(error_code(&result), Some(NO_SUPPLIES));
        assert_eq!(stored(&mut service, pet.pet_id).times_fed, 0);
    }

    #[test]
    fn starved_pet_feeds_as_dead() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "cheese", 2).is_ok());
        clock.set(pet.hatched_at + 6 * DAY);

        let result = service.feed(OWNER, Some(GUILD), "cheese");

        assert_eq!(error_code(&result), Some(NO_PET));
        let dead = stored(&mut service, pet.pet_id);
        assert_eq!(dead.died_at, Some(pet.hatched_at + 5 * DAY));
        assert_eq!(service.supplies(), 2);
    }

    #[test]
    fn rama_spits_at_seeded_roll() {
        let (mut service, clock) = fixture();
        let pet = adopt_species(&mut service, "Rama", "rama", "standard");
        assert!(service.buy(OWNER, Some(GUILD), "tango", 2).is_ok());
        clock.set(pet.hatched_at + 2 * DAY);
        service.random.push_integer(1);

        let spat = service.feed(OWNER, Some(GUILD), "tango").unwrap();

        assert!(spat.spat);
        assert_eq!(spat.new_hunger, spat.old_hunger);
        assert_eq!(spat.remaining_qty, 1);
        assert_eq!(spat.pet.times_fed, 0);
        service.random.push_integer(2);
        let eaten = service.feed(OWNER, Some(GUILD), "tango").unwrap();
        assert!(!eaten.spat);
        assert!(eaten.new_hunger > eaten.old_hunger);
        assert_eq!(eaten.remaining_qty, 0);
    }
}

mod passive_dig_work {
    use super::*;

    #[test]
    fn status_previews_historical_work_without_persisting_it() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + 2 * DAY);

        let status = service.status(OWNER, Some(GUILD)).unwrap();
        let persisted = stored(&mut service, pet.pet_id);

        assert_eq!(status.dig_work_units, 22 * DAY + DAY / 5);
        assert_eq!(status.dig_work_rate, 8);
        assert_eq!(persisted.dig_work_units, 0);
        assert_eq!(persisted.dig_work_at, pet.hatched_at);
    }

    #[test]
    fn feed_settles_old_moods_before_moving_the_hunger_anchor() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "cheese", 1).is_ok());
        clock.set(pet.hatched_at + 2 * DAY);

        assert!(service.feed(OWNER, Some(GUILD), "cheese").is_ok());

        let settled = stored(&mut service, pet.pet_id);
        assert_eq!(settled.dig_work_units, 22 * DAY + DAY / 5);
        assert_eq!(settled.dig_work_at, clock.now());
        clock.set(clock.now() + DAY);
        let status = service.status(OWNER, Some(GUILD)).unwrap();
        assert_eq!(status.dig_work_units, 34 * DAY + DAY / 5);
    }

    #[test]
    fn pamper_settles_before_the_happy_override_starts() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + 2 * DAY);

        assert!(service.buy(OWNER, Some(GUILD), "salt_lick", 1).is_ok());

        clock.set(clock.now() + DAY / 2);
        let status = service.status(OWNER, Some(GUILD)).unwrap();
        assert_eq!(status.dig_work_units, 28 * DAY + DAY / 5);
    }

    #[test]
    fn match_top_up_settles_before_moving_the_hunger_anchor() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + 2 * DAY);

        let fed = service.on_match_win(&[OWNER], Some(GUILD));

        assert_eq!(fed.len(), 1);
        let settled = stored(&mut service, pet.pet_id);
        assert_eq!(settled.dig_work_units, 22 * DAY + DAY / 5);
        assert_eq!(settled.dig_work_at, clock.now());
    }

    #[test]
    fn starvation_settles_only_the_productive_lifetime() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + 9 * DAY);

        assert!(service.status(OWNER, Some(GUILD)).unwrap().pet.is_none());

        let dead = stored(&mut service, pet.pet_id);
        assert_eq!(dead.dig_work_units, 34 * DAY + 7 * DAY / 20);
        assert_eq!(dead.dig_work_at, pet.hatched_at + 5 * DAY);
    }

    #[test]
    fn dig_work_preview_resolves_ready_egg_before_offering_work() {
        let (mut service, clock) = fixture();
        let egg = service
            .adopt(OWNER, Some(GUILD), "Blep", "standard")
            .unwrap()
            .pet;
        clock.set(egg.hatched_at);

        let offer = service
            .preview_dig_work(OWNER, Some(GUILD), clock.now())
            .unwrap()
            .expect("ready egg should offer passive work");
        let hatched = stored(&mut service, egg.pet_id);

        assert_ne!(hatched.species, UNHATCHED_SPECIES);
        assert_eq!(offer.pet_id, egg.pet_id);
        assert_eq!(offer.expected_units, hatched.dig_work_units);
        assert_eq!(offer.expected_at, hatched.dig_work_at);
    }

    #[test]
    fn dig_work_preview_rejects_pre_hatch_egg_without_resolving_species() {
        let (mut service, clock) = fixture();
        let egg = service
            .adopt(OWNER, Some(GUILD), "Blep", "standard")
            .unwrap()
            .pet;
        let now = egg.hatched_at - 1;
        clock.set(now);

        assert!(
            service
                .preview_dig_work(OWNER, Some(GUILD), now)
                .unwrap()
                .is_none()
        );
        let still_egg = stored(&mut service, egg.pet_id);
        assert_eq!(still_egg.species, UNHATCHED_SPECIES);
    }

    #[test]
    fn dig_work_preview_claims_historical_starvation_before_rejecting_work() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        let starvation_at = pet.starvation_time(service.decay_per_day).unwrap();
        clock.set(starvation_at + DAY);

        assert!(
            service
                .preview_dig_work(OWNER, Some(GUILD), clock.now())
                .unwrap()
                .is_none()
        );
        let dead = stored(&mut service, pet.pet_id);
        assert_eq!(dead.died_at, Some(starvation_at));
        assert_eq!(dead.death_cause.as_deref(), Some("starvation"));
        assert_eq!(dead.dig_work_units, 34 * DAY + 7 * DAY / 20);
        assert_eq!(dead.dig_work_at, starvation_at);
    }

    #[test]
    fn aegis_revive_preserves_work_earned_before_starvation() {
        let (mut service, clock) = fixture();
        let pet = adopt_species(&mut service, "Shelly", "aegis_cama", "standard");
        let starved_at = pet.starvation_time(service.decay_per_day).unwrap();
        clock.set(starved_at + 60);

        let status = service.status(OWNER, Some(GUILD)).unwrap();

        let revived = status.pet.unwrap();
        assert_eq!(revived.dig_work_units, 34 * DAY + 7 * DAY / 20);
        assert_eq!(revived.dig_work_at, starved_at);
        assert_eq!(revived.aegis_used, 1);
    }

    #[test]
    fn dig_work_preview_revives_aegis_before_offering_work() {
        let (mut service, clock) = fixture();
        let pet = adopt_species(&mut service, "Shelly", "aegis_cama", "standard");
        let starvation_at = pet.starvation_time(service.decay_per_day).unwrap();
        clock.set(starvation_at + 3_600);

        let offer = service
            .preview_dig_work(OWNER, Some(GUILD), clock.now())
            .unwrap()
            .expect("Aegis should revive the pet before Dig work is offered");
        let revived = stored(&mut service, pet.pet_id);

        assert_eq!(revived.aegis_used, 1);
        assert_eq!(revived.last_fed_at, starvation_at);
        assert_eq!(revived.hunger_at_last_fed, AEGIS_REVIVE_HUNGER);
        assert_eq!(revived.dig_work_units, 34 * DAY + 7 * DAY / 20);
        assert_eq!(revived.dig_work_at, starvation_at);
        assert_eq!(offer.expected_units, revived.dig_work_units);
        assert_eq!(offer.expected_at, revived.dig_work_at);
    }

    #[test]
    fn dig_work_preview_claims_second_starvation_after_aegis_is_spent() {
        let (mut service, clock) = fixture();
        let pet = adopt_species(&mut service, "Shelly", "aegis_cama", "standard");
        let first_starvation = pet.starvation_time(service.decay_per_day).unwrap();
        clock.set(first_starvation + 3_600);

        assert!(
            service
                .preview_dig_work(OWNER, Some(GUILD), clock.now())
                .unwrap()
                .is_some()
        );
        let revived = stored(&mut service, pet.pet_id);
        assert_eq!(revived.aegis_used, 1);

        let second_starvation = first_starvation + DAY / 2;
        clock.set(second_starvation + 3_600);
        assert!(
            service
                .preview_dig_work(OWNER, Some(GUILD), clock.now())
                .unwrap()
                .is_none()
        );
        let dead = stored(&mut service, pet.pet_id);
        assert_eq!(dead.aegis_used, 1);
        assert_eq!(dead.died_at, Some(second_starvation));
        assert_eq!(dead.death_cause.as_deref(), Some("starvation"));
        assert_eq!(dead.dig_work_at, second_starvation);
    }
}

mod quirks {
    use super::*;

    #[test]
    fn aegis_revive_fires_once_then_death() {
        let (mut service, clock) = fixture();
        let pet = adopt_species(&mut service, "Shelly", "aegis_cama", "standard");
        let starve_1 = pet.hatched_at + 5 * DAY;
        let starve_2 = starve_1 + DAY / 2;
        clock.set(starve_1 + 3_600);

        let revived = service.status(OWNER, Some(GUILD)).unwrap();

        assert_eq!(revived.pet.as_ref().map(|pet| pet.aegis_used), Some(1));
        clock.set(starve_2 + 3_600);
        let dead = service.status(OWNER, Some(GUILD)).unwrap();
        assert!(dead.pet.is_none());
        assert_eq!(dead.last_dead.unwrap().died_at, Some(starve_2));
    }

    #[test]
    fn frostwool_discount_applies_to_buy() {
        let (mut service, clock) = fixture();
        let pet = adopt_species(&mut service, "Frosty", "crystal_cama", "standard");
        clock.set(pet.hatched_at);

        let result = service.buy(OWNER, Some(GUILD), "cheese", 2).unwrap();

        assert_eq!(result.total_cost, 54);
        assert_eq!(result.new_qty, Some(2));
    }

    #[test]
    fn unhatched_frostwool_uses_species_neutral_prices() {
        let (mut service, clock) = fixture();
        let pet = service
            .adopt(OWNER, Some(GUILD), "Secret", "standard")
            .unwrap()
            .pet;
        assert!(clock.now() < pet.hatched_at);
        assert_eq!(pet.species, UNHATCHED_SPECIES);

        let result = service.buy(OWNER, Some(GUILD), "cheese", 2).unwrap();

        assert_eq!(result.total_cost, 60);
    }

    #[test]
    fn invoker_salt_lick_lasts_longer() {
        let (mut service, clock) = fixture();
        let pet = adopt_species(&mut service, "Orbs", "invoker_cama", "standard");
        clock.set(pet.hatched_at);

        let result = service.buy(OWNER, Some(GUILD), "salt_lick", 1).unwrap();

        assert_eq!(result.pampered_until, Some(clock.now() + 18 * 3_600));
        assert_eq!(service.care_activity().len(), 1);
    }

    #[test]
    fn gilded_refund_bonus() {
        let (mut service, clock) = fixture();
        let pet = adopt_species(&mut service, "Goldie", "jopacama", "standard");
        assert!(service.buy(OWNER, Some(GUILD), "cheese", 20).is_ok());
        clock.set(pet.hatched_at + 2 * DAY);
        assert!(service.feed(OWNER, Some(GUILD), "cheese").is_ok());
        service.fund_reserve(500);
        let care_week = week_key_for_timestamp(clock.now()).unwrap();
        keep_alive_until_previous_week(&mut service, &clock, &care_week, "cheese");
        service.random.push_integer(100);

        let notices = service.sweep().unwrap().refunds;

        let payout = notices
            .iter()
            .find(|notice| notice.week_key == care_week)
            .unwrap()
            .payouts[0];
        assert_eq!(payout.multiplier_pct, 110);
        assert_eq!(payout.amount, payout.consumed_jc * 110 / 100);
    }
}

mod gacha {
    use super::*;

    #[test]
    fn gilded_egg_charges_premium_and_skips_commons() {
        let (mut service, clock) = fixture();
        let outcome = service
            .adopt(OWNER, Some(GUILD), "Fancy", "gilded")
            .unwrap();
        let pet = outcome.pet;
        assert_eq!(outcome.egg_tier, "gilded");
        assert_eq!(pet.adopt_fee, 20 + 230);
        assert_eq!(pet.species, UNHATCHED_SPECIES);
        clock.set(pet.hatched_at);
        service.random.push_tiered("rama");

        let hatched = service.status(OWNER, Some(GUILD)).unwrap().pet.unwrap();

        assert_ne!(get_species(&hatched.species).tier, SpeciesTier::Common);
        assert_eq!(service.balance(OWNER, Some(GUILD)), Some(750));
    }

    #[test]
    fn gilded_odds_over_many_rolls_never_common() {
        let (mut service, _clock) = fixture();
        let tiers = (0..200)
            .map(|_| {
                let species = service.random.tiered_species(GILDED_TIER_WEIGHTS);
                get_species(&species).tier
            })
            .collect::<BTreeSet<_>>();

        assert!(!tiers.contains(&SpeciesTier::Common));
        assert!(tiers.contains(&SpeciesTier::Uncommon));
        assert!(
            service
                .random
                .tier_weights
                .iter()
                .all(|weights| weights.common == 0)
        );
    }

    #[test]
    fn pity_activates_after_three_common_deaths() {
        let (mut service, clock) = fixture();
        service.set_balance(5_000);
        for index in 0..3 {
            let pet = adopt_common(&mut service, &format!("Common {index}"));
            clock.set(pet.hatched_at + 9 * DAY);
            assert!(
                service
                    .living_pet(OWNER, Some(GUILD), clock.now())
                    .unwrap()
                    .is_none()
            );
        }
        assert!(service.pity_active(OWNER, Some(GUILD)).unwrap());

        let outcome = service
            .adopt(OWNER, Some(GUILD), "Pity Roll", "standard")
            .unwrap();

        assert!(outcome.pity_active);
        clock.set(outcome.pet.hatched_at);
        service.random.push_tiered("jopacama");
        let pet = service.status(OWNER, Some(GUILD)).unwrap().pet.unwrap();
        assert_ne!(get_species(&pet.species).tier, SpeciesTier::Common);
        assert_eq!(service.random.tier_weights.last(), Some(&PITY_TIER_WEIGHTS));
    }

    #[test]
    fn pity_broken_by_a_non_common() {
        let (mut service, clock) = fixture();
        service.set_balance(5_000);
        for (name, species) in [
            ("C1", "common_cama"),
            ("Fancy", "jopacama"),
            ("C2", "common_cama"),
        ] {
            let pet = adopt_species(&mut service, name, species, "standard");
            clock.set(pet.hatched_at + 9 * DAY);
            assert!(
                service
                    .living_pet(OWNER, Some(GUILD), clock.now())
                    .unwrap()
                    .is_none()
            );
        }
        assert!(!service.pity_active(OWNER, Some(GUILD)).unwrap());
    }

    #[test]
    fn trinket_roll_equips_and_dupes_refund() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + DAY);
        service.random.push_weighted("top_hat");

        let first = service.roll_trinket(OWNER, Some(GUILD)).unwrap();

        assert!(!first.duplicate);
        assert_eq!(first.net_cost, 25);
        assert_eq!(first.owned_count, 1);
        assert_eq!(
            stored(&mut service, pet.pet_id).accessory.as_deref(),
            Some("top_hat")
        );
        let after_first = service.balance(OWNER, Some(GUILD)).unwrap();
        service.random.push_weighted("top_hat");
        let duplicate = service.roll_trinket(OWNER, Some(GUILD)).unwrap();
        assert!(duplicate.duplicate);
        assert_eq!(duplicate.net_cost, 15);
        assert_eq!(duplicate.owned_count, 1);
        assert_eq!(service.balance(OWNER, Some(GUILD)), Some(after_first - 15));
    }

    #[test]
    fn trinket_requires_hatched_living_pet() {
        let (mut service, _clock) = fixture();
        assert_eq!(
            error_code(&service.roll_trinket(OWNER, Some(GUILD))),
            Some(NO_PET)
        );
        let _pet = adopt_common(&mut service, "Blep");
        assert_eq!(
            error_code(&service.roll_trinket(OWNER, Some(GUILD))),
            Some(PET_EGG)
        );
    }

    #[test]
    fn wear_trinket_owned_only() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + DAY);
        assert_eq!(
            error_code(&service.wear_trinket(OWNER, Some(GUILD), "red_bow")),
            Some(VALIDATION_ERROR)
        );
        service.random.push_weighted("red_bow");
        assert!(service.roll_trinket(OWNER, Some(GUILD)).is_ok());
        service.random.push_weighted("top_hat");
        assert!(service.roll_trinket(OWNER, Some(GUILD)).is_ok());

        let result = service.wear_trinket(OWNER, Some(GUILD), "red_bow");

        assert!(result.is_ok());
        assert_eq!(
            stored(&mut service, pet.pet_id).accessory.as_deref(),
            Some("red_bow")
        );
    }
}

mod match_hook {
    use super::*;

    #[test]
    fn win_feeds_living_pets_and_skips_eggs() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + 2 * DAY);

        let fed = service.on_match_win(&[OWNER, 555], Some(GUILD));

        assert_eq!(fed.len(), 1);
        assert_eq!(fed[0].0.pet_id, pet.pet_id);
        assert_eq!(fed[0].1, 10);
        assert_eq!(fed[0].0.last_fed_at, clock.now());
        assert_eq!(fed[0].0.hunger_at_last_fed, 70);
        assert_eq!(service.status(OWNER, Some(GUILD)).unwrap().hunger, 70);
    }

    #[test]
    fn win_reports_only_fullness_actually_applied() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + DAY / 4);

        let fed = service.on_match_win(&[OWNER], Some(GUILD));

        assert_eq!(fed[0].1, 5);
        assert_eq!(service.status(OWNER, Some(GUILD)).unwrap().hunger, 100);
    }

    #[test]
    fn pack_cama_gets_bonus() {
        let (mut service, clock) = fixture();
        let pet = adopt_species(&mut service, "Donkey", "courier_cama", "standard");
        clock.set(pet.hatched_at + 2 * DAY);

        let fed = service.on_match_win(&[OWNER], Some(GUILD));

        assert_eq!(fed[0].1, 15);
        assert_eq!(fed[0].0.hunger_at_last_fed, 75);
    }

    #[test]
    fn hook_never_raises() {
        let (mut service, _clock) = fixture();
        service.execute("DROP TABLE pets", []);
        assert!(service.on_match_win(&[OWNER], Some(GUILD)).is_empty());
    }
}

mod sweep {
    use super::*;

    #[test]
    fn sweep_hatches_once() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + 60);

        let result = service.sweep().unwrap();

        assert_eq!(
            result
                .hatches
                .iter()
                .map(|notice| notice.pet.pet_id)
                .collect::<Vec<_>>(),
            vec![pet.pet_id]
        );
        service
            .mark_hatch_announced(&result.hatches[0].pet)
            .unwrap();
        assert!(service.sweep().unwrap().hatches.is_empty());
    }

    #[test]
    fn sweep_claims_death_at_starvation_moment() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        clock.set(pet.hatched_at + 9 * DAY);

        let result = service.sweep().unwrap();

        assert_eq!(result.deaths.len(), 1);
        assert_eq!(result.deaths[0].pet.died_at, Some(pet.hatched_at + 5 * DAY));
        assert_eq!(service.sweep().unwrap().deaths.len(), 1);
        service.mark_death_announced(&result.deaths[0].pet).unwrap();
        assert!(service.sweep().unwrap().deaths.is_empty());
    }

    #[test]
    fn refund_requires_alive_at_payout() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "tango", 4).is_ok());
        clock.set(pet.hatched_at + DAY);
        assert!(service.feed(OWNER, Some(GUILD), "tango").is_ok());
        service.fund_reserve(500);
        let balance_before = service.balance(OWNER, Some(GUILD)).unwrap();
        clock.set(pet.hatched_at + 12 * DAY);

        let result = service.sweep().unwrap();

        assert!(result.refunds.is_empty());
        assert_eq!(service.balance(OWNER, Some(GUILD)), Some(balance_before));
        assert!(stored(&mut service, pet.pet_id).died_at.is_some());
    }

    #[test]
    fn refund_pays_and_claims_window_once() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "cheese", 3).is_ok());
        clock.set(pet.hatched_at + 2 * DAY);
        assert!(service.feed(OWNER, Some(GUILD), "cheese").is_ok());
        service.fund_reserve(500);
        let care_week = week_key_for_timestamp(clock.now()).unwrap();
        keep_alive_until_previous_week(&mut service, &clock, &care_week, "cheese");
        let balance_before = service.balance(OWNER, Some(GUILD)).unwrap();
        service.random.push_integer(200);

        let result = service.sweep().unwrap();

        assert_eq!(result.refunds.len(), 1);
        let notice = result.refunds[0].clone();
        assert_eq!(notice.week_key, care_week);
        assert_eq!(notice.total_paid, 60);
        assert!(!notice.scaled_down);
        assert_eq!(
            service.balance(OWNER, Some(GUILD)),
            Some(balance_before + 60)
        );
        service.random.push_integer(200);
        assert_eq!(service.sweep().unwrap().refunds, vec![notice.clone()]);
        assert_eq!(
            service.balance(OWNER, Some(GUILD)),
            Some(balance_before + 60)
        );
        service.mark_refund_announced(&notice).unwrap();
        assert!(service.sweep().unwrap().refunds.is_empty());
    }

    #[test]
    fn stale_snapshot_never_kills_a_fed_pet() {
        let (mut service, clock) = fixture();
        let stale = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "cheese", 2).is_ok());
        clock.set(stale.hatched_at + 4 * DAY);
        assert!(service.feed(OWNER, Some(GUILD), "cheese").is_ok());
        clock.set(stale.hatched_at + 6 * DAY);

        let resolved = service
            .resolve_starvation(stale.clone(), clock.now())
            .unwrap();

        assert!(resolved.as_ref().is_some_and(|pet| pet.died_at.is_none()));
        assert!(stored(&mut service, stale.pet_id).died_at.is_none());
    }

    #[test]
    fn empty_fund_leaves_week_unclaimed_until_topped_up() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "cheese", 20).is_ok());
        clock.set(pet.hatched_at + 2 * DAY);
        assert!(service.feed(OWNER, Some(GUILD), "cheese").is_ok());
        let care_week = week_key_for_timestamp(clock.now()).unwrap();
        keep_alive_until_previous_week(&mut service, &clock, &care_week, "cheese");
        service.fund_reserve(0);
        service.random.push_integer(200);

        assert!(service.sweep().unwrap().refunds.is_empty());
        assert!(
            !service
                .store
                .is_refund_window_paid(Some(GUILD), &care_week)
                .unwrap()
        );
        service.fund_reserve(500);
        let _keep_alive_attempt = service.feed(OWNER, Some(GUILD), "cheese");
        service.random.push_integer(200);
        let notices = service.sweep().unwrap().refunds;
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].total_paid, 60);
    }

    #[test]
    fn outage_spanning_week_still_pays_both_weeks_via_lookback() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "cheese", 25).is_ok());
        clock.set(pet.hatched_at + 2 * DAY);
        assert!(service.feed(OWNER, Some(GUILD), "cheese").is_ok());
        let week_w = week_key_for_timestamp(clock.now()).unwrap();
        service.fund_reserve(500);
        while week_key_for_timestamp(clock.now()).unwrap() == week_w {
            clock.set(clock.now() + DAY);
            assert!(service.feed(OWNER, Some(GUILD), "cheese").is_ok());
        }
        let week_w1 = week_key_for_timestamp(clock.now()).unwrap();
        while week_key_for_timestamp(clock.now() + DAY).unwrap() == week_w1 {
            clock.set(clock.now() + DAY);
            assert!(service.feed(OWNER, Some(GUILD), "cheese").is_ok());
        }
        clock.set(clock.now() + DAY);
        service.random.push_integer(100);
        service.random.push_integer(100);

        let notices = service.sweep().unwrap().refunds;

        let paid_weeks = notices
            .iter()
            .map(|notice| notice.week_key.clone())
            .collect::<BTreeSet<_>>();
        assert!(paid_weeks.contains(&week_w));
        assert!(paid_weeks.contains(&week_w1));
        assert_eq!(paid_weeks.len(), 2);
    }

    #[test]
    fn refund_scales_down_to_fund() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "cheese", 3).is_ok());
        clock.set(pet.hatched_at + 2 * DAY);
        assert!(service.feed(OWNER, Some(GUILD), "cheese").is_ok());
        service.fund_reserve(5);
        let care_week = week_key_for_timestamp(clock.now()).unwrap();
        keep_alive_until_previous_week(&mut service, &clock, &care_week, "cheese");
        service.random.push_integer(200);

        let result = service.sweep().unwrap();

        let notice = result
            .refunds
            .iter()
            .find(|notice| notice.week_key == care_week)
            .unwrap();
        assert!(notice.scaled_down);
        assert_eq!(notice.total_paid, 5);
        assert_eq!(
            service.store.get_refund_pool_balance(Some(GUILD)).unwrap(),
            0
        );
    }

    #[test]
    fn refund_is_not_starved_by_an_active_disburse_vote() {
        let (mut service, clock) = fixture();
        let pet = adopt_common(&mut service, "Blep");
        assert!(service.buy(OWNER, Some(GUILD), "cheese", 3).is_ok());
        clock.set(pet.hatched_at + 2 * DAY);
        assert!(service.feed(OWNER, Some(GUILD), "cheese").is_ok());
        // An open vote has locked the reserve, leaving a tiny budget.
        service.fund_reserve(1);
        service.execute(
            "INSERT INTO disburse_proposals (guild_id, proposal_id, fund_amount,
                                                     quorum_required, status)
             VALUES (?1, 1, 500, 1, 'active')",
            [GUILD],
        );
        let care_week = week_key_for_timestamp(clock.now()).unwrap();
        keep_alive_until_previous_week(&mut service, &clock, &care_week, "cheese");
        service.random.push_integer(200);

        let result = service.sweep().unwrap();

        let notice = result
            .refunds
            .iter()
            .find(|notice| notice.week_key == care_week)
            .unwrap();
        assert!(!notice.scaled_down);
        assert!(notice.total_paid > 1);
        assert_eq!(
            service.number("SELECT fund_amount FROM disburse_proposals"),
            500 - notice.total_paid
        );
        assert_eq!(
            service.number("SELECT total_collected FROM nonprofit_fund"),
            1
        );
    }
}

#[test]
fn production_service_admits_migrated_sqlite_and_recovers_pet_after_restart() {
    let database = owner_database();

    let mut first = PetService::new(database.path(), SeededPetRandom::new(11), move || T0, 20);
    let adopted = first.adopt(OWNER, Some(GUILD), "Blep", "standard").unwrap();
    assert_eq!(adopted.pet.name, "Blep");
    assert_eq!(
        first.status(OWNER, Some(GUILD)).unwrap().stage,
        Some(PetStage::Egg)
    );
    drop(first);

    let mut restarted = PetService::new(
        database.path(),
        SeededPetRandom::new(11),
        move || T0 + EGG_HATCH_SECONDS,
        20,
    );
    let status = restarted.status(OWNER, Some(GUILD)).unwrap();
    assert_ne!(status.stage, Some(PetStage::Egg));
    assert_ne!(status.pet.unwrap().species, "unhatched");
    assert_eq!(restarted.balance(OWNER, Some(GUILD)), Some(980));
}

#[test]
fn production_status_surfaces_the_upbringing_hint_from_recorded_activity() {
    let database = owner_database();
    let mut service = PetService::new(database.path(), SeededPetRandom::new(11), move || T0, 20);
    service
        .adopt(OWNER, Some(GUILD), "Blep", "standard")
        .unwrap();

    let hatched = T0 + EGG_HATCH_SECONDS;
    let mut service = PetService::new(
        database.path(),
        SeededPetRandom::new(11),
        move || hatched + 100,
        20,
    );
    assert_eq!(
        service.status(OWNER, Some(GUILD)).unwrap().evolution_hint,
        None,
        "no upbringing activity yet"
    );
    dig_twice(database.path(), hatched);

    let status = service.status(OWNER, Some(GUILD)).unwrap();
    assert_eq!(status.evolution_hint.as_deref(), Some("delving"));
}

#[test]
fn an_evolved_pet_has_no_upbringing_hint() {
    let (mut service, clock) = fixture();
    let pet = adopt_common(&mut service, "Blep");
    dig_twice(service.database.path(), pet.hatched_at);
    clock.set(pet.hatched_at + DAY);
    let growing = service.status(OWNER, Some(GUILD)).unwrap();
    assert_eq!(growing.evolution_hint.as_deref(), Some("delving"));

    let due_at = growing.pet.unwrap().evolution_due_at.unwrap();
    service.keep_fed(pet.pet_id, due_at);
    clock.set(due_at);

    let evolved = service.status(OWNER, Some(GUILD)).unwrap();
    assert_eq!(evolved.pet.unwrap().evolved_at, Some(due_at));
    assert_eq!(evolved.evolution_hint, None);
}

#[test]
fn production_altar_is_atomic_and_recovers_the_rebirth_after_restart() {
    let database = owner_database();

    let mut service = PetService::new(database.path(), SeededPetRandom::new(17), move || T0, 20);
    let adopted = service
        .adopt(OWNER, Some(GUILD), "Offering", "standard")
        .unwrap();
    let ritual_at = adopted.pet.hatched_at + 1;
    drop(service);
    PetRepository::new(database.path())
        .resolve_hatch_species(
            adopted.pet.pet_id,
            Some(GUILD),
            "invoker_cama",
            adopted.pet.hatched_at,
        )
        .expect("resolve offered pet species");

    let mut service = PetService::new(
        database.path(),
        SeededPetRandom::new(17),
        move || ritual_at,
        20,
    );
    let preview = service.sacrifice_preview(OWNER, Some(GUILD)).unwrap();
    assert_eq!(preview.fee, 50);
    let outcome = service.sacrifice(OWNER, Some(GUILD), "Rebirth").unwrap();
    assert_eq!(outcome.dead_pet.death_cause.as_deref(), Some("sacrifice"));
    assert_ne!(outcome.new_pet.species, "unhatched");
    assert_eq!(outcome.new_pet.hatched_at, ritual_at + EGG_HATCH_SECONDS);
    drop(service);

    let mut restarted = PetService::new(
        database.path(),
        SeededPetRandom::new(99),
        move || ritual_at + 1,
        20,
    );
    let status = restarted.status(OWNER, Some(GUILD)).unwrap();
    assert_eq!(
        status.pet.as_ref().map(|pet| pet.name.as_str()),
        Some("Rebirth")
    );
    assert_eq!(status.stage, Some(PetStage::Egg));
    assert_eq!(restarted.balance(OWNER, Some(GUILD)), Some(930));
    assert!(
        PetRepository::new(database.path())
            .recent_dead_species(OWNER, Some(GUILD), 10)
            .expect("read pity history")
            .is_empty(),
        "altar deaths must not count toward pity"
    );
}

#[test]
fn production_sweep_rehydrates_durable_eating_outcome_after_restart() {
    let database = owner_database();

    let adult_at = T0 + EGG_HATCH_SECONDS + ADULT_AGE_SECONDS;
    let mut service = PetService::new(database.path(), SeededPetRandom::new(13), move || T0, 20);
    let adopted = service
        .adopt(OWNER, Some(GUILD), "Dinner", "standard")
        .unwrap();
    drop(service);
    PetRepository::new(database.path())
        .resolve_hatch_species(
            adopted.pet.pet_id,
            Some(GUILD),
            "common_cama",
            T0 + EGG_HATCH_SECONDS,
        )
        .expect("resolve hatch before adulthood");
    open_test_database(database.path())
        .execute(
            "UPDATE pets SET last_fed_at=?1,hunger_at_last_fed=100,dig_work_at=?1
             WHERE pet_id=?2",
            params![adult_at, adopted.pet.pet_id],
        )
        .expect("refresh adult hunger anchor");
    let mut service = PetService::new(
        database.path(),
        SeededPetRandom::new(13),
        move || adult_at,
        20,
    );
    let pet = service
        .status(OWNER, Some(GUILD))
        .unwrap()
        .pet
        .expect("adult pet");
    assert_eq!(pet.stage(adult_at), PetStage::Adult);
    PetEatingRepository::new(database.path())
        .eat_adult_pet_atomic(
            EatAdultPetRequest {
                discord_id: OWNER,
                guild_id: Some(GUILD),
                pet_id: pet.pet_id,
                expected_last_fed_at: pet.last_fed_at,
                expected_hunger: pet.hunger_at_last_fed,
                reward: 123,
                penalty_games: 4,
                now: adult_at,
            },
            &cama_db::profit_deductions::ProfitDeductionPolicy::none(),
        )
        .expect("eat pet atomically");
    drop(service);

    let mut restarted = PetService::new(
        database.path(),
        SeededPetRandom::new(99),
        move || adult_at + 1,
        20,
    );
    let outcome = restarted.sweep().expect("restart sweep succeeds");
    assert_eq!(outcome.deaths.len(), 1);
    let durable = outcome.deaths[0]
        .eating_outcome
        .as_ref()
        .expect("durable eating outcome");
    assert_eq!(durable.reward, 123);
    assert_eq!(durable.penalty_games_added, 4);
    assert_eq!(durable.penalty_games_remaining, 4);
    assert_eq!(durable.new_balance, 1_103);
}

#[test]
fn production_sweep_names_the_claim_activated_pet_across_instances() {
    let database = owner_database();

    let mut service = PetService::new(database.path(), SeededPetRandom::new(11), move || T0, 20);
    let first = service
        .adopt(OWNER, Some(GUILD), "Blep", "standard")
        .unwrap()
        .pet;
    let second = service
        .adopt(OWNER, Some(GUILD), "Second", "standard")
        .unwrap()
        .pet;
    let third = service
        .adopt(OWNER, Some(GUILD), "Third", "standard")
        .unwrap()
        .pet;
    drop(service);
    let repository = PetRepository::new(database.path());
    // Only the active pet can hatch; "Second" and "Third" stay stabled eggs.
    repository
        .resolve_hatch_species(first.pet_id, Some(GUILD), "common_cama", first.hatched_at)
        .expect("resolve hatch species");

    // Instance 1 (a command path) lazily claims the starvation death, which
    // auto-activates the oldest stabled pet, "Second".
    let claim_at = first.hatched_at + 6 * DAY;
    let mut claimer = PetService::new(
        database.path(),
        SeededPetRandom::new(11),
        move || claim_at,
        20,
    );
    let _ = claimer.status(OWNER, Some(GUILD));
    drop(claimer);
    assert!(
        repository
            .get_pet_by_id(first.pet_id, Some(GUILD))
            .unwrap()
            .unwrap()
            .died_at
            .is_some(),
        "the command path must have claimed the starvation death"
    );

    // The owner voluntarily switches to "Third" before any announcement.
    repository
        .activate_pet_atomic(ActivatePetRequest {
            discord_id: OWNER,
            guild_id: Some(GUILD),
            pet_id: third.pet_id,
            cost: 25,
            cooldown_seconds: DAY,
            now: claim_at + 100,
        })
        .expect("switch to third");

    // Instance 2 announces the death: it must name the pet the claim
    // activated, not the pet that is active now.
    let mut sweeper = PetService::new(
        database.path(),
        SeededPetRandom::new(99),
        move || claim_at + 200,
        20,
    );
    let outcome = sweeper.sweep().expect("announcing sweep succeeds");
    assert_eq!(outcome.deaths.len(), 1);
    let notice = &outcome.deaths[0];
    assert_eq!(notice.pet.pet_id, first.pet_id);
    assert_eq!(
        notice.activated_pet.as_ref().map(|pet| pet.pet_id),
        Some(second.pet_id)
    );
    assert_eq!(
        notice.activated_pet.as_ref().map(|pet| pet.name.as_str()),
        Some("Second")
    );
    assert_eq!(
        repository
            .get_active_pet(OWNER, Some(GUILD))
            .unwrap()
            .unwrap()
            .name,
        "Third"
    );
}
