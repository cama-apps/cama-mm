//! `/setreminder`, the timers behind reminder DMs and their recovery at startup.
//!
//! The service and timer locks can be held through a whole recovery pass and
//! every preference or cooldown read opens SQLite, so all of it runs on the
//! blocking pool. A reminder is consumed by its first delivery attempt, even
//! if Discord refuses the DM.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::blocking::blocking;
use crate::replies::{followup, respond_ephemeral};
use async_trait::async_trait;
use cama_app::reminder_sqlite::SqliteReminderStore;
use cama_app::reminders::{
    ReminderKind, ReminderPreferences, ReminderService, ReminderTaskKey, TaskId,
};
use cama_domain::clock::unix_now;
use cama_domain::dota_lobby::LobbyKind;
use cama_domain::guild::{GuildId, UserId};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

#[cfg(any(
    feature = "test-support",
    all(test, any(feature = "runtime-test-dig", feature = "runtime-test-core"))
))]
use cama_app::reminders::ScheduledReminder;

use crate::application_config::ApplicationConfig;
use crate::discord_transport::{DiscordMessage, DiscordTransport};
use crate::gateway_events::{
    GatewayEventObserver, ReadyRecoveryContext, ReadyRecoveryFailure, ReadyRecoveryReport,
};
use crate::registration::{
    CommandSpec, ComponentRoute, InteractionActionRow, InteractionButton, InteractionButtonStyle,
    InteractionHandler, InteractionHandlerError, InteractionRequest, InteractionResponder,
    InteractionResponse, RegistrationError, RegistrationProvider, RegistryBuilder,
};

const OBSERVER_NAME: &str = "stored-reminders";
const COMPONENT_PREFIX: &str = "reminder_";

#[derive(Clone, Copy)]
struct ReminderLabel {
    kind: ReminderKind,
    label: &'static str,
    description: &'static str,
}

const DISPLAYED_REMINDERS: [ReminderLabel; 5] = [
    ReminderLabel {
        kind: ReminderKind::Wheel,
        label: "Gamba/Wheel",
        description: "DM when your wheel cooldown expires",
    },
    ReminderLabel {
        kind: ReminderKind::Trivia,
        label: "Trivia",
        description: "DM when your trivia cooldown expires",
    },
    ReminderLabel {
        kind: ReminderKind::Betting,
        label: "Betting",
        description: "DM when a new match opens for betting",
    },
    ReminderLabel {
        kind: ReminderKind::Dig,
        label: "Dig",
        description: "DM when your free dig cooldown expires",
    },
    ReminderLabel {
        kind: ReminderKind::Pet,
        label: "Pet",
        description: "DM when your cama gets dangerously hungry (and when it dies)",
    },
];

#[derive(Clone)]
pub struct ReminderRegistrationProvider {
    handler: Arc<ReminderHandler>,
    observer: Arc<ReminderRecoveryObserver>,
    hooks: ReminderHooks,
}

impl ReminderRegistrationProvider {
    #[must_use]
    pub fn new(
        database_path: impl AsRef<Path>,
        config: &ApplicationConfig,
        discord: Arc<dyn DiscordTransport>,
    ) -> Self {
        Self::from_service(
            ReminderService::new(
                SqliteReminderStore::new(database_path, config.values.pet_hunger_decay_per_day),
                config.values.trivia_cooldown_seconds,
            ),
            discord,
        )
    }

    fn from_service(service: ReminderService, discord: Arc<dyn DiscordTransport>) -> Self {
        let state = Arc::new(ReminderRuntimeState {
            service: Mutex::new(service),
            timers: Mutex::new(BTreeMap::new()),
            discord,
            recovery_guard: tokio::sync::Mutex::new(()),
            delivery_gate: Arc::new(tokio::sync::RwLock::new(())),
            #[cfg(test)]
            sync_snapshot_barrier: Mutex::new(None),
            #[cfg(test)]
            fire_claim_barrier: Mutex::new(None),
        });
        Self {
            handler: Arc::new(ReminderHandler {
                state: Arc::clone(&state),
            }),
            observer: Arc::new(ReminderRecoveryObserver {
                state: Arc::clone(&state),
            }),
            hooks: ReminderHooks { state },
        }
    }

