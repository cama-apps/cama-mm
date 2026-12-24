//! Wrapped, pet, registration, survey, and trivia runtime providers.

pub use cama_runtime_shared::*;

pub mod command_tree_contract;
#[doc(hidden)]
pub mod pet_death_delivery;
#[doc(hidden)]
pub mod pet_flavor_runtime;
pub mod pet_provider;
pub mod pet_sweep_worker;
pub mod player_trivia_provider;
pub mod registration_provider;
pub mod survey_provider;
pub mod trivia_provider;
pub mod wrapped_provider;

#[cfg(test)]
#[allow(dead_code, unused_imports)]
pub(crate) mod test_support;

pub use command_tree_contract::{
    CommandTreeContractError, CommandTreeSnapshot, snapshot_registry, validate_production_registry,
};
pub use pet_provider::PetRegistrationProvider;
pub use pet_sweep_worker::{
    PET_SWEEP_WAKE_INTERVAL, PET_SWEEP_WORKER_NAME, PetSweepDeliveryError, PetSweepDiscordPort,
    PetSweepWorker, pet_sweep_worker_spec,
};
pub use player_trivia_provider::{PlayerTriviaDiscordPort, PlayerTriviaRegistrationProvider};
pub use registration_provider::{PlayerRegistrationConfig, PlayerRegistrationProvider};
pub use survey_provider::{
    SURVEY_RECOVERY_WAKE_INTERVAL, SURVEY_RECOVERY_WORKER_NAME, SurveyDiscordPort, SurveyDmError,
    SurveyDmErrorKind, SurveyDmHistory, SurveyEditError, SurveyEditErrorKind,
    SurveyProviderBuildError, SurveyRegistrationProvider,
};
pub use trivia_provider::{TriviaDiscordPort, TriviaRegistrationProvider};
pub use wrapped_provider::{
    WrappedDiscordPort, WrappedDiscordProfile, WrappedRegistrationProvider,
};
