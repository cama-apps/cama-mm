//! Shop, prediction, Mafia, duel, and mana runtime providers.

pub use cama_runtime_shared::*;

pub mod duel_challenges_worker;
pub mod duel_provider;
pub mod mafia_provider;
pub mod mana_auto_assign_worker;
pub mod mana_provider;
pub mod manashop_debt_worker;
pub mod prediction_provider;
pub mod prediction_workers;
pub mod shop_provider;

#[cfg(test)]
#[allow(dead_code, unused_imports)]
pub(crate) mod test_support;

pub use duel_challenges_worker::{
    DUEL_CHALLENGES_WAKE_INTERVAL, DUEL_CHALLENGES_WORKER_NAME, DuelChallengesWorker,
    duel_challenges_worker_spec,
};
pub use duel_provider::DuelRegistrationProvider;
pub use mafia_provider::{MafiaDiscordPort, MafiaRegistrationProvider};
pub use mana_auto_assign_worker::{
    MANA_AUTO_ASSIGN_WAKE_INTERVAL, MANA_AUTO_ASSIGN_WORKER_NAME, ManaAutoAssignWorker,
    mana_auto_assign_worker_spec,
};
pub use mana_provider::{ManaDiscordPort, ManaGuildMember, ManaRegistrationProvider};
pub use manashop_debt_worker::{
    MANASHOP_DEBT_WAKE_INTERVAL, MANASHOP_DEBT_WORKER_NAME, ManashopDebtWorker,
    manashop_debt_worker_spec,
};
pub use prediction_provider::{
    PredictionCommandConfig, PredictionCommandDiscordPort, PredictionMarketSurface,
    PredictionRegistrationProvider, PredictionRuntimePorts,
};
pub use prediction_workers::{
    PREDICTION_DIGEST_WAKE_INTERVAL, PREDICTION_DIGEST_WORKER_NAME, PREDICTION_REFRESH_WORKER_NAME,
    PredictionDigestWorker, PredictionDiscordPort, PredictionRefreshWorker, PredictionWorkerConfig,
    prediction_digest_worker_spec, prediction_refresh_worker_spec,
};
pub use shop_provider::{ShopDiscordPort, ShopProviderBuildError, ShopRegistrationProvider};
