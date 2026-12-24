//! Draft, betting, and Dig bonus wheel runtime providers.

pub use cama_runtime_lobby::{
    deadlock_config, deadlock_economy_hooks, deadlock_provider, deadlock_ratings, lobby_provider,
    match_provider,
};
pub use cama_runtime_shared::*;

pub mod betting_provider;
pub mod dig_bonus_runtime;
pub mod draft_provider;

#[cfg(test)]
#[allow(dead_code, unused_imports)]
pub(crate) mod test_support;

pub use betting_provider::{
    BettingRegistrationProvider, BettingRuntimeConfig, BettingWagerRefreshPort,
    BettingWagerRefreshReport, match_post_match_debrief_port, match_wager_refresh_port,
};
pub use dig_bonus_runtime::{
    BettingDigBonusWheelPort, DigBonusDiscordPort, DigBonusRewardSource, DigBonusRuntime,
    DigBonusRuntimeConfig, DigBonusRuntimeError, DigBonusWheelFailure, DigBonusWheelPort,
    SqliteDigBonusRewardSource,
};
pub use draft_provider::{
    DraftProviderBuildError, DraftRegistrationProvider, DraftReminderScheduler,
};