    #[must_use]
    pub fn gateway_observer(&self) -> Arc<dyn GatewayEventObserver> {
        self.observer.clone()
    }

    #[must_use]
    pub fn hooks(&self) -> ReminderHooks {
        self.hooks.clone()
    }
}

impl RegistrationProvider for ReminderRegistrationProvider {
    fn register(&self, registry: &mut RegistryBuilder) -> Result<(), RegistrationError> {
        registry.command(CommandSpec {
            name: "setreminder".to_owned(),
            description: "Configure DM reminders for cooldowns and match betting windows."
                .to_owned(),
            options: Vec::new(),
            handler: self.handler.clone(),
        })?;
        registry.component(ComponentRoute {
            custom_id_prefix: COMPONENT_PREFIX.to_owned(),
            handler: self.handler.clone(),
        })
    }
}

struct TimerGeneration {
    task_id: TaskId,
    handle: JoinHandle<()>,
}

struct ReminderRuntimeState {
    service: Mutex<ReminderService>,
    timers: Mutex<BTreeMap<ReminderTaskKey, TimerGeneration>>,
    discord: Arc<dyn DiscordTransport>,
    recovery_guard: tokio::sync::Mutex<()>,
    // Concurrent deliveries finish before account recovery exchanges recipients.
    delivery_gate: Arc<tokio::sync::RwLock<()>>,
    #[cfg(test)]
    sync_snapshot_barrier: Mutex<Option<Arc<std::sync::Barrier>>>,
    #[cfg(test)]
    fire_claim_barrier: Mutex<Option<Arc<std::sync::Barrier>>>,
}

