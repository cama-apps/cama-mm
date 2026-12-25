//! Application orchestration for Camagotchi pets.
//!
//! This layer owns time-sensitive workflows, lazy starvation, gacha policy,
//! care events, match hooks, and refund sweeps over the pet repositories.
//! Its methods are synchronous: async callers run them on the blocking pool.

use std::path::{Path, PathBuf};

use cama_db::core_repositories::PlayerRepository;
use cama_db::pet_eating_repository::{
    DurableEatingOutcome, PetEatingRepository, PetEatingRepositoryError,
};
use cama_db::pet_evolution_repository::{PetEvolutionRepository, PetEvolutionRepositoryError};
use cama_db::pet_keepsake_repository::{PetKeepsakeRepository, PetKeepsakeRepositoryError};
use cama_db::pet_repository::{
    ActivatePetOutcome, ActivatePetRequest, AdoptPetRequest, AegisReviveRequest, AnchorGuard,
    BuySuppliesRequest, DeathClaimRequest, FeedPetRequest, HungerTopUpRequest, PetRepository,
    PetRepositoryError, PetRepositoryFailure, SacrificePetRequest, SaltLickRequest,
    TrinketPurchaseRequest, UpgradeEggRequest,
};
use cama_domain::clock::Clock;
use cama_domain::game_date::{GameDateError, game_date_for_timestamp};
use cama_domain::pet::{
    ACCESSORIES, AEGIS_REVIVE_HUNGER, DIG_WORK_CAP_BLOCKS, DIG_WORK_RATE_CONTENT,
    DIG_WORK_RATE_HAPPY, DIG_WORK_RATE_HUNGRY, DIG_WORK_UNITS_PER_BLOCK, EGG_HATCH_SECONDS,
    EvolutionNotice, FEED_CAP_PER_DAY, FOOD_ITEMS, FeedOutcome, GILDED_EGG_PREMIUM,
    GILDED_TIER_WEIGHTS, HatchNotice, MATCH_WIN_HUNGER, MAX_BUY_QTY, MAX_HUNGER, MAX_LIVING_PETS,
    PET_NAME_MAX_LEN, PET_SWITCH_COOLDOWN_SECONDS, PET_SWITCH_COST, PITY_THRESHOLD,
    PITY_TIER_WEIGHTS, Pet, PetDigWork, PetError, PetMood, PetStage, PetStatus, REFUND_MULT_MAX,
    REFUND_MULT_MIN, RENAME_COST, RefundNotice, RefundPayout, SALT_LICK,
    SALT_LICK_DURATION_SECONDS, SPECIES, SUPPLY_STACK_CAP, SpeciesTier, TRINKET_COST,
    TRINKET_DUPE_REFUND, TierWeights, TrinketOutcome, UNHATCHED_SPECIES, adoption_fee, food_cost,
    get_species, sacrifice_tier_weights, species_ids_by_tier,
};
use cama_domain::pet_keepsakes::{AlbumEntry, DiaryEntry, GiftReceipt};
use chrono::{Datelike, NaiveDate};
use thiserror::Error;

use crate::pet_evolution_app::PetEvolutionService;
use crate::pet_keepsake_commands::DIARY_PAGE_SIZE;

pub const VALIDATION_ERROR: &str = "validation_error";
pub const PLAYER_NOT_FOUND: &str = "player_not_found";
pub const INSUFFICIENT_FUNDS: &str = "insufficient_funds";
pub const ALREADY_HAS_PET: &str = "already_has_pet";
pub const NO_PET: &str = "no_pet";
pub const PET_DEAD: &str = "pet_dead";
pub const PET_EGG: &str = "pet_egg";
pub const PET_HATCHED: &str = "pet_hatched";
pub const ALREADY_GILDED: &str = "already_gilded";
pub const PET_FULL: &str = "pet_full";
pub const NO_SUPPLIES: &str = "no_supplies";
pub const FEED_CAP: &str = "feed_cap";
pub const ALREADY_PAMPERED: &str = "already_pampered";
pub const STACK_CAP: &str = "stack_cap";
pub const BRAWL_BUSY: &str = "brawl_busy";
pub const STABLE_FULL: &str = "stable_full";
pub const SWITCH_COOLDOWN: &str = "switch_cooldown";
pub const ADOPTION_SUSPENDED: &str = "adoption_suspended";

const FORBIDDEN_NAME_FRAGMENTS: [&str; 4] = ["@", "http://", "https://", "discord.gg"];
const DAY_SECONDS: i64 = 86_400;
/// The most notices of one kind a sweep hands over at once.
const ANNOUNCEMENT_LIMIT: i64 = 100;
/// How many pets the graveyard and the leaderboard list.
const LISTED_PETS: i64 = 10;

