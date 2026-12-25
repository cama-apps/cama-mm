//! Ready-check lifecycle: who confirmed, who withdrew, and when a check is
//! refreshed, replaced, or swept. Discord delivery belongs to the caller.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use cama_domain::dota_lobby::LobbyKind;
use cama_domain::guild::{ChannelId, MessageId, UserId};

use crate::lobby_service::LobbyScope;

/// A ready check against a near-empty lobby wastes everyone's react; this is
/// a fixed floor rather than a per-guild setting for now.
pub const MINIMUM_READYCHECK_PLAYERS: usize = 10;
pub const MANUAL_READY_GRACE_SECONDS: f64 = 10.0 * 60.0;
pub const READYCHECK_COOLDOWN_SECONDS: f64 = 120.0;
pub const READYCHECK_STALE_SECONDS: f64 = 30.0 * 60.0;
/// Lobby members still unconfirmed this long after a `/readycheck` (a new
/// post or a refresh) are swept from the lobby. The sweep also retires the
/// ready check: it stops tracking reactions and roster changes, and the next
/// `/readycheck` posts a new one.
pub const READYCHECK_SWEEP_SECONDS: f64 = 7.0 * 60.0;

#[must_use]
pub fn readycheck_description(player_count: usize, ready_threshold: usize) -> String {
    let mut description = format!("**{player_count}** players in lobby");
    if player_count < ready_threshold {
        let shortfall = ready_threshold - player_count;
        description.push_str(&format!(" — need {shortfall} more for a full game"));
    }
    description
}