impl ReminderRuntimeState {
    fn lock_service(&self) -> Result<std::sync::MutexGuard<'_, ReminderService>, String> {
        self.service
            .lock()
            .map_err(|_| "reminder service lock was poisoned".to_owned())
    }

    fn lock_timers(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, BTreeMap<ReminderTaskKey, TimerGeneration>>, String> {
        self.timers
            .lock()
            .map_err(|_| "reminder timer lock was poisoned".to_owned())
    }

    #[cfg(any(
        feature = "test-support",
        all(test, any(feature = "runtime-test-dig", feature = "runtime-test-core"))
    ))]
    fn task_snapshot(&self, key: ReminderTaskKey) -> Result<Option<ScheduledReminder>, String> {
        Ok(self.lock_service()?.task(key).cloned())
    }

    /// Make one timer match the service: start, replace or stop it.
    fn sync_task_blocking(self: &Arc<Self>, key: ReminderTaskKey) -> Result<(), String> {
        // Hold the authoritative generation until its timer is installed.
        // Always acquire service before timers; replacement and firing cannot
        // overtake this snapshot, including for a zero-delay timer.
        let service = self.lock_service()?;
        let task = service.task(key).cloned();
        #[cfg(test)]
        {
            let barrier = self.sync_snapshot_barrier.lock().unwrap().take();
            if let Some(barrier) = barrier {
                barrier.wait();
                barrier.wait();
            }
        }
        let mut timers = self.lock_timers()?;
        if let (Some(existing), Some(task)) = (timers.get(&key), task.as_ref())
            && existing.task_id == task.id
        {
            return Ok(());
        }
        if let Some(existing) = timers.remove(&key) {
            existing.handle.abort();
        }
        let Some(task) = task else {
            return Ok(());
        };

        let state = Arc::clone(self);
        let task_id = task.id;
        let remaining = task.due_at.saturating_sub(unix_now());
        let delay = Duration::from_secs(u64::try_from(remaining).unwrap_or_default());
        let handle = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            state.fire_task(key, task_id).await;
        });
        timers.insert(key, TimerGeneration { task_id, handle });
        Ok(())
    }

    /// Make every timer match the service.
    fn sync_all_tasks_blocking(self: &Arc<Self>) -> Result<(), String> {
        let service_keys: BTreeSet<_> = self.lock_service()?.tasks().keys().copied().collect();
        let timer_keys: BTreeSet<_> = self.lock_timers()?.keys().copied().collect();
        for key in service_keys.union(&timer_keys).copied() {
            self.sync_task_blocking(key)?;
        }
        Ok(())
    }

    async fn fire_task(self: Arc<Self>, key: ReminderTaskKey, task_id: TaskId) {
        let _delivery = self.delivery_gate.read().await;
        let state = Arc::clone(&self);
        // The claim takes the service lock, which a startup recovery pass can
        // hold across a bulk rescan, so it never runs on this async worker.
        let claimed = tokio::task::spawn_blocking(move || {
            let mut service = match state.lock_service() {
                Ok(service) => service,
                Err(error) => {
                    warn!(%error, ?key, "reminder timer could not claim service state");
                    return None;
                }
            };
            let claimed = service.claim_task(key, task_id).filter(|_| {
                match service.preferences(key.user_id, key.guild_id) {
                    Ok(prefs) => prefs.enabled(key.kind),
                    Err(error) => {
                        warn!(%error, ?key, "could not verify reminder DM preference");
                        false
                    }
                }
            });
            #[cfg(test)]
            {
                let barrier = state.fire_claim_barrier.lock().unwrap().take();
                if let Some(barrier) = barrier {
                    barrier.wait();
                    barrier.wait();
                }
            }
            // Retire the timer under the same service lock as the claim, so
            // reconciliation cannot abort this task before delivery resumes.
            if let Ok(mut timers) = state.lock_timers()
                && timers.get(&key).map(|timer| timer.task_id) == Some(task_id)
            {
                timers.remove(&key);
            }
            claimed
        })
        .await;
        let claimed = match claimed {
            Ok(claimed) => claimed,
            Err(error) => {
                warn!(%error, ?key, "reminder claim task failed");
                return;
            }
        };
        let Some(task) = claimed else {
            return;
        };
        self.send_reminder(key.user_id, key.kind, task.message)
            .await;
    }

    /// Send one DM. A refused DM is logged and never retried.
    async fn send_reminder(&self, user_id: UserId, kind: ReminderKind, message: String) {
        let message = DiscordMessage::silent(InteractionResponse::message(message));
        let sent = match u64::try_from(user_id.0) {
            Ok(user_id) => self.discord.send_direct_message(user_id, message).await,
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = sent {
            debug!(%error, user_id = user_id.0, %kind, "reminder DM attempt failed");
        }
    }

    async fn preferences(
        self: &Arc<Self>,
        user_id: UserId,
        guild_id: GuildId,
    ) -> Result<ReminderPreferences, String> {
        let state = Arc::clone(self);
        blocking("reminder preference", move || {
            state
                .lock_service()?
                .preferences(user_id, guild_id)
                .map_err(|error| error.to_string())
        })
        .await
    }

    async fn toggle(self: &Arc<Self>, key: ReminderTaskKey) -> Result<bool, String> {
        let state = Arc::clone(self);
        blocking("reminder toggle", move || {
            let enabled = state
                .lock_service()?
                .toggle_preference(key)
                .map_err(|error| error.to_string())?;
            state.sync_task_blocking(key)?;
            Ok::<_, String>(enabled)
        })
        .await
    }

    /// Rebuild one reminder and its timer from the stored cooldown.
    fn rearm_blocking(self: &Arc<Self>, key: ReminderTaskKey) -> Result<(), String> {
        self.lock_service()?
            .rearm(key, unix_now())
            .map_err(|error| error.to_string())?;
        self.sync_task_blocking(key)
    }

    async fn rearm(self: &Arc<Self>, key: ReminderTaskKey) -> Result<(), String> {
        let state = Arc::clone(self);
        blocking("reminder rearm", move || state.rearm_blocking(key)).await
    }
}

struct ReminderHandler {
    state: Arc<ReminderRuntimeState>,
}

