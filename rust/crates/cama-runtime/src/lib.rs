//! Compatibility facade for the independently compiled runtime crates.
//!
//! Production composition continues to depend on `cama-runtime`; Cargo can
//! compile the Serenity engine, domain provider crates, and leaf command
//! providers in parallel behind this API.

#[doc(hidden)]
pub use cama_runtime_commands::herogrid_provider;
pub use cama_runtime_commands::{
    advstats_provider, ask_provider, blame_luke_provider, dota_info_provider, info_provider,
    profile_provider, rating_analysis_provider, scout_provider, tax_provider,
};
pub use cama_runtime_dig::dig_provider;
pub use cama_runtime_economy::{
    duel_challenges_worker, duel_provider, mafia_provider, mana_auto_assign_worker, mana_provider,
    manashop_debt_worker, prediction_provider, prediction_workers, shop_provider,
};
pub use cama_runtime_engine::*;
pub use cama_runtime_lobby::{
    curfew_sweep_worker, deadlock_config, deadlock_economy_hooks, deadlock_provider,
    deadlock_ratings, lobby_daily_reset_worker, lobby_provider, match_provider,
    readycheck_sweep_worker,
};
pub use cama_runtime_match::{betting_provider, dig_bonus_runtime, draft_provider};
pub use cama_runtime_social::{
    command_tree_contract, pet_provider, pet_sweep_worker, player_trivia_provider,
    registration_provider, survey_provider, trivia_provider, wrapped_provider,
};
pub use cama_runtime_spectator::{
    dota_live, dota_spectator, dota_spectator_map, dota_spectator_recap, enrichment_provider,
};
pub use cama_runtime_steam::{admin_match_correction, admin_provider, deadlock_host, dota_host};

