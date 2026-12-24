//! Lobby, match, and Deadlock queue runtime providers.

pub use cama_runtime_shared::*;
pub use cama_runtime_spectator::dota_spectator_recap;

pub mod curfew_sweep_worker;
pub mod deadlock_config;
pub mod deadlock_economy_hooks;
pub mod deadlock_provider;
pub mod deadlock_ratings;
pub mod lobby_daily_reset_worker;
pub mod lobby_provider;
pub mod match_provider;
pub mod readycheck_sweep_worker;

#[cfg(test)]
#[allow(dead_code, unused_imports)]
pub(crate) mod test_support;

pub use curfew_sweep_worker::{
    CURFEW_SWEEP_WAKE_INTERVAL, CURFEW_SWEEP_WORKER_NAME, CurfewLobbyDisplayPort,
    CurfewSweepWorker, curfew_sweep_worker_spec,
};
pub use lobby_daily_reset_worker::{
    LOBBY_DAILY_RESET_WAKE_INTERVAL, LOBBY_DAILY_RESET_WORKER_NAME, LobbyDailyResetPort,
    LobbyDailyResetWorker, lobby_daily_reset_worker_spec,
};
pub use lobby_provider::{
    ConfirmedLobbyJoin, LiveLobbyService, LobbyJoinObserver, LobbyProviderBuildError,
    LobbyRegistrationProvider, LobbyRuntimeConfig, MatchActiveDraft, MatchLobbyPort,
    MatchLobbySnapshot, SqliteLobbyPlayers, SqlitePendingMatches,
};
pub use match_provider::{
    MatchBetSettlementParticipant, MatchBetSettlementRequest, MatchPostMatchDebriefPort,
    MatchPostMatchDebriefRequest, MatchProviderBuildError, MatchRegistrationProvider,
    MatchWagerRefreshReport,
};
pub use readycheck_sweep_worker::{
    READYCHECK_SWEEP_WAKE_INTERVAL, READYCHECK_SWEEP_WORKER_NAME, ReadycheckSweepPort,
    ReadycheckSweepWorker, readycheck_sweep_worker_spec,
};
