//! Dual-lobby command policy for the Rust lift-and-shift runtime.
//!
//! The existing [`crate::lobby_service::LobbyService`] remains the single
//! membership, reservation, and ready-check policy.  This module adds the
//! command-level orchestration that Python's `commands/lobby.py` currently
//! performs around it: explicit lobby selection, cross-lobby match eviction,
//! leave-all behavior, and reset serialization with fail-soft Discord cleanup.

use cama_domain::dota_lobby::{AMBIGUOUS_LOBBY_MESSAGE, LobbyKind};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Days, TimeZone, Utc};
use chrono_tz::America::New_York;

use crate::draft::DraftStateManager;
use crate::lobby_service::{
    LobbyClock, LobbyMessageIds, LobbyPlayerPort, LobbyScope, LobbyService, LobbySnapshot,
    PendingMatchPort,
};
use cama_domain::guild::{ChannelId, GuildId, MessageId, UserId};

pub const RESET_NO_LOBBY_MESSAGE: &str =
    "❌ Join a lobby, or pass the `lobby` option to pick which lobby to reset.";
pub const READYCHECK_NO_LOBBY_MESSAGE: &str = "❌ Join a lobby before running a ready check.";

/// Eastern wall-clock hour at which lobbies left over from the night close.
pub const LOBBY_DAILY_RESET_HOUR: u32 = 6;

/// The most recent daily lobby reset at or before `now`.
fn last_daily_reset(now: DateTime<Utc>) -> DateTime<Utc> {
    let today = now.with_timezone(&New_York).date_naive();
    let reset_on = |date: chrono::NaiveDate| {
        let local = date
            .and_hms_opt(LOBBY_DAILY_RESET_HOUR, 0, 0)
            .expect("the reset hour is a valid time of day");
        New_York
            .from_local_datetime(&local)
            .single()
            .expect("daylight-saving changes in New York never touch 6 AM")
            .to_utc()
    };
    let reset = reset_on(today);
    if reset <= now {
        reset
    } else {
        reset_on(today - Days::new(1))
    }
}