#[async_trait]
impl InteractionHandler for ReminderHandler {
    async fn handle(
        &self,
        request: InteractionRequest,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        match request {
            InteractionRequest::Command {
                name,
                user_id,
                guild_id,
                ..
            } => {
                if name != "setreminder" {
                    return Err(format!("reminder handler received command {name:?}").into());
                }
                let Some(guild_id) = guild_id else {
                    return respond_ephemeral(
                        &responder,
                        "Reminders can only be configured in a server.",
                    )
                    .await;
                };
                let (user_id, guild_id) = signed_ids(user_id, guild_id)?;
                // Slash commands have no automatic acknowledgement, and the
                // preferences read can wait out SQLite's five-second busy
                // timeout, so the interaction is acknowledged first. The
                // settings UI is ephemeral either way.
                responder.defer(true).await?;
                let preferences = self.state.preferences(user_id, guild_id).await?;
                followup(&responder, reminder_response(preferences)).await
            }
            InteractionRequest::Component {
                custom_id,
                user_id,
                guild_id,
                ..
            } => {
                let kind = component_kind(&custom_id)?;
                let Some(guild_id) = guild_id else {
                    return respond_ephemeral(
                        &responder,
                        "Reminders can only be configured in a server.",
                    )
                    .await;
                };
                let (user_id, guild_id) = signed_ids(user_id, guild_id)?;
                let key = ReminderTaskKey::new(user_id, guild_id, kind);
                let enabled = self.state.toggle(key).await?;
                // The toggle is already stored, so the menu still refreshes if
                // arming fails.
                if enabled && let Err(error) = self.state.rearm(key).await {
                    warn!(%error, %kind, user_id = user_id.0, "failed to arm enabled reminder");
                }
                let preferences = self.state.preferences(user_id, guild_id).await?;
                responder
                    .update(reminder_response(preferences))
                    .await
                    .map_err(Into::into)
            }
            InteractionRequest::Autocomplete { .. } | InteractionRequest::Modal { .. } => {
                Err("reminder handler received an unsupported interaction".into())
            }
        }
    }
}

pub struct ReminderRecoveryObserver {
    state: Arc<ReminderRuntimeState>,
}

#[async_trait]
impl GatewayEventObserver for ReminderRecoveryObserver {
    fn name(&self) -> &'static str {
        OBSERVER_NAME
    }

    async fn ready_recovery(&self, context: ReadyRecoveryContext) -> ReadyRecoveryReport {
        let _recovery = self.state.recovery_guard.lock().await;
        let mut report = ReadyRecoveryReport::empty(OBSERVER_NAME, context.guild_ids().len());
        let mut guilds = Vec::new();
        for &guild_id in context.guild_ids() {
            match GuildId::try_from(guild_id) {
                Ok(guild_id) => guilds.push(guild_id),
                Err(error) => report.failures.push(ReadyRecoveryFailure {
                    guild_id,
                    message: error.to_string(),
                }),
            }
        }
        let state = Arc::clone(&self.state);
        let recovered = blocking("reminder recovery", move || {
            let failures = state.lock_service()?.reschedule_all(&guilds, unix_now());
            state.sync_all_tasks_blocking()?;
            let failed: BTreeSet<_> = failures.iter().map(|(guild_id, _)| *guild_id).collect();
            Ok::<_, String>((guilds.len() - failed.len(), failures))
        })
        .await;
        match recovered {
            Ok((refreshed, failures)) => {
                report.guilds_refreshed = refreshed;
                report
                    .failures
                    .extend(
                        failures
                            .into_iter()
                            .map(|(guild_id, error)| ReadyRecoveryFailure {
                                guild_id: u64::try_from(guild_id.0).unwrap_or_default(),
                                message: error.to_string(),
                            }),
                    );
            }
            Err(message) => {
                report
                    .failures
                    .extend(
                        context
                            .guild_ids()
                            .iter()
                            .map(|&guild_id| ReadyRecoveryFailure {
                                guild_id,
                                message: message.clone(),
                            }),
                    );
            }
        }
        report
    }
}

/// How the other providers keep reminders in step with the game.
#[derive(Clone)]
pub struct ReminderHooks {
    state: Arc<ReminderRuntimeState>,
}

impl ReminderHooks {
    pub async fn pause_delivery_for_transfer(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        Arc::clone(&self.state.delivery_gate).write_owned().await
    }

    /// Caller holds the exclusive delivery guard through the database commit
    /// and this timer update. Must run on a blocking worker.
    pub fn transfer_pending_blocking(&self, old: i64, new: i64) -> Result<(), String> {
        let changed = self
            .state
            .lock_service()?
            .transfer_pending_tasks(UserId(old), UserId(new));
        for key in changed {
            self.state.sync_task_blocking(key)?;
        }
        Ok(())
    }