pub use admin_match_correction::{AdminMatchCorrectionBuildError, AdminMatchCorrectionRuntime};
pub use admin_provider::{
    AdminCommandSyncResult, AdminCorrectMatchBetResult, AdminCorrectMatchError,
    AdminCorrectMatchRequest, AdminCorrectMatchResult, AdminCorrectMatchSide, AdminDiscordControl,
    AdminDiscordHealth, AdminExtendBettingRequest, AdminExtendBettingResult, AdminLobbyControl,
    AdminLobbyEjectionRequest, AdminLobbyEjectionResult, AdminMatchControl,
    AdminMatchCorrectionControl, AdminRegistrationProvider, AdminRuntimePorts,
    CorrectionWinRewardControl, CorrectionWinRewardRequest, CorrectionWinRewardResult,
};
pub use advstats_provider::AdvancedStatsRegistrationProvider;
pub use ask_provider::AskRegistrationProvider;
pub use betting_provider::{
    BettingRegistrationProvider, BettingRuntimeConfig, BettingWagerRefreshPort,
    BettingWagerRefreshReport, match_post_match_debrief_port, match_wager_refresh_port,
};
pub use blame_luke_provider::BlameLukeRegistrationProvider;
pub use command_tree_contract::{
    CommandTreeContractError, CommandTreeSnapshot, snapshot_registry, validate_production_registry,
};
pub use curfew_sweep_worker::{
    CURFEW_SWEEP_WAKE_INTERVAL, CURFEW_SWEEP_WORKER_NAME, CurfewLobbyDisplayPort,
    CurfewSweepWorker, curfew_sweep_worker_spec,
};
pub use dig_bonus_runtime::{
    BettingDigBonusWheelPort, DigBonusDiscordPort, DigBonusRewardSource, DigBonusRuntime,
    DigBonusRuntimeConfig, DigBonusRuntimeError, DigBonusWheelFailure, DigBonusWheelPort,
    SqliteDigBonusRewardSource,
};
pub use dig_provider::{
    DigChannelSnapshot, DigDiscordPort, DigProviderBuildError, DigPublicHistory,
    DigPublicHistoryMessage, DigRegistrationProvider, DigRuntimePorts,
};
pub use dota_info_provider::DotaInfoRegistrationProvider;
pub use draft_provider::{
    DraftProviderBuildError, DraftRegistrationProvider, DraftReminderScheduler,
};
pub use duel_challenges_worker::{
    DUEL_CHALLENGES_WAKE_INTERVAL, DUEL_CHALLENGES_WORKER_NAME, DuelChallengesWorker,
    duel_challenges_worker_spec,
};
pub use duel_provider::DuelRegistrationProvider;
pub use enrichment_provider::{
    EnrichmentProviderBuildError, EnrichmentRegistrationProvider, RecordedMatchDiscovery,
    RecordedMatchDiscoveryOutcome,
};
pub use info_provider::InfoRegistrationProvider;
pub use lobby_daily_reset_worker::{
    LOBBY_DAILY_RESET_WAKE_INTERVAL, LOBBY_DAILY_RESET_WORKER_NAME, LobbyDailyResetPort,
    LobbyDailyResetWorker, lobby_daily_reset_worker_spec,
};
pub use lobby_provider::{
    ConfirmedLobbyJoin, LiveLobbyService, LobbyJoinObserver, LobbyProviderBuildError,
    LobbyRegistrationProvider, LobbyRuntimeConfig, MatchActiveDraft, MatchLobbyPort,
    MatchLobbySnapshot, SqliteLobbyPlayers, SqlitePendingMatches,
};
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
pub use match_provider::{
    MatchBetSettlementParticipant, MatchBetSettlementRequest, MatchPostMatchDebriefPort,
    MatchPostMatchDebriefRequest, MatchProviderBuildError, MatchRegistrationProvider,
    MatchWagerRefreshReport,
};
pub use pet_provider::PetRegistrationProvider;
pub use pet_sweep_worker::{
    PET_SWEEP_WAKE_INTERVAL, PET_SWEEP_WORKER_NAME, PetSweepDeliveryError, PetSweepDiscordPort,
    PetSweepWorker, pet_sweep_worker_spec,
};
pub use player_trivia_provider::{PlayerTriviaDiscordPort, PlayerTriviaRegistrationProvider};
pub use prediction_provider::{
    PredictionCommandConfig, PredictionCommandDiscordPort, PredictionMarketSurface,
    PredictionRegistrationProvider, PredictionRuntimePorts,
};
pub use prediction_workers::{
    PREDICTION_DIGEST_WAKE_INTERVAL, PREDICTION_DIGEST_WORKER_NAME, PREDICTION_REFRESH_WORKER_NAME,
    PredictionDigestWorker, PredictionDiscordPort, PredictionRefreshWorker, PredictionWorkerConfig,
    prediction_digest_worker_spec, prediction_refresh_worker_spec,
};
pub use profile_provider::ProfileRegistrationProvider;
pub use rating_analysis_provider::{
    RatingAnalysisProviderBuildError, RatingAnalysisRegistrationProvider,
};
pub use readycheck_sweep_worker::{
    READYCHECK_SWEEP_WAKE_INTERVAL, READYCHECK_SWEEP_WORKER_NAME, ReadycheckSweepPort,
    ReadycheckSweepWorker, readycheck_sweep_worker_spec,
};
pub use registration_provider::{PlayerRegistrationConfig, PlayerRegistrationProvider};
pub use scout_provider::{ScoutProviderBuildError, ScoutRegistrationProvider};
pub use shop_provider::{ShopDiscordPort, ShopProviderBuildError, ShopRegistrationProvider};
pub use survey_provider::{
    SURVEY_RECOVERY_WAKE_INTERVAL, SURVEY_RECOVERY_WORKER_NAME, SurveyDiscordPort, SurveyDmError,
    SurveyDmErrorKind, SurveyDmHistory, SurveyEditError, SurveyEditErrorKind,
    SurveyProviderBuildError, SurveyRegistrationProvider,
};
pub use tax_provider::TaxRegistrationProvider;
pub use trivia_provider::{TriviaDiscordPort, TriviaRegistrationProvider};
pub use wrapped_provider::{
    WrappedDiscordPort, WrappedDiscordProfile, WrappedRegistrationProvider,
};
