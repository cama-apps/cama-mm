//! Application integration for Camagotchi upbringing and adult evolution:
//! activity recording, lazy evolution resolution, and announcement/collection
//! orchestration over the pure rules in `cama-domain`.

use std::path::Path;

use cama_db::pet_evolution_repository::PetEvolutionRepository;
use cama_db::pet_repository::{PetRepository, PetRepositoryError};
use cama_domain::pet::{EvolutionNotice, Pet};
use cama_domain::pet_evolution::{PetActivity, PetCalling, hint_key_for_scores, resolve_evolution};

/// How many due evolutions one sweep settles.
const DUE_LIMIT: i64 = 100;

/// Upbringing and evolution of the pets in one database.
///
/// Apart from the collection view, nothing here fails the action it belongs
/// to: when the database refuses, the hint, notice or activity point is lost
/// or, for an evolution, tried again later.
pub struct PetEvolutionService {
    evolution: PetEvolutionRepository,
    pets: PetRepository,
}

impl PetEvolutionService {
    #[must_use]
    pub fn new(database_path: impl AsRef<Path>) -> Self {
        Self {
            evolution: PetEvolutionRepository::new(&database_path),
            pets: PetRepository::new(&database_path),
        }
    }

    pub fn record_care(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
        source_key: &str,
        occurred_at: i64,
    ) {
        let _points = self.evolution.record_activity(
            discord_id,
            guild_id,
            PetActivity::PetCared,
            source_key,
            occurred_at,
        );
    }

    /// The upbringing hint for a pet that has not evolved yet.
    pub fn hint_for(&self, pet: &Pet) -> Option<String> {
        if pet.evolved_at.is_some() || pet.evolution_due_at.is_none() {
            return None;
        }
        let scores = self
            .evolution
            .get_scores(pet.pet_id, Some(pet.guild_id))
            .ok()?;
        hint_key_for_scores(&scores)
    }

    /// Evolve a pet that outlived its upbringing.
    pub fn resolve_if_due(&self, pet: Pet, alive_through: i64) -> Pet {
        let Some(due_at) = pet.evolution_due_at else {
            return pet;
        };
        if pet.evolved_at.is_some() || due_at > alive_through {
            return pet;
        }
        let claim =
            self.evolution
                .claim_evolution(pet.pet_id, Some(pet.guild_id), due_at, |scores| {
                    resolve_evolution(scores, pet.pet_id)
                });
        if claim.is_err() {
            return pet;
        }
        self.pets
            .get_pet_by_id(pet.pet_id, Some(pet.guild_id))
            .ok()
            .flatten()
            .unwrap_or(pet)
    }

    pub fn find_due(&self, now: i64) -> Vec<Pet> {
        self.evolution
            .find_due_refs(now, DUE_LIMIT)
            .ok()
            .and_then(|refs| self.load(&refs).ok())
            .unwrap_or_default()
    }

    pub fn unannounced(&self, limit: i64) -> Vec<EvolutionNotice> {
        self.evolution
            .find_unannounced_refs(limit)
            .ok()
            .and_then(|refs| self.load(&refs).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|pet| EvolutionNotice { pet })
            .collect()
    }

    /// The callings this player has raised, and how many there are.
    pub fn callingdex(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
    ) -> Result<(Vec<PetCalling>, usize), String> {
        let raised = self
            .evolution
            .callings_raised(discord_id, guild_id)
            .map_err(|error| error.to_string())?
            .iter()
            .map(|value| {
                PetCalling::parse(value).ok_or_else(|| format!("unknown calling: {value}"))
            })
            .collect::<Result<_, _>>()?;
        Ok((raised, PetCalling::ALL.len()))
    }

    fn load(&self, refs: &[(i64, i64)]) -> Result<Vec<Pet>, PetRepositoryError> {
        refs.iter()
            .filter_map(|(pet_id, guild_id)| {
                self.pets
                    .get_pet_by_id(*pet_id, Some(*guild_id))
                    .transpose()
            })
            .collect()
    }
}
