//! Shared Serenity- and Steam-independent runtime services and workers.

pub use cama_runtime_core::*;

pub mod discord_ports;
pub mod dota_options;
pub mod economy_events_worker;
pub mod first_game_pool_worker;
pub mod gamba_guild_source;
pub mod gateway;
pub mod health;
pub mod neon;
pub mod neon_llm;
#[doc(hidden)]
pub mod player_context;
pub mod player_name_archive;
pub mod process_lock;
#[doc(hidden)]
pub mod profit_deductions;
pub mod push_notification_provider;
pub mod reminder_provider;
#[doc(hidden)]
pub mod runtime_cli;
pub mod vanity_tax_observer;
pub mod worker;

#[cfg(test)]
#[allow(dead_code, unused_imports)]
pub(crate) mod test_support;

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
pub use health::{
    DEFAULT_MAX_HEARTBEAT_AGE, HealthCheckReport, HealthError, HealthReporter, HealthSnapshot,
    HealthStatus, check_health, health_path,
};
pub use push_notification_provider::{PushNotificationHooks, PushNotificationRegistrationProvider};
pub use reminder_provider::{
    ReminderHooks, ReminderRecoveryObserver, ReminderRegistrationProvider,
};
pub use vanity_tax_observer::VanityTaxGatewayObserver;
pub use worker::{BackgroundWorker, BackgroundWorkerSpec, WorkerContext};
