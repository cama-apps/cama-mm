//! Eating an adult pet: who qualifies, what the meal pays and what it costs.

use cama_db::pet_eating_repository::{
    EatAdultPetOutcome, EatAdultPetRequest, PetEatingFailure, PetEatingRepository,
    PetEatingRepositoryError,
};
use cama_db::profit_deductions::ProfitDeductionPolicy;
use cama_domain::pet::{
    PET_EAT_PENALTY_GAMES_MAX, PET_EAT_PENALTY_GAMES_MIN, PET_EAT_REWARD_MAX, PET_EAT_REWARD_MIN,
    Pet, PetStage,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PetEatingError {
    #[error("You have no living pet to eat.")]
    NoPet,
    #[error("Only a fully grown adult cama can be eaten.")]
    NotAdult,
    #[error("Your cama has an open brawl—settle that first.")]
    InBrawl,
    #[error("Your pet's state changed before the deed — try again.")]
    PetChanged,
    #[error("Pet error: {0}")]
    Repository(PetEatingRepositoryError),
}

impl From<PetEatingRepositoryError> for PetEatingError {
    fn from(error: PetEatingRepositoryError) -> Self {
        match error.failure() {
            Some(PetEatingFailure::NoPet | PetEatingFailure::PetDead) => Self::NoPet,
            Some(PetEatingFailure::NotAdult) => Self::NotAdult,
            Some(PetEatingFailure::InBrawl) => Self::InBrawl,
            Some(PetEatingFailure::StalePet) => Self::PetChanged,
            Some(PetEatingFailure::PlayerNotFound) | None => Self::Repository(error),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PetMeal {
    pub reward: i64,
    pub penalty_games_added: i64,
    pub outcome: EatAdultPetOutcome,
}

/// The owner's active pet, if it can be eaten now.
///
/// Callers must resolve lazy starvation and Aegis state before presenting or
/// confirming `/pet eat`, because this helper checks only persisted living state.
pub fn edible_pet(
    repository: &PetEatingRepository,
    discord_id: i64,
    guild_id: i64,
    now: i64,
) -> Result<Pet, PetEatingError> {
    let pet = repository
        .get_active_pet(discord_id, Some(guild_id))?
        .ok_or(PetEatingError::NoPet)?;
    if pet.stage(now) != PetStage::Adult {
        return Err(PetEatingError::NotAdult);
    }
    if repository.has_open_brawl(discord_id, Some(guild_id), now)? {
        return Err(PetEatingError::InBrawl);
    }
    Ok(pet)
}

/// Eat the owner's active pet. `roll` draws from an inclusive range. A pet
/// that changed between the read and the write is read once more.
///
/// Callers must resolve lazy starvation and Aegis state before calling this.
pub fn eat_pet(
    repository: &PetEatingRepository,
    discord_id: i64,
    guild_id: i64,
    now: i64,
    deductions: &ProfitDeductionPolicy<'_>,
    mut roll: impl FnMut(i64, i64) -> i64,
) -> Result<PetMeal, PetEatingError> {
    let mut attempt = || {
        let pet = edible_pet(repository, discord_id, guild_id, now)?;
        let reward = roll(PET_EAT_REWARD_MIN, PET_EAT_REWARD_MAX);
        let penalty_games = roll(PET_EAT_PENALTY_GAMES_MIN, PET_EAT_PENALTY_GAMES_MAX);
        let outcome = repository.eat_adult_pet_atomic(
            EatAdultPetRequest {
                discord_id,
                guild_id: Some(guild_id),
                pet_id: pet.pet_id,
                expected_last_fed_at: pet.last_fed_at,
                expected_hunger: pet.hunger_at_last_fed,
                reward,
                penalty_games,
                now,
            },
            deductions,
        )?;
        Ok(PetMeal {
            reward,
            penalty_games_added: penalty_games,
            outcome,
        })
    };
    match attempt() {
        Err(PetEatingError::PetChanged) => attempt(),
        result => result,
    }
}

#[cfg(test)]
#[path = "pet_eating/tests.rs"]
mod tests;
