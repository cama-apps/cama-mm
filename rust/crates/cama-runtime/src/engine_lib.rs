//! Serenity Discord adapter, admin orchestration, and re-export facade over the
//! independently compiled runtime domain crates.
//!
//! The public `cama-runtime` crate composes this engine with leaf command
//! providers behind one stable API while Cargo compiles the underlying
//! subsystems in parallel.

// Test-only source inclusion lets the engine test suite exercise production
// lifecycle contracts without compiling a separate integration harness.
#[cfg(all(test, feature = "runtime-test-core"))]
extern crate self as cama_runtime;

#[allow(dead_code)]
#[cfg(all(test, feature = "runtime-test-core"))]
#[path = "../tests/runtime_lifecycle.rs"]
mod runtime_lifecycle_tests;

#[cfg(all(test, feature = "runtime-test-match"))]
mod architecture_tests;

pub mod dig_weather_worker;
pub mod serenity_transport;

#[cfg(test)]
#[allow(dead_code, unused_imports)]
pub(crate) mod test_support;

pub use cama_runtime_core::{
    application_config, config, discord_transport, dota_host_config, embed_colors, gateway_events,
    global_hooks, option_ext, raw_reactions, registration, runtime_ports,
};
pub(crate) use cama_runtime_core::{blocking, ids};

pub use cama_runtime_shared::{
    discord_ports, dota_options, economy_events_worker, first_game_pool_worker, gamba_guild_source,
    gateway, health, neon, neon_llm, player_name_archive, process_lock, push_notification_provider,
    reminder_provider, runtime_cli, vanity_tax_observer, worker,
};
#[allow(unused_imports)]
pub(crate) use cama_runtime_shared::{player_context, profit_deductions};

pub use application_config::{
    ApplicationConfig, ChannelConfig, IdentityConfig, LlmConfig, Secret, Values, config_py_env_keys,
};
pub use config::{ConfigError, DiscordToken, RuntimeConfig};
pub use dig_weather_worker::{
    DIG_WEATHER_WAKE_INTERVAL, DIG_WEATHER_WORKER_NAME, DigWeatherWorker, dig_weather_worker_spec,
};
pub use economy_events_worker::{
    ECONOMY_EVENTS_WORKER_NAME, EconomyEventAnnouncementPort, EconomyEventsWorker,
    EconomyEventsWorkerConfig, economy_events_worker_spec,
};
pub use first_game_pool_worker::{
    FIRST_GAME_POOL_REFRESH_RETRY_INTERVAL, FIRST_GAME_POOL_WAKE_INTERVAL,
    FIRST_GAME_POOL_WORKER_NAME, FirstGamePoolDisplayPort, FirstGamePoolGuildSource,
    FirstGamePoolWorker, first_game_pool_worker_spec,
};
pub use gamba_guild_source::{GambaDestination, GambaGuildSource};
pub use gateway::{
    DatabaseInitializationReport, GatewaySessionEnd, GatewayTransport, LifecycleEvent,
    ReconnectPolicy, Runtime, RuntimeError, SqliteDatabaseInitializer,
};
pub use gateway_events::{
    GatewayEventObserver, GatewayEventObservers, GatewayMember, GatewayObserverFailure,
    GuildMemberPageSource, ReadyRecoveryContext, ReadyRecoveryFailure, ReadyRecoveryReport,
};
pub use global_hooks::{GlobalInteractionHooks, UsageMonitor, UsageSnapshot};
pub use health::{
    DEFAULT_MAX_HEARTBEAT_AGE, HealthCheckReport, HealthError, HealthReporter, HealthSnapshot,
    HealthStatus, check_health, health_path,
};
pub use push_notification_provider::{PushNotificationHooks, PushNotificationRegistrationProvider};
pub use raw_reactions::{
    RawReactionEmoji, RawReactionEvent, RawReactionKind, RawReactionObserver,
    RawReactionObserverFailure, RawReactionObservers,
};
pub use registration::{
    CommandOptionChoice, CommandOptionKind, CommandOptionSpec, CommandSpec, ComponentRoute,
    InteractionActionRow, InteractionAllowedMentions, InteractionAttachment, InteractionButton,
    InteractionButtonStyle, InteractionEmbed, InteractionEmbedField, InteractionHandler,
    InteractionHandlerError, InteractionMessageDelivery, InteractionMessageReceipt,
    InteractionModal, InteractionOption, InteractionRequest, InteractionResponder,
    InteractionResponse, InteractionStringSelect, InteractionStringSelectOption,
    InteractionTextInput, InteractionTextInputStyle, InteractionValue, RegistrationError,
    RegistrationProvider, Registry, RegistryBuilder,
};
pub use reminder_provider::{
    ReminderHooks, ReminderRecoveryObserver, ReminderRegistrationProvider,
};
pub use serenity_transport::{SerenityDiscordTransport, SerenityGateway};
pub use vanity_tax_observer::VanityTaxGatewayObserver;
pub use worker::{BackgroundWorker, BackgroundWorkerSpec, WorkerContext};