/// Whether the lobby and everyone in it predate the last daily reset. A join
/// after the reset keeps the lobby, so a late sweep (after downtime or a
/// pending match) never removes someone who queued today.
#[must_use]
pub fn is_left_over_from_last_night(lobby: &LobbySnapshot, now: DateTime<Utc>) -> bool {
    let reset = last_daily_reset(now);
    #[allow(clippy::cast_precision_loss)]
    let reset_seconds = reset.timestamp() as f64;
    DateTime::from_timestamp_nanos(lobby.created_at_ns) < reset
        && lobby
            .player_join_times
            .values()
            .all(|joined_at| *joined_at < reset_seconds)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LobbySelectionError {
    NoLobby { message: String },
    Ambiguous,
}

pub fn resolve_lobby_kind(
    memberships: &[LobbyKind],
    explicit: Option<LobbyKind>,
    no_lobby_message: &str,
) -> Result<LobbyKind, LobbySelectionError> {
    if let Some(explicit) = explicit {
        return Ok(explicit);
    }
    match memberships {
        [kind] => Ok(*kind),
        [] => Err(LobbySelectionError::NoLobby {
            message: no_lobby_message.to_owned(),
        }),
        _ => Err(LobbySelectionError::Ambiguous),
    }
}

#[must_use]
pub fn format_lobby_labels(kinds: &[LobbyKind]) -> String {
    match kinds {
        [] => String::new(),
        [kind] => kind.label().to_owned(),
        _ => {
            let (last, leading) = kinds.split_last().expect("non-empty lobby kinds");
            format!(
                "{} and {}",
                leading
                    .iter()
                    .map(|kind| kind.label())
                    .collect::<Vec<_>>()
                    .join(", "),
                last.label()
            )
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicationStage {
    Close,
    Archive,
    Unpin,
    Response,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublicationFailure {
    pub scope: LobbyScope,
    pub stage: PublicationStage,
    pub message: String,
}

/// Discord-facing effects.  Every operation is best-effort: committed lobby
/// state must never be rolled back because a message is missing or Discord is
/// unavailable.
#[async_trait]
pub trait LobbyRuntimeTransport: Send + Sync {
    async fn close_lobby_message(
        &self,
        _scope: LobbyScope,
        _message_ids: &LobbyMessageIds,
        _reason: &str,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn archive_lobby_thread(
        &self,
        _scope: LobbyScope,
        _thread_id: ChannelId,
        _reason: &str,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn unpin_lobby_message(
        &self,
        _scope: LobbyScope,
        _channel_id: Option<ChannelId>,
        _message_id: Option<MessageId>,
        _fallback_channel_id: ChannelId,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn respond_ephemerally(&self, _content: &str) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopedPendingMatch {
    /// `None` is a legacy pending match and therefore guards both lobby kinds.
    pub lobby_kind: Option<LobbyKind>,
    pub shuffle_message_jump_url: Option<String>,
}

#[async_trait]
pub trait ResetPendingMatchPort: Send + Sync {
    async fn pending_matches(&self, guild_id: GuildId) -> Result<Vec<ScopedPendingMatch>, String>;
}

#[async_trait]
impl ResetPendingMatchPort for () {
    async fn pending_matches(&self, _guild_id: GuildId) -> Result<Vec<ScopedPendingMatch>, String> {
        Ok(Vec::new())
    }
}

pub trait ActiveDraftPort: Send + Sync {
    fn active_draft_kind(&self, guild_id: GuildId) -> Option<LobbyKind>;
}

impl ActiveDraftPort for () {
    fn active_draft_kind(&self, _guild_id: GuildId) -> Option<LobbyKind> {
        None
    }
}

impl ActiveDraftPort for DraftStateManager {
    fn active_draft_kind(&self, guild_id: GuildId) -> Option<LobbyKind> {
        let state = self.get_state(Some(guild_id.0))?;
        let draft = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(draft.lobby_kind)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResetLobbyRequest {
    pub guild_id: GuildId,
    pub user_id: UserId,
    pub is_admin: bool,
    pub explicit_kind: Option<LobbyKind>,
    pub interaction_channel_id: ChannelId,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResetRefusal {
    NoLobbySelection,
    Ambiguous,
    PendingMatch,
    NoActiveLobby,
    PermissionDenied,
    ActiveDraft,
    InFlight,
    Busy,
    GuardFailure,
    Persistence,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResetLobbyOutcome {
    Reset {
        scope: LobbyScope,
        content: String,
        publication_failures: Vec<PublicationFailure>,
    },
    Refused {
        scope: Option<LobbyScope>,
        reason: ResetRefusal,
        content: String,
    },
}

/// Shared command policy over the real lobby service.  Operation locks are
/// keyed by `(guild, kind)`, so cleanup for one lobby neither blocks nor guards
/// its sibling.
pub struct LobbyCommandRuntime<P, M, C> {
    service: Arc<LobbyService<P, M, C>>,
    operation_locks: Mutex<BTreeMap<LobbyScope, Arc<tokio::sync::Mutex<()>>>>,
}

impl<P, M, C> LobbyCommandRuntime<P, M, C>
where
    P: LobbyPlayerPort,
    M: PendingMatchPort,
    C: LobbyClock,
{
    #[must_use]
    pub fn new(service: Arc<LobbyService<P, M, C>>) -> Self {
        Self {
            service,
            operation_locks: Mutex::new(BTreeMap::new()),
        }
    }

    fn operation_locks(&self) -> MutexGuard<'_, BTreeMap<LobbyScope, Arc<tokio::sync::Mutex<()>>>> {
        self.operation_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn operation_lock(&self, scope: LobbyScope) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            self.operation_locks()
                .entry(scope)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// The single mutation boundary shared by command creation/join/leave,
    /// shuffle reservation, and reset for this `(guild, lobby kind)`.
    #[must_use]
    pub fn scope_operation_lock(&self, scope: LobbyScope) -> Arc<tokio::sync::Mutex<()>> {
        self.operation_lock(scope)
    }

    pub fn select_readycheck_lobby(
        &self,
        player_id: UserId,
        guild_id: GuildId,
        explicit: Option<LobbyKind>,
    ) -> Result<LobbyKind, LobbySelectionError> {
        resolve_lobby_kind(
            &self.service.get_lobby_kinds_for_player(player_id, guild_id),
            explicit,
            READYCHECK_NO_LOBBY_MESSAGE,
        )
    }

    pub async fn reset_lobby(
        &self,
        request: &ResetLobbyRequest,
        pending_matches: &dyn ResetPendingMatchPort,
        drafts: &dyn ActiveDraftPort,
        transport: &dyn LobbyRuntimeTransport,
    ) -> ResetLobbyOutcome
    where
        P: Send + Sync + 'static,
        M: Send + Sync + 'static,
        C: Send + Sync + 'static,
    {
        let memberships = self
            .service
            .get_lobby_kinds_for_player(request.user_id, request.guild_id);
        let kind =
            match resolve_lobby_kind(&memberships, request.explicit_kind, RESET_NO_LOBBY_MESSAGE) {
                Ok(kind) => kind,
                Err(LobbySelectionError::NoLobby { message }) => {
                    return self
                        .refuse(transport, None, ResetRefusal::NoLobbySelection, message)
                        .await;
                }
                Err(LobbySelectionError::Ambiguous) => {
                    return self
                        .refuse(
                            transport,
                            None,
                            ResetRefusal::Ambiguous,
                            AMBIGUOUS_LOBBY_MESSAGE.to_owned(),
                        )
                        .await;
                }
            };
        let scope = LobbyScope::new(request.guild_id, kind);

        match pending_refusal(pending_matches, scope).await {
            Ok(Some(content)) => {
                return self
                    .refuse(transport, Some(scope), ResetRefusal::PendingMatch, content)
                    .await;
            }
            Ok(None) => {}
            Err(()) => {
                return self
                    .refuse(
                        transport,
                        Some(scope),
                        ResetRefusal::GuardFailure,
                        pending_guard_failure_message(),
                    )
                    .await;
            }
        }

        let Some(lobby) = self.service.get_lobby(scope) else {
            return self
                .refuse(
                    transport,
                    Some(scope),
                    ResetRefusal::NoActiveLobby,
                    format!("⚠️ No active {} lobby.", kind.label()),
                )
                .await;
        };
        if !request.is_admin && lobby.created_by != Some(request.user_id) {
            return self
                .refuse(
                    transport,
                    Some(scope),
                    ResetRefusal::PermissionDenied,
                    "❌ Permission denied. Admin or lobby creator only.".to_owned(),
                )
                .await;
        }
        if drafts.active_draft_kind(request.guild_id) == Some(kind) {
            return self
                .refuse(
                    transport,
                    Some(scope),
                    ResetRefusal::ActiveDraft,
                    active_draft_message(),
                )
                .await;
        }
        if self.service.has_in_flight_lobby_players(scope) {
            return self
                .refuse(
                    transport,
                    Some(scope),
                    ResetRefusal::InFlight,
                    in_flight_message(),
                )
                .await;
        }

        let lock = self.operation_lock(scope);
        let Ok(_guard) = tokio::time::timeout(Duration::from_millis(500), lock.lock()).await else {
            return self
                .refuse(
                    transport,
                    Some(scope),
                    ResetRefusal::Busy,
                    format!(
                        "❌ {} is currently starting a shuffle or draft. Please try again in a moment.",
                        kind.label()
                    ),
                )
                .await;
        };

        // Repeat every volatile guard under the shared operation lock.
        match pending_refusal(pending_matches, scope).await {
            Ok(Some(content)) => {
                return self
                    .refuse(transport, Some(scope), ResetRefusal::PendingMatch, content)
                    .await;
            }
            Ok(None) => {}
            Err(()) => {
                return self
                    .refuse(
                        transport,
                        Some(scope),
                        ResetRefusal::GuardFailure,
                        pending_guard_failure_message(),
                    )
                    .await;
            }
        }
        if drafts.active_draft_kind(request.guild_id) == Some(kind) {
            return self
                .refuse(
                    transport,
                    Some(scope),
                    ResetRefusal::ActiveDraft,
                    active_draft_message(),
                )
                .await;
        }
        if self.service.has_in_flight_lobby_players(scope) {
            return self
                .refuse(
                    transport,
                    Some(scope),
                    ResetRefusal::InFlight,
                    in_flight_message(),
                )
                .await;
        }
        let Some(lobby) = self.service.get_lobby(scope) else {
            return self
                .refuse(
                    transport,
                    Some(scope),
                    ResetRefusal::NoActiveLobby,
                    format!("⚠️ No active {} lobby.", kind.label()),
                )
                .await;
        };

        if !request.is_admin && lobby.created_by != Some(request.user_id) {
            return self
                .refuse(
                    transport,
                    Some(scope),
                    ResetRefusal::PermissionDenied,
                    "❌ Permission denied. Admin or lobby creator only.".to_owned(),
                )
                .await;
        }
        let ids = lobby.message_ids;
        let service = Arc::clone(&self.service);
        if !matches!(
            tokio::task::spawn_blocking(move || service.reset_lobby(scope)).await,
            Ok(Ok(true))
        ) {
            return self
                .refuse(
                    transport,
                    Some(scope),
                    ResetRefusal::Persistence,
                    format!(
                        "❌ Could not persist the {} reset. Please try again.",
                        kind.label()
                    ),
                )
                .await;
        }

        let mut publication_failures = Vec::new();
        collect_publication_failure(
            &mut publication_failures,
            scope,
            PublicationStage::Close,
            transport
                .close_lobby_message(scope, &ids, "Lobby Reset")
                .await,
        );
        if let Some(thread_id) = ids.thread_id {
            collect_publication_failure(
                &mut publication_failures,
                scope,
                PublicationStage::Archive,
                transport
                    .archive_lobby_thread(scope, thread_id, "Lobby Reset")
                    .await,
            );
        }
        collect_publication_failure(
            &mut publication_failures,
            scope,
            PublicationStage::Unpin,
            transport
                .unpin_lobby_message(
                    scope,
                    ids.channel_id,
                    ids.message_id,
                    request.interaction_channel_id,
                )
                .await,
        );

        let content = format!(
            "✅ {} reset. You can create a new lobby with `/lobby`.",
            kind.label()
        );
        collect_publication_failure(
            &mut publication_failures,
            scope,
            PublicationStage::Response,
            transport.respond_ephemerally(&content).await,
        );
        ResetLobbyOutcome::Reset {
            scope,
            content,
            publication_failures,
        }
    }

    async fn refuse(
        &self,
        transport: &dyn LobbyRuntimeTransport,
        scope: Option<LobbyScope>,
        reason: ResetRefusal,
        content: String,
    ) -> ResetLobbyOutcome {
        // Python's safe follow-up is fail-soft: failure to explain a refusal
        // must not convert the refusal into a state mutation.
        let _ = transport.respond_ephemerally(&content).await;
        ResetLobbyOutcome::Refused {
            scope,
            reason,
            content,
        }
    }
}

fn collect_publication_failure(
    failures: &mut Vec<PublicationFailure>,
    scope: LobbyScope,
    stage: PublicationStage,
    result: Result<(), String>,
) {
    if let Err(message) = result {
        failures.push(PublicationFailure {
            scope,
            stage,
            message,
        });
    }
}

async fn pending_refusal(
    port: &dyn ResetPendingMatchPort,
    scope: LobbyScope,
) -> Result<Option<String>, ()> {
    let pending = port.pending_matches(scope.guild_id).await.map_err(|_| ())?;
    let pending = pending
        .into_iter()
        .find(|pending| pending.lobby_kind.is_none() || pending.lobby_kind == Some(scope.kind));
    let Some(pending) = pending else {
        return Ok(None);
    };
    let mut message = "❌ There's a pending match that needs to be recorded!".to_owned();
    if let Some(jump_url) = pending.shuffle_message_jump_url {
        message.push_str(&format!(
            " [View pending match]({jump_url}) then use `/record` first."
        ));
    } else {
        message.push_str(" Use `/record` first.");
    }
    Ok(Some(message))
}

fn pending_guard_failure_message() -> String {
    "❌ Could not verify pending matches, so the lobby was not reset. Please try again.".to_owned()
}

fn active_draft_message() -> String {
    "❌ There's an active draft in progress. Use `/draft restart` first to clear the draft."
        .to_owned()
}

fn in_flight_message() -> String {
    "❌ This lobby can’t be reset while its shuffle or draft is starting. Please try again in a moment."
        .to_owned()
}

#[cfg(test)]
#[path = "lobby_runtime/tests.rs"]
mod tests;