    #[cfg(any(
        feature = "test-support",
        all(test, any(feature = "runtime-test-dig", feature = "runtime-test-core"))
    ))]
    pub fn test_task_snapshot(
        &self,
        key: ReminderTaskKey,
    ) -> Result<Option<ScheduledReminder>, String> {
        self.state.task_snapshot(key)
    }

    pub async fn pet_enabled(&self, user_id: i64, guild_id: i64) -> Result<bool, String> {
        self.state
            .preferences(UserId(user_id), GuildId(guild_id))
            .await
            .map(|preferences| preferences.enabled(ReminderKind::Pet))
    }

    /// Rebuild one reminder after the cooldown it waits on was stored. It is
    /// dropped if nothing is cooling down or the player has it switched off.
    pub async fn rearm(
        &self,
        user_id: i64,
        guild_id: i64,
        kind: ReminderKind,
    ) -> Result<(), String> {
        self.state
            .rearm(ReminderTaskKey::new(
                UserId(user_id),
                GuildId(guild_id),
                kind,
            ))
            .await
    }

    /// Tell everyone who asked for it that a match is open for betting.
    pub async fn notify_betting(
        &self,
        guild_id: i64,
        bet_lock_until: i64,
        pending_match_id: i64,
        lobby: LobbyKind,
    ) -> Result<(), String> {
        let state = Arc::clone(&self.state);
        let _delivery = self.state.delivery_gate.read().await;
        let delivery = blocking("betting reminder", move || {
            state
                .lock_service()?
                .betting_delivery(
                    GuildId(guild_id),
                    lobby,
                    pending_match_id,
                    bet_lock_until,
                    unix_now(),
                )
                .map_err(|error| error.to_string())
        })
        .await?;
        for user_id in delivery.recipients {
            self.state
                .send_reminder(user_id, ReminderKind::Betting, delivery.message.clone())
                .await;
        }
        Ok(())
    }
}

impl cama_app::wheel_settlement::WheelReminderPort for ReminderHooks {
    fn rearm_wheel(&self, user_id: i64, guild_id: i64) -> Result<(), String> {
        self.state.rearm_blocking(ReminderTaskKey::new(
            UserId(user_id),
            GuildId(guild_id),
            ReminderKind::Wheel,
        ))
    }
}

fn signed_ids(user_id: u64, guild_id: u64) -> Result<(UserId, GuildId), String> {
    let user_id = crate::ids::signed_id(user_id, "user")?;
    let guild_id = crate::ids::signed_id(guild_id, "guild")?;
    Ok((UserId(user_id), GuildId(guild_id)))
}

fn component_kind(custom_id: &str) -> Result<ReminderKind, String> {
    DISPLAYED_REMINDERS
        .iter()
        .find(|reminder| custom_id == format!("{COMPONENT_PREFIX}{}", reminder.kind.as_str()))
        .map(|reminder| reminder.kind)
        .ok_or_else(|| format!("unknown reminder component {custom_id:?}"))
}

fn reminder_response(preferences: ReminderPreferences) -> InteractionResponse {
    let mut lines = vec!["**Your reminder settings:**\n".to_owned()];
    let buttons = DISPLAYED_REMINDERS
        .iter()
        .map(|reminder| {
            let enabled = preferences.enabled(reminder.kind);
            let icon = if enabled { "🔔" } else { "🔕" };
            lines.push(format!(
                "{icon} **{}** — {}",
                reminder.label, reminder.description
            ));
            InteractionButton::new(
                format!("{COMPONENT_PREFIX}{}", reminder.kind.as_str()),
                format!("{}: {}", reminder.label, if enabled { "ON" } else { "OFF" }),
            )
            .emoji(icon)
            .style(if enabled {
                InteractionButtonStyle::Success
            } else {
                InteractionButtonStyle::Secondary
            })
        })
        .collect();
    InteractionResponse::message(lines.join("\n"))
        .ephemeral()
        .action_row(InteractionActionRow::buttons(buttons))
}

#[cfg(all(test, feature = "runtime-test-dig"))]
#[path = "reminder_provider/tests.rs"]
pub(crate) mod tests;