#[must_use]
pub fn ready_announcement(kind: LobbyKind, ready_threshold: usize) -> String {
    format!(
        "✅ **{}: {ready_threshold}+ players are ready.** You can `/shuffle` now; only ready players will be included.",
        kind.label()
    )
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ReadinessGroup {
    Ready,
    PlayingDota,
    Recent,
    #[default]
    Afk,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReadycheckPlayerData {
    pub name: String,
    pub group: ReadinessGroup,
    pub signals: String,
    pub joined_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReadycheckGeneration {
    pub message_id: MessageId,
    pub channel_id: ChannelId,
    pub lobby_ids: BTreeSet<UserId>,
    pub player_data: BTreeMap<UserId, ReadycheckPlayerData>,
    pub reacted: BTreeSet<UserId>,
    pub declined: BTreeSet<UserId>,
    pub created_at: f64,
    /// When the unconfirmed sweep falls due and retires this generation.
    pub sweep_due_at: f64,
    pub reminder_sent: bool,
    pub completion_notified: bool,
}

impl ReadycheckGeneration {
    /// Follow the lobby's roster, forgetting the answers of players who left.
    fn set_roster(
        &mut self,
        lobby_ids: BTreeSet<UserId>,
        player_data: BTreeMap<UserId, ReadycheckPlayerData>,
    ) {
        self.reacted
            .retain(|player_id| lobby_ids.contains(player_id));
        self.declined
            .retain(|player_id| lobby_ids.contains(player_id));
        self.lobby_ids = lobby_ids;
        self.player_data = player_data;
    }
}

/// A ready check and its live unconfirmed members when a reminder or sweep falls due.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadycheckSweep {
    pub message_id: MessageId,
    pub channel_id: ChannelId,
    pub deadline_unix_seconds: i64,
    pub unconfirmed: BTreeSet<UserId>,
}

#[derive(Clone, Copy, Debug)]
pub struct ReadycheckCommandRequest {
    pub scope: LobbyScope,
    pub invoker_id: UserId,
    pub confirm_invoker: bool,
    /// The current ready-check message still exists, so it can be edited.
    pub message_available: bool,
    pub minimum_players: usize,
    pub now: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadycheckCommandFailure {
    NoLobby,
    TooFewPlayers { minimum: usize, current: usize },
    NotMember,
    NoThread,
    Cooldown { retry_after_seconds: u64 },
    PublicationInFlight,
}

/// The right to publish one new ready check. Holding it blocks every other
/// `/readycheck` for the lobby until it is committed or aborted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadycheckPermit {
    token: u64,
    manual_ready: BTreeSet<UserId>,
    scope: LobbyScope,
    expected_message_id: Option<MessageId>,
    invoker_id: UserId,
    confirm_invoker: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReadycheckPublication {
    /// Repaint the current message in place.
    Refresh {
        /// Players who confirmed and then left the lobby; their reactions are
        /// still on the message.
        departed_confirmations: BTreeSet<UserId>,
    },
    /// Post a new message in the lobby thread.
    Post {
        permit: ReadycheckPermit,
        thread_id: ChannelId,
        /// The outdated message the new one replaces.
        stale_message: Option<(ChannelId, MessageId)>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadycheckCommandPlan {
    /// Lobby members who still have to confirm.
    pub mention_ids: BTreeSet<UserId>,
    pub publication: ReadycheckPublication,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommitPublicationResult {
    Applied,
    StalePermit,
}

/// One open lobby and its ready check.
#[derive(Clone, Debug, Default)]
struct ScopedState {
    players: BTreeSet<UserId>,
    thread_id: Option<ChannelId>,
    readycheck: Option<ReadycheckGeneration>,
    last_command_at: Option<f64>,
    manual_ready_at: BTreeMap<UserId, f64>,
    /// Token of the permit whose message is being posted.
    pending_publication: Option<u64>,
}

impl ScopedState {
    fn recently_manually_ready(&self, player_id: UserId, now: f64) -> bool {
        self.manual_ready_at
            .get(&player_id)
            .is_some_and(|confirmed_at| {
                (0.0..MANUAL_READY_GRACE_SECONDS).contains(&(now - confirmed_at))
            })
    }
}

/// The ready check, unless a newer message replaced `message_id`.
fn current_generation(
    readycheck: &mut Option<ReadycheckGeneration>,
    message_id: MessageId,
) -> Option<&mut ReadycheckGeneration> {
    readycheck
        .as_mut()
        .filter(|generation| generation.message_id == message_id)
}

#[derive(Debug, Default)]
struct ServiceState {
    scopes: BTreeMap<LobbyScope, ScopedState>,
    next_token: u64,
}

/// Every lobby's roster and ready check share one mutex, so a reaction, a
/// roster change and a new publication can never interleave.
#[derive(Clone, Debug, Default)]
pub struct ReadycheckService {
    state: Arc<Mutex<ServiceState>>,
}

impl ReadycheckService {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, ServiceState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Copy the lobby's current roster and thread into the ready check.
    pub fn put_lobby(
        &self,
        scope: LobbyScope,
        players: BTreeSet<UserId>,
        thread_id: Option<ChannelId>,
    ) {
        let mut state = self.lock();
        let scoped = state.scopes.entry(scope).or_default();
        scoped.manual_ready_at.retain(|id, _| players.contains(id));
        scoped.players = players;
        scoped.thread_id = thread_id;
    }

    pub fn reset_lobby(&self, scope: LobbyScope) {
        self.lock().scopes.remove(&scope);
    }

    #[must_use]
    pub fn readycheck_generation(&self, scope: LobbyScope) -> Option<ReadycheckGeneration> {
        self.lock()
            .scopes
            .get(&scope)
            .and_then(|scoped| scoped.readycheck.clone())
    }

    /// Record a player's own confirmation. It also counts for ready checks
    /// started in the next [`MANUAL_READY_GRACE_SECONDS`], even when the player
    /// was already confirmed automatically. Returns whether the roster changed.
    pub fn add_readycheck_reaction(
        &self,
        scope: LobbyScope,
        player_id: UserId,
        message_id: MessageId,
        now: f64,
    ) -> bool {
        self.confirm_readycheck_player(scope, player_id, message_id, Some(now))
    }

    /// Confirm a player who just joined, unless they explicitly withdrew.
    pub fn auto_confirm_readycheck_player(
        &self,
        scope: LobbyScope,
        player_id: UserId,
        message_id: MessageId,
    ) -> bool {
        self.confirm_readycheck_player(scope, player_id, message_id, None)
    }

    fn confirm_readycheck_player(
        &self,
        scope: LobbyScope,
        player_id: UserId,
        message_id: MessageId,
        manual_ready_at: Option<f64>,
    ) -> bool {
        let mut state = self.lock();
        let Some(scoped) = state.scopes.get_mut(&scope) else {
            return false;
        };
        let Some(generation) = current_generation(&mut scoped.readycheck, message_id) else {
            return false;
        };
        let withdrew = generation.declined.contains(&player_id);
        if !scoped.players.contains(&player_id) || (manual_ready_at.is_none() && withdrew) {
            return false;
        }
        if let Some(now) = manual_ready_at {
            scoped.manual_ready_at.insert(player_id, now);
        }
        generation.declined.remove(&player_id);
        generation.reacted.insert(player_id)
    }

    pub fn remove_readycheck_reaction(
        &self,
        scope: LobbyScope,
        player_id: UserId,
        message_id: MessageId,
    ) -> bool {
        let mut state = self.lock();
        let Some(scoped) = state.scopes.get_mut(&scope) else {
            return false;
        };
        let Some(generation) = current_generation(&mut scoped.readycheck, message_id) else {
            return false;
        };
        if !generation.reacted.remove(&player_id) {
            return false;
        }
        generation.declined.insert(player_id);
        scoped.manual_ready_at.remove(&player_id);
        true
    }

    /// Reconcile the ready check with the lobby's new roster. Returns `false`
    /// when `message_id` is no longer the current ready check.
    pub fn update_readycheck_data(
        &self,
        scope: LobbyScope,
        player_data: BTreeMap<UserId, ReadycheckPlayerData>,
        message_id: MessageId,
    ) -> bool {
        let mut state = self.lock();
        let Some(generation) = state
            .scopes
            .get_mut(&scope)
            .and_then(|scoped| current_generation(&mut scoped.readycheck, message_id))
        else {
            return false;
        };
        generation.set_roster(player_data.keys().copied().collect(), player_data);
        true
    }

    /// Atomically authorize and reserve/refresh a ready-check publication.
    /// Preconditions are evaluated before cooldown consumption.
    pub fn prepare_command(
        &self,
        request: ReadycheckCommandRequest,
        player_data: BTreeMap<UserId, ReadycheckPlayerData>,
    ) -> Result<ReadycheckCommandPlan, ReadycheckCommandFailure> {
        let mut state = self.lock();
        let token = state.next_token.wrapping_add(1);
        // Tokens are only compared for identity, so spending one on a refused
        // command is harmless.
        state.next_token = token;
        let scoped = state
            .scopes
            .get_mut(&request.scope)
            .ok_or(ReadycheckCommandFailure::NoLobby)?;
        if scoped.players.len() < request.minimum_players {
            return Err(ReadycheckCommandFailure::TooFewPlayers {
                minimum: request.minimum_players,
                current: scoped.players.len(),
            });
        }
        if !scoped.players.contains(&request.invoker_id) {
            return Err(ReadycheckCommandFailure::NotMember);
        }
        let thread_id = scoped.thread_id.ok_or(ReadycheckCommandFailure::NoThread)?;
        if scoped.pending_publication.is_some() {
            return Err(ReadycheckCommandFailure::PublicationInFlight);
        }
        if let Some(last_command_at) = scoped.last_command_at {
            let elapsed = request.now - last_command_at;
            if (0.0..READYCHECK_COOLDOWN_SECONDS).contains(&elapsed) {
                let remaining = (READYCHECK_COOLDOWN_SECONDS - elapsed).ceil().max(1.0) as u64;
                return Err(ReadycheckCommandFailure::Cooldown {
                    retry_after_seconds: remaining,
                });
            }
        }

        scoped.last_command_at = Some(request.now);
        let stale = scoped.readycheck.as_ref().is_some_and(|generation| {
            request.now - generation.created_at > READYCHECK_STALE_SECONDS
        });
        if let Some(generation) = scoped
            .readycheck
            .as_mut()
            .filter(|_| !stale && request.message_available)
        {
            let departed_confirmations = generation
                .reacted
                .difference(&scoped.players)
                .copied()
                .collect();
            generation.set_roster(scoped.players.clone(), player_data);
            generation.sweep_due_at = request.now + READYCHECK_SWEEP_SECONDS;
            generation.reminder_sent = false;
            if request.confirm_invoker {
                generation.reacted.insert(request.invoker_id);
                generation.declined.remove(&request.invoker_id);
            }
            return Ok(ReadycheckCommandPlan {
                mention_ids: scoped
                    .players
                    .difference(&generation.reacted)
                    .copied()
                    .collect(),
                publication: ReadycheckPublication::Refresh {
                    departed_confirmations,
                },
            });
        }

        let expected_message_id = scoped
            .readycheck
            .as_ref()
            .map(|generation| generation.message_id);
        scoped.pending_publication = Some(token);
        let manual_ready = scoped
            .players
            .iter()
            .copied()
            .filter(|player_id| scoped.recently_manually_ready(*player_id, request.now))
            .collect::<BTreeSet<_>>();
        let mention_ids = scoped
            .players
            .iter()
            .copied()
            .filter(|player_id| {
                (!request.confirm_invoker || *player_id != request.invoker_id)
                    && !manual_ready.contains(player_id)
                    && player_data
                        .get(player_id)
                        .is_none_or(|data| data.group != ReadinessGroup::Recent)
            })
            .collect();
        Ok(ReadycheckCommandPlan {
            mention_ids,
            publication: ReadycheckPublication::Post {
                permit: ReadycheckPermit {
                    token,
                    manual_ready,
                    scope: request.scope,
                    expected_message_id,
                    invoker_id: request.invoker_id,
                    confirm_invoker: request.confirm_invoker,
                },
                thread_id,
                stale_message: scoped
                    .readycheck
                    .as_ref()
                    .filter(|_| stale)
                    .map(|generation| (generation.channel_id, generation.message_id)),
            },
        })
    }

    /// Commit a newly delivered Discord message only if the publication
    /// reservation and predecessor generation still match.
    pub fn commit_publication(
        &self,
        permit: ReadycheckPermit,
        message_id: MessageId,
        channel_id: ChannelId,
        player_data: BTreeMap<UserId, ReadycheckPlayerData>,
        created_at: f64,
    ) -> CommitPublicationResult {
        let mut state = self.lock();
        let Some(scoped) = state.scopes.get_mut(&permit.scope) else {
            return CommitPublicationResult::StalePermit;
        };
        let current_message_id = scoped
            .readycheck
            .as_ref()
            .map(|generation| generation.message_id);
        if scoped.pending_publication != Some(permit.token)
            || current_message_id != permit.expected_message_id
        {
            return CommitPublicationResult::StalePermit;
        }
        let lobby_ids = scoped.players.clone();
        // Keep the eligibility decision used by the posted roster and pings,
        // while honoring anyone who withdrew during Discord delivery.
        let mut reacted = permit
            .manual_ready
            .into_iter()
            .filter(|id| lobby_ids.contains(id) && scoped.manual_ready_at.contains_key(id))
            .collect::<BTreeSet<_>>();
        for (player_id, data) in &player_data {
            if data.group == ReadinessGroup::Recent && lobby_ids.contains(player_id) {
                reacted.insert(*player_id);
            }
        }
        if permit.confirm_invoker && lobby_ids.contains(&permit.invoker_id) {
            reacted.insert(permit.invoker_id);
        }
        scoped.readycheck = Some(ReadycheckGeneration {
            message_id,
            channel_id,
            lobby_ids,
            player_data,
            reacted,
            declined: BTreeSet::new(),
            created_at,
            sweep_due_at: created_at + READYCHECK_SWEEP_SECONDS,
            reminder_sent: false,
            completion_notified: false,
        });
        scoped.pending_publication = None;
        CommitPublicationResult::Applied
    }

    /// The first poll at or after halfway offers the current unconfirmed roster.
    /// Acknowledge a successful delivery (or an empty roster) while holding
    /// the same scope operation lock used by refresh and expiry.
    #[must_use]
    pub fn due_reminder(&self, scope: LobbyScope, now: f64) -> Option<ReadycheckSweep> {
        self.due_roster(scope, |generation| {
            let deadline = generation.sweep_due_at;
            !generation.reminder_sent
                && (deadline - READYCHECK_SWEEP_SECONDS / 2.0..deadline).contains(&now)
        })
    }

    pub fn mark_reminder_sent(&self, scope: LobbyScope, message_id: MessageId) -> bool {
        self.lock()
            .scopes
            .get_mut(&scope)
            .and_then(|scoped| current_generation(&mut scoped.readycheck, message_id))
            .is_some_and(|generation| !std::mem::replace(&mut generation.reminder_sent, true))
    }

    /// The sweep owed by this scope's ready check, once its deadline has
    /// passed. The ready check stays live until [`Self::complete_sweep`] so a
    /// failed removal is retried.
    #[must_use]
    pub fn due_sweep(&self, scope: LobbyScope, now: f64) -> Option<ReadycheckSweep> {
        self.due_roster(scope, |generation| now >= generation.sweep_due_at)
    }

    fn due_roster(
        &self,
        scope: LobbyScope,
        is_due: impl FnOnce(&ReadycheckGeneration) -> bool,
    ) -> Option<ReadycheckSweep> {
        let state = self.lock();
        let scoped = state.scopes.get(&scope)?;
        let generation = scoped.readycheck.as_ref()?;
        if !is_due(generation) {
            return None;
        }
        Some(ReadycheckSweep {
            message_id: generation.message_id,
            channel_id: generation.channel_id,
            deadline_unix_seconds: generation.sweep_due_at as i64,
            unconfirmed: scoped
                .players
                .difference(&generation.reacted)
                .copied()
                .collect(),
        })
    }

    /// Retire the generation the sweep was read from, returning it for its
    /// final repaint. A retired ready check no longer accepts reactions or
    /// roster updates and cannot be refreshed.
    pub fn complete_sweep(
        &self,
        scope: LobbyScope,
        message_id: MessageId,
    ) -> Option<ReadycheckGeneration> {
        let mut state = self.lock();
        let scoped = state.scopes.get_mut(&scope)?;
        scoped
            .readycheck
            .take_if(|generation| generation.message_id == message_id)
    }

    /// Give up a permit whose message could not be posted. Does nothing once
    /// the permit has been committed. Intentionally leaves the cooldown engaged.
    pub fn abort_publication(&self, permit: &ReadycheckPermit) {
        if let Some(scoped) = self.lock().scopes.get_mut(&permit.scope) {
            scoped
                .pending_publication
                .take_if(|token| *token == permit.token);
        }
    }

    /// Exactly-once completion gate for the configured matchmaking quorum.
    /// Extra lobby seats do not force every spectator/overflow player to
    /// confirm before `/shuffle` becomes available.
    #[must_use]
    pub fn take_completion_notification_at_threshold(
        &self,
        scope: LobbyScope,
        message_id: MessageId,
        threshold: usize,
    ) -> bool {
        let mut state = self.lock();
        let Some(scoped) = state.scopes.get_mut(&scope) else {
            return false;
        };
        let Some(generation) = current_generation(&mut scoped.readycheck, message_id) else {
            return false;
        };
        let confirmed = scoped.players.intersection(&generation.reacted).count();
        if generation.completion_notified || threshold == 0 || confirmed < threshold {
            return false;
        }
        generation.completion_notified = true;
        true
    }

    /// Let a failed completion message be sent again, unless a newer ready
    /// check took over.
    pub fn release_completion_notification(
        &self,
        scope: LobbyScope,
        message_id: MessageId,
    ) -> bool {
        self.lock()
            .scopes
            .get_mut(&scope)
            .and_then(|scoped| current_generation(&mut scoped.readycheck, message_id))
            .is_some_and(|generation| std::mem::replace(&mut generation.completion_notified, false))
    }
}

#[cfg(test)]
#[path = "readycheck/tests.rs"]
mod tests;