#[derive(Debug, Error)]
pub enum PetApplicationError {
    #[error(transparent)]
    Repository(#[from] PetRepositoryError),
    #[error(transparent)]
    Domain(#[from] PetError),
    #[error(transparent)]
    GameDate(#[from] GameDateError),
    #[error(transparent)]
    Eating(#[from] PetEatingRepositoryError),
    #[error(transparent)]
    Evolution(#[from] PetEvolutionRepositoryError),
    #[error(transparent)]
    Keepsake(#[from] PetKeepsakeRepositoryError),
    #[error("Choose a diary page between 1 and 1000000.")]
    DiaryPageOutOfRange,
    #[error("timestamp is outside chrono's supported date range")]
    TimestampOutOfRange,
}

/// Why a pet request was refused: text for the player and a stable code.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[error("{message}")]
pub struct PetRefusal {
    pub message: String,
    pub code: &'static str,
}

pub type PetResult<T> = Result<T, PetRefusal>;

impl From<PetRefusal> for String {
    fn from(refusal: PetRefusal) -> Self {
        refusal.message
    }
}

impl From<PetApplicationError> for String {
    fn from(error: PetApplicationError) -> Self {
        error.to_string()
    }
}

impl From<PetRepositoryError> for PetRefusal {
    fn from(error: PetRepositoryError) -> Self {
        Self::from_repository(&error, None)
    }
}

impl From<PetApplicationError> for PetRefusal {
    fn from(error: PetApplicationError) -> Self {
        match error {
            PetApplicationError::Repository(error) => error.into(),
            error => Self::new(format!("Pet error: {error}"), VALIDATION_ERROR),
        }
    }
}

impl From<PetError> for PetRefusal {
    fn from(error: PetError) -> Self {
        PetApplicationError::from(error).into()
    }
}

impl From<GameDateError> for PetRefusal {
    fn from(error: GameDateError) -> Self {
        PetApplicationError::from(error).into()
    }
}

/// Entropy/flavor selection port for species, accessories, quirks, and refund
/// copy inputs. Rendering and Discord delivery intentionally stay outside the
/// application service.
pub trait PetRandom {
    /// Choose one id from explicit integer weights.
    fn weighted_id(&mut self, candidates: &[(&str, i64)]) -> String;

    /// Roll a tier, then one of its species uniformly.
    fn tiered_species(&mut self, weights: TierWeights) -> String;

    /// Inclusive integer sampling.
    fn integer(&mut self, minimum: i64, maximum: i64) -> i64;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdoptOutcome {
    pub pet: Pet,
    pub egg_tier: String,
    pub pity_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuyOutcome {
    pub item_id: String,
    pub qty: i64,
    pub total_cost: i64,
    pub new_qty: Option<i64>,
    pub pampered_until: Option<i64>,
    pub pet: Option<Pet>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SacrificePreview {
    pub pet: Pet,
    pub tier: SpeciesTier,
    pub was_adult: bool,
    pub fee: i64,
    pub weights: TierWeights,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SacrificeOutcome {
    pub dead_pet: Pet,
    pub new_pet: Pet,
    pub fee: i64,
    pub tier: SpeciesTier,
    pub was_adult: bool,
}

/// A death to announce, with the pet that took the dead one's place.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeathNotice {
    pub pet: Pet,
    /// What eating the pet paid and cost, when that is how it died.
    pub eating_outcome: Option<DurableEatingOutcome>,
    pub activated_pet: Option<Pet>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepOutcome {
    pub deaths: Vec<DeathNotice>,
    pub hatches: Vec<HatchNotice>,
    pub evolutions: Vec<EvolutionNotice>,
    pub refunds: Vec<RefundNotice>,
}

pub struct PetService<R, C> {
    database_path: PathBuf,
    store: PetRepository,
    evolution: PetEvolutionService,
    random: R,
    clock: C,
    decay_per_day: i64,
}

impl<R, C> PetService<R, C>
where
    R: PetRandom,
    C: Clock,
{
    #[must_use]
    pub fn new(database_path: impl AsRef<Path>, random: R, clock: C, decay_per_day: i64) -> Self {
        let database_path = database_path.as_ref().to_path_buf();
        Self {
            store: PetRepository::new(&database_path),
            evolution: PetEvolutionService::new(&database_path),
            database_path,
            random,
            clock,
            decay_per_day,
        }
    }

    fn dig_work_settlement(&self, pet: &Pet, now: i64) -> Result<(i64, i64), PetError> {
        let settled_at = if let Some(died_at) = pet.died_at {
            now.min(died_at)
        } else {
            now.min(pet.starvation_time(self.decay_per_day)?)
        }
        .max(pet.dig_work_at);
        let accrued =
            pet.dig_work_units_between(pet.dig_work_at, settled_at, self.decay_per_day)?;
        let cap = DIG_WORK_CAP_BLOCKS * DIG_WORK_UNITS_PER_BLOCK;
        Ok(((pet.dig_work_units + accrued).min(cap), settled_at))
    }

    fn dig_work_rate(&self, pet: &Pet, now: i64) -> Result<i64, PetError> {
        if now < pet.hatched_at || pet.is_starved(now, self.decay_per_day)? {
            return Ok(0);
        }
        Ok(match pet.mood(now, self.decay_per_day) {
            PetMood::Happy => DIG_WORK_RATE_HAPPY,
            PetMood::Content => DIG_WORK_RATE_CONTENT,
            PetMood::Hungry => DIG_WORK_RATE_HUNGRY,
            PetMood::Starving => 0,
        })
    }

    fn resolve_hatch(&mut self, pet: Pet, now: i64) -> Result<Pet, PetApplicationError> {
        if pet.species != UNHATCHED_SPECIES || now < pet.hatched_at {
            return Ok(pet);
        }
        let species = if pet.egg_tier == "gilded" {
            self.random.tiered_species(GILDED_TIER_WEIGHTS)
        } else if self.pity_active(pet.discord_id, Some(pet.guild_id))? {
            self.random.tiered_species(PITY_TIER_WEIGHTS)
        } else {
            let choices = SPECIES
                .iter()
                .map(|species| (species.species_id, species.weight))
                .collect::<Vec<_>>();
            self.random.weighted_id(&choices)
        };
        self.store
            .resolve_hatch_species(pet.pet_id, Some(pet.guild_id), &species, now)
            .map_err(Into::into)
    }

    pub fn resolve_starvation(
        &mut self,
        pet: Pet,
        now: i64,
    ) -> Result<Option<Pet>, PetApplicationError> {
        let mut current = Some(self.resolve_hatch(pet, now)?);
        for _ in 0..4 {
            let Some(mut pet) = current else {
                return Ok(None);
            };
            if pet.died_at.is_some() {
                return Ok(None);
            }
            let starvation_at = pet.starvation_time(self.decay_per_day)?;
            pet = self
                .evolution
                .resolve_if_due(pet, now.min(starvation_at.saturating_sub(1)));
            if pet.died_at.is_some() {
                return Ok(None);
            }
            if !pet.is_starved(now, self.decay_per_day)? {
                return Ok(Some(pet));
            }
            let (work_units, work_at) = self.dig_work_settlement(&pet, starvation_at)?;
            let anchor = AnchorGuard {
                expected_last_fed_at: pet.last_fed_at,
                expected_hunger: pet.hunger_at_last_fed,
                expected_dig_work_units: Some(pet.dig_work_units),
                expected_dig_work_at: Some(pet.dig_work_at),
                new_dig_work_units: Some(work_units),
                new_dig_work_at: Some(work_at),
            };
            if get_species(&pet.species).has_aegis && pet.aegis_used == 0 {
                let _revived = self.store.revive_with_aegis(AegisReviveRequest {
                    pet_id: pet.pet_id,
                    guild_id: Some(pet.guild_id),
                    revived_last_fed_at: starvation_at,
                    revive_hunger: AEGIS_REVIVE_HUNGER,
                    anchor,
                })?;
                current = self.store.get_pet_by_id(pet.pet_id, Some(pet.guild_id))?;
                continue;
            }
            // A won claim records its auto-activation durably; the sweep reads
            // it back when the death is announced, possibly in another
            // process.
            if self
                .store
                .claim_death(&DeathClaimRequest {
                    pet_id: pet.pet_id,
                    guild_id: Some(pet.guild_id),
                    died_at: starvation_at,
                    cause: "starvation",
                    anchor,
                })?
                .is_some()
            {
                return Ok(None);
            }
            current = self.store.get_pet_by_id(pet.pet_id, Some(pet.guild_id))?;
        }
        Ok(current.filter(|pet| pet.died_at.is_none()))
    }

    pub fn living_pet(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
        now: i64,
    ) -> Result<Option<Pet>, PetApplicationError> {
        let Some(pet) = self.store.get_active_pet(discord_id, guild_id)? else {
            return Ok(None);
        };
        self.resolve_starvation(pet, now)
    }

    /// Return the passive work offer for one admitted Dig.
    ///
    /// The pet's lifecycle is resolved first, so a ready egg hatches and a
    /// starving pet is revived or claimed dead before Dig can inspect its
    /// work. The offer itself is only a calculation; the Dig commit claims it
    /// and advances `dig_work_units` and `dig_work_at`.
    pub fn preview_dig_work(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
        now: i64,
    ) -> Result<Option<PetDigWork>, PetApplicationError> {
        let Some(pet) = self.living_pet(discord_id, guild_id, now)? else {
            return Ok(None);
        };
        if now < pet.hatched_at {
            return Ok(None);
        }
        let (accrued_units, as_of) = self.dig_work_settlement(&pet, now)?;
        Ok(Some(PetDigWork {
            pet_id: pet.pet_id,
            pet_name: pet.name,
            expected_units: pet.dig_work_units,
            expected_at: pet.dig_work_at,
            accrued_units,
            as_of,
        }))
    }

    pub fn status(&mut self, discord_id: i64, guild_id: Option<i64>) -> PetResult<PetStatus> {
        let now = self.clock.now();
        let pet = self.living_pet(discord_id, guild_id, now)?;
        let supplies = self.store.get_supplies(discord_id, guild_id)?;
        let Some(pet) = pet else {
            return Ok(PetStatus {
                pet: None,
                hunger: 0,
                stage: None,
                mood: None,
                age_seconds: 0,
                supplies: Some(supplies),
                last_dead: self.store.get_latest_dead_pet(discord_id, guild_id)?,
                dig_work_units: 0,
                dig_work_rate: 0,
                evolution_hint: None,
            });
        };
        let (work_units, _) = self.dig_work_settlement(&pet, now)?;
        Ok(PetStatus {
            hunger: pet.current_hunger(now, self.decay_per_day),
            stage: Some(pet.stage(now)),
            mood: Some(pet.mood(now, self.decay_per_day)),
            age_seconds: pet.age_seconds(now),
            supplies: Some(supplies),
            last_dead: None,
            dig_work_units: work_units,
            dig_work_rate: self.dig_work_rate(&pet, now)?,
            evolution_hint: self.evolution.hint_for(&pet),
            pet: Some(pet),
        })
    }

    pub fn adopt(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
        name: &str,
        egg_tier: &str,
    ) -> PetResult<AdoptOutcome> {
        let name = valid_name(name)?;
        if !matches!(egg_tier, "standard" | "gilded") {
            return Err(PetRefusal::new("Unknown egg tier.", VALIDATION_ERROR));
        }
        let registered = PlayerRepository::new(&self.database_path)
            .exists(discord_id, guild_id)
            .unwrap_or(false);
        if !registered {
            return Err(PetRefusal::new(
                "Register with the league before adopting a pet.",
                PLAYER_NOT_FOUND,
            ));
        }
        let now = self.clock.now();
        let _active = self.living_pet(discord_id, guild_id, now)?;
        let prior_deaths = self.store.count_dead_pets(discord_id, guild_id)?;
        let mut fee = adoption_fee(prior_deaths);
        let pity_active = egg_tier == "standard" && self.pity_active(discord_id, guild_id)?;
        if egg_tier == "gilded" {
            fee += GILDED_EGG_PREMIUM;
        }
        let pet = self.store.adopt_pet(&AdoptPetRequest {
            discord_id,
            guild_id,
            name,
            egg_tier,
            fee,
            now,
            hatch_seconds: EGG_HATCH_SECONDS,
        })?;
        Ok(AdoptOutcome {
            pet,
            egg_tier: egg_tier.to_owned(),
            pity_active,
        })
    }

    pub fn next_adoption_fee(&self, discord_id: i64, guild_id: Option<i64>) -> i64 {
        adoption_fee(
            self.store
                .count_dead_pets(discord_id, guild_id)
                .unwrap_or_default(),
        )
    }

    pub fn balance(&self, discord_id: i64, guild_id: Option<i64>) -> Option<i64> {
        PlayerRepository::new(&self.database_path)
            .get_by_id(discord_id, guild_id)
            .ok()
            .flatten()
            .map(|player| player.jopacoin_balance)
    }

    pub fn stable(&self, discord_id: i64, guild_id: Option<i64>) -> PetResult<Vec<Pet>> {
        Ok(self.store.list_living_pets(discord_id, guild_id)?)
    }

    pub fn graveyard(&self, discord_id: i64, guild_id: Option<i64>) -> Vec<Pet> {
        self.store
            .get_graveyard(discord_id, guild_id, LISTED_PETS)
            .unwrap_or_default()
    }

    pub fn leaderboard(&self, guild_id: Option<i64>) -> Vec<Pet> {
        self.store
            .get_oldest_living(guild_id, LISTED_PETS)
            .unwrap_or_default()
    }

    pub fn rename(&mut self, discord_id: i64, guild_id: Option<i64>, name: &str) -> PetResult<Pet> {
        let name = valid_name(name)?;
        let pet = self
            .living_pet(discord_id, guild_id, self.clock.now())
            .unwrap_or_default()
            .ok_or_else(PetRefusal::no_living_pet)?;
        self.store
            .rename_pet(pet.pet_id, discord_id, guild_id, name, RENAME_COST)
            .map_err(|error| PetRefusal::from_repository(&error, Some(RENAME_COST)))?;
        self.store
            .get_pet_by_id(pet.pet_id, guild_id)?
            .ok_or_else(PetRefusal::no_living_pet)
    }

    pub fn activate(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
        pet_id: i64,
    ) -> PetResult<ActivatePetOutcome> {
        let now = self.clock.now();
        self.living_pet(discord_id, guild_id, now)?;
        self.store
            .activate_pet_atomic(ActivatePetRequest {
                discord_id,
                guild_id,
                pet_id,
                cost: PET_SWITCH_COST,
                cooldown_seconds: PET_SWITCH_COOLDOWN_SECONDS,
                now,
            })
            .map_err(|error| PetRefusal::from_repository(&error, Some(PET_SWITCH_COST)))
    }

    pub fn upgrade(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
        pet_id: i64,
    ) -> PetResult<Pet> {
        let now = self.clock.now();
        self.living_pet(discord_id, guild_id, now)?;
        let name = self
            .store
            .list_living_pets(discord_id, guild_id)?
            .into_iter()
            .find(|pet| pet.pet_id == pet_id)
            .map(|pet| pet.name)
            .ok_or(PetRepositoryError::Rejected(PetRepositoryFailure::NotOwned))?;
        self.store
            .upgrade_egg(&UpgradeEggRequest {
                discord_id,
                guild_id,
                pet_id,
                name: &name,
                premium: GILDED_EGG_PREMIUM,
                now,
            })
            .map_err(|error| PetRefusal::from_repository(&error, Some(GILDED_EGG_PREMIUM)))
    }

    pub fn pity_active(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
    ) -> Result<bool, PetApplicationError> {
        let recent = self
            .store
            .recent_dead_species(discord_id, guild_id, PITY_THRESHOLD)?;
        Ok(
            i64::try_from(recent.len()).unwrap_or(i64::MAX) >= PITY_THRESHOLD
                && recent
                    .iter()
                    .all(|species| get_species(species).tier == SpeciesTier::Common),
        )
    }

    /// Return the exact altar offer before Discord asks for confirmation.
    pub fn sacrifice_preview(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
    ) -> PetResult<SacrificePreview> {
        let now = self.clock.now();
        let Some(pet) = self.living_pet(discord_id, guild_id, now)? else {
            return Err(PetRefusal::new(
                "You have no living pet to sacrifice.",
                NO_PET,
            ));
        };
        if now < pet.hatched_at {
            return Err(PetRefusal::new(
                "You can't sacrifice a mystery. Let it hatch first.",
                PET_EGG,
            ));
        }
        let tier = get_species(&pet.species).tier;
        let was_adult = pet.stage(now) == PetStage::Adult;
        let fee = adoption_fee(
            self.store
                .count_dead_pets(discord_id, guild_id)?
                .saturating_add(1),
        );
        Ok(SacrificePreview {
            pet,
            tier,
            was_adult,
            fee,
            weights: sacrifice_tier_weights(tier, was_adult),
        })
    }

    /// Give the current cama to the altar and create its rebirth egg. One
    /// retry mirrors the feed path when a concurrent anchor update wins.
    pub fn sacrifice(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
        name: &str,
    ) -> PetResult<SacrificeOutcome> {
        let name = valid_name(name)?;
        for _ in 0..2 {
            let preview = self.sacrifice_preview(discord_id, guild_id)?;
            let now = self.clock.now();
            let species = self.random.tiered_species(preview.weights);
            match self.store.sacrifice_and_adopt_atomic(&SacrificePetRequest {
                discord_id,
                guild_id,
                old_pet_id: preview.pet.pet_id,
                expected_last_fed_at: preview.pet.last_fed_at,
                expected_hunger: preview.pet.hunger_at_last_fed,
                name,
                species: &species,
                fee: preview.fee,
                now,
                hatch_seconds: EGG_HATCH_SECONDS,
            }) {
                Ok(outcome) => {
                    return Ok(SacrificeOutcome {
                        dead_pet: outcome.dead_pet,
                        new_pet: outcome.new_pet,
                        fee: preview.fee,
                        tier: preview.tier,
                        was_adult: preview.was_adult,
                    });
                }
                Err(error) if error.failure() == Some(PetRepositoryFailure::StalePet) => {}
                Err(error) => {
                    return Err(PetRefusal::from_repository(&error, Some(preview.fee)));
                }
            }
        }
        Err(PetRefusal::new(
            "Your pet's state changed mid-ritual — try again.",
            VALIDATION_ERROR,
        ))
    }

    pub fn buy(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
        item_id: &str,
        quantity: i64,
    ) -> PetResult<BuyOutcome> {
        if item_id == SALT_LICK.item_id {
            return self.buy_salt_lick(discord_id, guild_id, quantity);
        }
        let Some(item) = FOOD_ITEMS.iter().find(|item| item.item_id == item_id) else {
            return Err(PetRefusal::new("Unknown item.", VALIDATION_ERROR));
        };
        if !(1..=MAX_BUY_QTY).contains(&quantity) {
            return Err(PetRefusal::new(
                format!("Quantity must be between 1 and {MAX_BUY_QTY}."),
                VALIDATION_ERROR,
            ));
        }
        let now = self.clock.now();
        let pet = self.living_pet(discord_id, guild_id, now)?;
        let species_id = pet
            .as_ref()
            .filter(|pet| now >= pet.hatched_at)
            .map_or("", |pet| pet.species.as_str());
        let total_cost = food_cost(species_id, item.item_id)?
            .checked_mul(quantity)
            .ok_or_else(|| PetRefusal::new("Pet shop total is too large.", VALIDATION_ERROR))?;
        let new_quantity = self
            .store
            .buy_supplies(&BuySuppliesRequest {
                discord_id,
                guild_id,
                item_id,
                qty: quantity,
                total_cost,
                now,
                stack_cap: SUPPLY_STACK_CAP,
            })
            .map_err(|error| PetRefusal::from_repository(&error, Some(total_cost)))?;
        Ok(BuyOutcome {
            item_id: item_id.to_owned(),
            qty: quantity,
            total_cost,
            new_qty: Some(new_quantity),
            pampered_until: None,
            pet: None,
        })
    }

    fn buy_salt_lick(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
        quantity: i64,
    ) -> PetResult<BuyOutcome> {
        if quantity != 1 {
            return Err(PetRefusal::new(
                "Salt licks are applied immediately — buy one at a time.",
                VALIDATION_ERROR,
            ));
        }
        let now = self.clock.now();
        let Some(pet) = self.living_pet(discord_id, guild_id, now)? else {
            return Err(PetRefusal::no_living_pet());
        };
        if now < pet.hatched_at {
            return Err(PetRefusal::new(
                "It's still an egg. Eggs are beyond flattery.",
                PET_EGG,
            ));
        }
        let species = get_species(&pet.species);
        let duration = SALT_LICK_DURATION_SECONDS * species.salt_lick_pct / 100;
        let cost = food_cost(&pet.species, SALT_LICK.item_id)?;
        let (work_units, work_at) = self.dig_work_settlement(&pet, now)?;
        let fresh = self.store.use_salt_lick(&SaltLickRequest {
            pet_id: pet.pet_id,
            discord_id,
            guild_id: Some(pet.guild_id),
            cost,
            now,
            pampered_until: now + duration,
            week_key: &week_key_for_timestamp(now)?,
            anchor: Some(AnchorGuard {
                expected_last_fed_at: pet.last_fed_at,
                expected_hunger: pet.hunger_at_last_fed,
                expected_dig_work_units: Some(pet.dig_work_units),
                expected_dig_work_at: Some(pet.dig_work_at),
                new_dig_work_units: Some(work_units),
                new_dig_work_at: Some(work_at),
            }),
        })?;
        let source_key = format!("pet-care:{}:salt:{now}", fresh.pet_id);
        self.evolution
            .record_care(discord_id, guild_id, &source_key, now);
        Ok(BuyOutcome {
            item_id: SALT_LICK.item_id.to_owned(),
            qty: 1,
            total_cost: cost,
            new_qty: None,
            pampered_until: fresh.pampered_until,
            pet: Some(fresh),
        })
    }

    pub fn feed(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
        item_id: &str,
    ) -> PetResult<FeedOutcome> {
        let Some(item) = FOOD_ITEMS.iter().find(|item| item.item_id == item_id) else {
            return Err(PetRefusal::new("Unknown food.", VALIDATION_ERROR));
        };
        // A second attempt covers a concurrent change to the pet.
        for _ in 0..2 {
            let now = self.clock.now();
            let Some(pet) = self.living_pet(discord_id, guild_id, now)? else {
                return Err(PetRefusal::no_living_pet());
            };
            if now < pet.hatched_at {
                return Err(PetRefusal::new(
                    "It's still an egg. It absorbs patience, not tangos.",
                    PET_EGG,
                ));
            }
            let current_hunger = pet.current_hunger(now, self.decay_per_day);
            if current_hunger >= MAX_HUNGER {
                return Err(PetRefusal::new(
                    format!("{} is completely full.", pet.name),
                    PET_FULL,
                ));
            }
            let species = get_species(&pet.species);
            let spat = species.spit_one_in > 0 && self.random.integer(1, species.spit_one_in) == 1;
            let new_hunger = if spat {
                pet.hunger_at_last_fed
            } else {
                pet.restored_hunger(now, self.decay_per_day, item.restore)
            };
            let (work_units, work_at) = self.dig_work_settlement(&pet, now)?;
            let feed_date = game_date_for_timestamp(now as f64)?;
            let week_key = week_key_for_timestamp(now)?;
            let consumed_jc = food_cost(&pet.species, item_id)?;
            let request = FeedPetRequest {
                pet_id: pet.pet_id,
                discord_id,
                guild_id: Some(pet.guild_id),
                item_id,
                anchor: AnchorGuard {
                    expected_last_fed_at: pet.last_fed_at,
                    expected_hunger: pet.hunger_at_last_fed,
                    expected_dig_work_units: Some(pet.dig_work_units),
                    expected_dig_work_at: Some(pet.dig_work_at),
                    new_dig_work_units: Some(work_units),
                    new_dig_work_at: Some(work_at),
                },
                new_last_fed_at: now,
                new_hunger,
                feed_date: &feed_date,
                feed_cap: FEED_CAP_PER_DAY,
                week_key: &week_key,
                consumed_jc,
                spat,
            };
            let fresh = match self.store.feed_pet(&request) {
                Ok(pet) => pet,
                Err(error) if error.failure() == Some(PetRepositoryFailure::StalePet) => continue,
                Err(error) => return Err(error.into()),
            };
            let supplies = self.store.get_supplies(discord_id, guild_id)?;
            let source_key = format!(
                "pet-care:{}:{}:{}",
                fresh.pet_id, fresh.last_fed_at, fresh.feeds_today
            );
            self.evolution
                .record_care(discord_id, guild_id, &source_key, now);
            return Ok(FeedOutcome {
                new_hunger: fresh.current_hunger(now, self.decay_per_day),
                remaining_qty: supplies.get(item_id).copied().unwrap_or(0),
                feeds_left_today: (FEED_CAP_PER_DAY - fresh.feeds_today).max(0),
                pet: fresh,
                item_id: item_id.to_owned(),
                old_hunger: current_hunger,
                spat,
            });
        }
        Err(PetRefusal::new(
            "Your pet was busy — try again.",
            VALIDATION_ERROR,
        ))
    }

    pub fn roll_trinket(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
    ) -> PetResult<TrinketOutcome> {
        let now = self.clock.now();
        let Some(pet) = self.living_pet(discord_id, guild_id, now)? else {
            return Err(PetRefusal::new(
                "Trinkets are gifts — you need a living pet first.",
                NO_PET,
            ));
        };
        if now < pet.hatched_at {
            return Err(PetRefusal::new(
                "It's still an egg. Eggs have no fashion sense.",
                PET_EGG,
            ));
        }
        let candidates = ACCESSORIES
            .iter()
            .map(|accessory| (accessory.accessory_id, accessory.weight))
            .collect::<Vec<_>>();
        let accessory_id = self.random.weighted_id(&candidates);
        let outcome = self
            .store
            .buy_trinket_atomic(&TrinketPurchaseRequest {
                pet_id: pet.pet_id,
                discord_id,
                guild_id,
                accessory_id: &accessory_id,
                cost: TRINKET_COST,
                refund: TRINKET_DUPE_REFUND,
                now,
            })
            .map_err(|error| PetRefusal::from_repository(&error, Some(TRINKET_COST)))?;
        Ok(TrinketOutcome {
            accessory_id,
            duplicate: outcome.duplicate,
            net_cost: outcome.net_cost,
            owned_count: outcome.owned_count,
        })
    }

    pub fn wear_trinket(
        &mut self,
        discord_id: i64,
        guild_id: Option<i64>,
        accessory_id: &str,
    ) -> PetResult<String> {
        if !ACCESSORIES
            .iter()
            .any(|accessory| accessory.accessory_id == accessory_id)
        {
            return Err(PetRefusal::new("Unknown trinket.", VALIDATION_ERROR));
        }
        let now = self.clock.now();
        let Some(pet) = self.living_pet(discord_id, guild_id, now)? else {
            return Err(PetRefusal::no_living_pet());
        };
        self.store
            .equip_accessory(pet.pet_id, discord_id, guild_id, Some(accessory_id))?;
        Ok(accessory_id.to_owned())
    }

    pub fn owned_trinkets(&self, discord_id: i64, guild_id: Option<i64>) -> Vec<String> {
        self.store
            .get_accessories(discord_id, guild_id)
            .unwrap_or_default()
    }

    /// Hand over a keepsake if one is due. Call this after [`Self::status`]
    /// has settled hatching, evolution, and starvation; the repository checks
    /// eligibility again under the lock that claims the gift.
    pub fn keepsake_check_in(
        &mut self,
        owner: i64,
        guild: i64,
    ) -> Result<Option<GiftReceipt>, PetApplicationError> {
        let roll = self.random.integer(0, i64::from(u32::MAX)) as u64;
        Ok(PetKeepsakeRepository::new(&self.database_path).check_in(
            owner,
            guild,
            self.clock.now(),
            self.decay_per_day,
            roll,
        )?)
    }

    pub fn keepsake_album(
        &self,
        owner: i64,
        guild: i64,
    ) -> Result<Vec<AlbumEntry>, PetApplicationError> {
        Ok(PetKeepsakeRepository::new(&self.database_path).album(owner, guild)?)
    }

    /// One page of the diary, plus one entry when another page follows.
    pub fn keepsake_diary(
        &self,
        owner: i64,
        guild: i64,
        page: i64,
    ) -> Result<Vec<DiaryEntry>, PetApplicationError> {
        if !(1..=1_000_000).contains(&page) {
            return Err(PetApplicationError::DiaryPageOutOfRange);
        }
        Ok(PetKeepsakeRepository::new(&self.database_path).diary(
            owner,
            guild,
            self.clock.now(),
            DIARY_PAGE_SIZE + 1,
            (page - 1) * DIARY_PAGE_SIZE,
        )?)
    }

    pub fn on_match_win(&mut self, winner_ids: &[i64], guild_id: Option<i64>) -> Vec<(Pet, i64)> {
        let Ok(pets) = self.store.get_active_pets_for(winner_ids, guild_id) else {
            return Vec::new();
        };
        let now = self.clock.now();
        let mut results = Vec::new();
        for pet in pets {
            let Ok(Some(living)) = self.resolve_starvation(pet, now) else {
                continue;
            };
            if now < living.hatched_at {
                continue;
            }
            let amount = MATCH_WIN_HUNGER + get_species(&living.species).match_feed_bonus;
            let current = living.current_hunger(now, self.decay_per_day);
            let new_hunger = (current + amount).min(MAX_HUNGER);
            let applied_amount = new_hunger - current;
            let Ok((work_units, work_at)) = self.dig_work_settlement(&living, now) else {
                continue;
            };
            let request = HungerTopUpRequest {
                pet_id: living.pet_id,
                guild_id: Some(living.guild_id),
                anchor: AnchorGuard {
                    expected_last_fed_at: living.last_fed_at,
                    expected_hunger: living.hunger_at_last_fed,
                    expected_dig_work_units: Some(living.dig_work_units),
                    expected_dig_work_at: Some(living.dig_work_at),
                    new_dig_work_units: Some(work_units),
                    new_dig_work_at: Some(work_at),
                },
                new_last_fed_at: now,
                new_hunger,
            };
            if self.store.apply_hunger_top_up(request).unwrap_or(false) {
                let mut fresh = living;
                fresh.last_fed_at = now;
                fresh.hunger_at_last_fed = new_hunger;
                fresh.dig_work_units = work_units;
                fresh.dig_work_at = work_at;
                results.push((fresh, applied_amount));
            }
        }
        results
    }

    /// Settle every lapsed pet and unpaid refund week, then return all that
    /// Discord has not been told about.
    pub fn sweep(&mut self) -> Result<SweepOutcome, PetApplicationError> {
        let now = self.clock.now();
        for pet in self.evolution.find_due(now) {
            let _resolved = self.resolve_starvation(pet, now)?;
        }
        let max_decay_pct = SPECIES
            .iter()
            .map(|species| species.decay_pct)
            .max()
            .unwrap_or(100);
        for pet in self
            .store
            .find_starvation_candidates(now, self.decay_per_day, max_decay_pct)?
        {
            let _resolved = self.resolve_starvation(pet, now)?;
        }
        let mut deaths = Vec::new();
        for pet in self.store.get_unannounced_deaths(ANNOUNCEMENT_LIMIT)? {
            // Prefer the activation `claim_death` recorded durably at claim
            // time; the current-active fallback only covers deaths without a
            // recorded claim outcome (legacy rows, non-starvation causes).
            let activated_pet = match self
                .store
                .get_death_activation(pet.pet_id, Some(pet.guild_id))?
            {
                Some(claim) => claim.activated_pet,
                None => self
                    .store
                    .get_active_pet(pet.discord_id, Some(pet.guild_id))?,
            };
            let eating_outcome = if pet.death_cause.as_deref() == Some("eaten") {
                PetEatingRepository::new(&self.database_path)
                    .get_eating_outcome(pet.pet_id, Some(pet.guild_id))?
            } else {
                None
            };
            deaths.push(DeathNotice {
                pet,
                eating_outcome,
                activated_pet,
            });
        }
        let mut hatches = Vec::new();
        for pet in self
            .store
            .find_unannounced_hatches(now, ANNOUNCEMENT_LIMIT)?
        {
            hatches.push(HatchNotice {
                pet: self.resolve_hatch(pet, now)?,
            });
        }
        let evolutions = self.evolution.unannounced(ANNOUNCEMENT_LIMIT);
        let refunds = self.sweep_refunds(now)?;
        Ok(SweepOutcome {
            deaths,
            hatches,
            evolutions,
            refunds,
        })
    }

    pub fn mark_death_announced(&self, pet: &Pet) -> Result<(), PetApplicationError> {
        self.store
            .mark_death_announced(pet.pet_id, Some(pet.guild_id), self.clock.now())?;
        Ok(())
    }

    pub fn mark_hatch_announced(&self, pet: &Pet) -> Result<(), PetApplicationError> {
        self.store
            .mark_hatch_announced(pet.pet_id, Some(pet.guild_id), self.clock.now())?;
        Ok(())
    }

    pub fn mark_evolution_announced(&self, pet: &Pet) -> Result<(), PetApplicationError> {
        PetEvolutionRepository::new(&self.database_path).mark_announced(
            pet.pet_id,
            Some(pet.guild_id),
            self.clock.now(),
        )?;
        Ok(())
    }

    pub fn mark_refund_announced(&self, notice: &RefundNotice) -> Result<(), PetApplicationError> {
        self.store.mark_refund_announced(
            Some(notice.guild_id),
            &notice.week_key,
            self.clock.now(),
        )?;
        Ok(())
    }

    fn sweep_refunds(&mut self, now: i64) -> Result<Vec<RefundNotice>, PetApplicationError> {
        let week_keys = [
            week_key_for_timestamp(now - 14 * DAY_SECONDS)?,
            week_key_for_timestamp(now - 7 * DAY_SECONDS)?,
        ];
        for guild_id in self.store.list_pet_guild_ids()? {
            for week_key in &week_keys {
                // One bad/short guild window cannot drop the global sweep.
                let _ignored = self.pay_guild_refunds(guild_id, week_key, now);
            }
        }
        self.store
            .get_unannounced_refunds(ANNOUNCEMENT_LIMIT)
            .map_err(Into::into)
    }

    fn pay_guild_refunds(
        &mut self,
        guild_id: i64,
        week_key: &str,
        now: i64,
    ) -> Result<Option<RefundNotice>, PetApplicationError> {
        if self.store.is_refund_window_paid(Some(guild_id), week_key)? {
            return Ok(None);
        }
        let care = self.store.list_week_care(Some(guild_id), week_key)?;
        let mut payouts = Vec::new();
        for pet in care {
            let consumed = pet.consumed_in_week(week_key);
            if consumed <= 0 {
                continue;
            }
            let multiplier = self.random.integer(REFUND_MULT_MIN, REFUND_MULT_MAX)
                + get_species(&pet.species).refund_bonus_pp;
            payouts.push(RefundPayout {
                discord_id: pet.discord_id,
                consumed_jc: consumed,
                multiplier_pct: multiplier,
                amount: consumed * multiplier / 100,
            });
        }
        let total = payouts.iter().map(|payout| payout.amount).sum::<i64>();
        let fund = self.store.get_refund_pool_balance(Some(guild_id))?;
        let scaled_down = total > fund;
        if scaled_down && total > 0 {
            for payout in &mut payouts {
                payout.amount = payout.amount * fund / total;
            }
            payouts.retain(|payout| payout.amount > 0);
            if payouts.is_empty() {
                return Ok(None);
            }
        }
        let notice = RefundNotice {
            guild_id,
            week_key: week_key.to_owned(),
            total_paid: payouts.iter().map(|payout| payout.amount).sum(),
            payouts,
            scaled_down,
        };
        let transfer = notice
            .payouts
            .iter()
            .map(|payout| (payout.discord_id, payout.amount))
            .collect::<Vec<_>>();
        let paid = self.store.pay_refunds_atomic(
            Some(guild_id),
            week_key,
            &transfer,
            now,
            (!notice.payouts.is_empty()).then_some(&notice),
        )?;
        if paid && !notice.payouts.is_empty() {
            Ok(Some(notice))
        } else {
            Ok(None)
        }
    }
}

pub fn week_key_for_timestamp(timestamp: i64) -> Result<String, PetApplicationError> {
    let game_date = game_date_for_timestamp(timestamp as f64)?;
    let date = NaiveDate::parse_from_str(&game_date, "%Y-%m-%d")
        .map_err(|_| PetApplicationError::TimestampOutOfRange)?;
    let week = date.iso_week();
    Ok(format!("{}-W{:02}", week.year(), week.week()))
}

/// The trimmed name, when it is fit to show in Discord.
fn valid_name(name: &str) -> PetResult<&str> {
    let name = name.trim();
    let length = name.chars().count();
    let lowered = name.to_lowercase();
    let problem = if !(1..=usize::try_from(PET_NAME_MAX_LEN).unwrap_or(32)).contains(&length) {
        format!("Name must be 1-{PET_NAME_MAX_LEN} characters.")
    } else if name.chars().any(char::is_control) {
        "Name contains unprintable characters.".to_owned()
    } else if FORBIDDEN_NAME_FRAGMENTS
        .iter()
        .any(|fragment| lowered.contains(fragment))
    {
        "No mentions or links in pet names.".to_owned()
    } else {
        return Ok(name);
    };
    Err(PetRefusal::new(problem, VALIDATION_ERROR))
}

impl PetRefusal {
    #[must_use]
    pub fn new(message: impl Into<String>, code: &'static str) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }

    fn no_living_pet() -> Self {
        Self::new("You have no living pet.", NO_PET)
    }

    /// `price` is the cost to name when the player can't afford the request.
    fn from_repository(error: &PetRepositoryError, price: Option<i64>) -> Self {
        let Some(failure) = error.failure() else {
            return Self::new(format!("Pet error: {error}"), VALIDATION_ERROR);
        };
        let (message, code) = match failure {
            PetRepositoryFailure::InsufficientFunds => (
                price.map_or_else(
                    || "Not enough jopacoin.".to_owned(),
                    |price| format!("Not enough jopacoin (need {price})."),
                ),
                INSUFFICIENT_FUNDS,
            ),
            PetRepositoryFailure::AlreadyHasPet => (
                "You already have a pet. One cama per household.".to_owned(),
                ALREADY_HAS_PET,
            ),
            PetRepositoryFailure::NoPet => return Self::no_living_pet(),
            PetRepositoryFailure::PetDead => ("Your pet has passed away.".to_owned(), PET_DEAD),
            PetRepositoryFailure::PetHatched => (
                "Only an unhatched egg can be upgraded.".to_owned(),
                PET_HATCHED,
            ),
            PetRepositoryFailure::AlreadyGilded => {
                ("Your egg is already gilded.".to_owned(), ALREADY_GILDED)
            }
            PetRepositoryFailure::NoSupplies => (
                "You're out of that food. Visit /pet shop.".to_owned(),
                NO_SUPPLIES,
            ),
            PetRepositoryFailure::FeedCap => (
                "Your pet has eaten enough today (4 feeds per day).".to_owned(),
                FEED_CAP,
            ),
            PetRepositoryFailure::AlreadyPampered => (
                "Your pet is already thoroughly pampered.".to_owned(),
                ALREADY_PAMPERED,
            ),
            PetRepositoryFailure::StackCap => {
                ("You can't hoard more of that item.".to_owned(), STACK_CAP)
            }
            PetRepositoryFailure::NotOwned => (
                "You don't own that trinket (roll one with `/pet trinket`).".to_owned(),
                VALIDATION_ERROR,
            ),
            PetRepositoryFailure::InBrawl => (
                "Your cama has an open brawl—settle that first.".to_owned(),
                BRAWL_BUSY,
            ),
            PetRepositoryFailure::StableFull => (
                format!("Your stable is full ({MAX_LIVING_PETS} living pets)."),
                STABLE_FULL,
            ),
            PetRepositoryFailure::AdoptionSuspended { until } => (
                format!(
                    "🚨 ASPCA adoption privileges suspended. The adoption desk has your photo under ‘DO NOT HAND THIS PERSON A CAMA’. You may apply again <t:{until}:R> (<t:{until}:f>). Review your case file with `/pet aspca`."
                ),
                ADOPTION_SUSPENDED,
            ),
            PetRepositoryFailure::SwitchCooldown => (
                "You can only activate a different pet once every 24 hours.".to_owned(),
                SWITCH_COOLDOWN,
            ),
            PetRepositoryFailure::AlreadyActive => {
                ("That pet is already active.".to_owned(), VALIDATION_ERROR)
            }
            PetRepositoryFailure::SwitchRequiresMultiplePets => (
                "You need another living pet before you can switch.".to_owned(),
                VALIDATION_ERROR,
            ),
            PetRepositoryFailure::StalePet
            | PetRepositoryFailure::EggNotReady
            | PetRepositoryFailure::FundShort => {
                (format!("Pet error: {failure}"), VALIDATION_ERROR)
            }
        };
        Self::new(message, code)
    }
}

/// A tiny deterministic adapter useful to runtimes that provide their own
/// entropy seed. Production wiring may replace this through [`PetRandom`].
#[derive(Clone, Debug)]
pub struct SeededPetRandom {
    state: u64,
}

impl SeededPetRandom {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next(&mut self) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.state
    }
}

impl PetRandom for SeededPetRandom {
    fn weighted_id(&mut self, candidates: &[(&str, i64)]) -> String {
        let total = candidates
            .iter()
            .map(|(_, weight)| (*weight).max(0) as u64)
            .sum::<u64>();
        if total == 0 {
            return candidates
                .first()
                .map_or_else(String::new, |(id, _)| (*id).to_owned());
        }
        let mut roll = self.next() % total;
        for (id, weight) in candidates {
            let weight = (*weight).max(0) as u64;
            if roll < weight {
                return (*id).to_owned();
            }
            roll -= weight;
        }
        candidates
            .last()
            .map_or_else(String::new, |(id, _)| (*id).to_owned())
    }

    fn tiered_species(&mut self, weights: TierWeights) -> String {
        let tiers = [
            ("common", weights.common),
            ("uncommon", weights.uncommon),
            ("rare", weights.rare),
            ("legendary", weights.legendary),
        ];
        let tier = match self.weighted_id(&tiers).as_str() {
            "uncommon" => SpeciesTier::Uncommon,
            "rare" => SpeciesTier::Rare,
            "legendary" => SpeciesTier::Legendary,
            _ => SpeciesTier::Common,
        };
        let species = species_ids_by_tier(tier);
        let index = if species.is_empty() {
            0
        } else {
            (self.next() as usize) % species.len()
        };
        species
            .get(index)
            .copied()
            .unwrap_or(UNHATCHED_SPECIES)
            .to_owned()
    }

    fn integer(&mut self, minimum: i64, maximum: i64) -> i64 {
        if maximum <= minimum {
            return minimum;
        }
        let width = u64::try_from(maximum - minimum + 1).unwrap_or(u64::MAX);
        minimum + i64::try_from(self.next() % width).unwrap_or(0)
    }
}

#[cfg(test)]
#[path = "pet/tests.rs"]
mod tests;
