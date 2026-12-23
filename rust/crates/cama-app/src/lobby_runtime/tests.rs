use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::Notify;

use super::*;
use crate::embeds::LobbyPlayer;
use crate::lobby_service::PendingMatchState;

const GUILD: GuildId = GuildId(123);

fn scope(kind: LobbyKind) -> LobbyScope {
    LobbyScope::new(GUILD, kind)
}

fn users(ids: impl IntoIterator<Item = i64>) -> BTreeSet<UserId> {
    ids.into_iter().map(UserId).collect()
}

#[derive(Clone, Debug)]
struct FakePlayers {
    ratings: Arc<Mutex<BTreeMap<UserId, f64>>>,
    default_rating: f64,
}

impl Default for FakePlayers {
    fn default() -> Self {
        Self {
            ratings: Arc::new(Mutex::new(BTreeMap::new())),
            default_rating: 1_200.0,
        }
    }
}

impl FakePlayers {
    fn with_default_rating(default_rating: f64) -> Self {
        Self {
            default_rating,
            ..Self::default()
        }
    }
}

impl LobbyPlayerPort for FakePlayers {
    fn glicko_rating(&self, player_id: UserId, _guild_id: GuildId) -> Option<f64> {
        Some(
            self.ratings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&player_id)
                .copied()
                .unwrap_or(self.default_rating),
        )
    }

    fn get_by_ids(&self, player_ids: &[UserId], _scope: LobbyScope) -> Vec<LobbyPlayer> {
        player_ids
            .iter()
            .map(|player_id| LobbyPlayer::new(player_id.0, format!("Player{}", player_id.0)))
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct NoJoinPending;

impl PendingMatchPort for NoJoinPending {
    fn pending_match_for_player(
        &self,
        _guild_id: GuildId,
        _player_id: UserId,
    ) -> Option<PendingMatchState> {
        None
    }
}

#[derive(Debug, Default)]
struct IncrementingClock(AtomicI64);

impl LobbyClock for IncrementingClock {
    fn now_ns(&self) -> i64 {
        self.0.fetch_add(1_000_000_000, Ordering::Relaxed) + 1_000_000_000
    }
}

type TestRuntime = LobbyCommandRuntime<FakePlayers, NoJoinPending, IncrementingClock>;

fn runtime_with_rating(rating: f64) -> Arc<TestRuntime> {
    let service = Arc::new(LobbyService::new(
        FakePlayers::with_default_rating(rating),
        Some(NoJoinPending),
        IncrementingClock::default(),
        10,
        12,
    ));
    Arc::new(LobbyCommandRuntime::new(service))
}

fn runtime() -> Arc<TestRuntime> {
    runtime_with_rating(1_200.0)
}

fn open_lobby(runtime: &TestRuntime, kind: LobbyKind, creator: i64) {
    runtime
        .service
        .get_or_create_lobby(Some(UserId(creator)), scope(kind))
        .expect("create lobby");
}

fn seat(runtime: &TestRuntime, player_id: i64, kinds: &[LobbyKind]) {
    for kind in kinds {
        let outcome = runtime.service.join_lobby(UserId(player_id), scope(*kind));
        assert!(outcome.success, "join {kind:?} rejected: {outcome:?}");
    }
}

#[derive(Debug, Default)]
struct TransportState {
    closes: Vec<LobbyScope>,
    archives: Vec<(LobbyScope, ChannelId)>,
    unpins: Vec<(LobbyScope, Option<ChannelId>, Option<MessageId>, ChannelId)>,
    responses: Vec<String>,
    fail_cleanup: bool,
}

#[derive(Debug, Default)]
struct RecordingTransport {
    state: Mutex<TransportState>,
    close_started: Option<Arc<Notify>>,
    release_close: Option<Arc<Notify>>,
}

impl RecordingTransport {
    fn blocking_close(close_started: Arc<Notify>, release_close: Arc<Notify>) -> Self {
        Self {
            state: Mutex::new(TransportState::default()),
            close_started: Some(close_started),
            release_close: Some(release_close),
        }
    }

    fn state(&self) -> MutexGuard<'_, TransportState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl LobbyRuntimeTransport for RecordingTransport {
    async fn close_lobby_message(
        &self,
        scope: LobbyScope,
        _message_ids: &LobbyMessageIds,
        _reason: &str,
    ) -> Result<(), String> {
        self.state().closes.push(scope);
        if let Some(started) = &self.close_started {
            started.notify_one();
        }
        if let Some(release) = &self.release_close {
            release.notified().await;
        }
        if self.state().fail_cleanup {
            Err("close failed".to_owned())
        } else {
            Ok(())
        }
    }

    async fn archive_lobby_thread(
        &self,
        scope: LobbyScope,
        thread_id: ChannelId,
        _reason: &str,
    ) -> Result<(), String> {
        let mut state = self.state();
        state.archives.push((scope, thread_id));
        if state.fail_cleanup {
            Err("archive failed".to_owned())
        } else {
            Ok(())
        }
    }

    async fn unpin_lobby_message(
        &self,
        scope: LobbyScope,
        channel_id: Option<ChannelId>,
        message_id: Option<MessageId>,
        fallback_channel_id: ChannelId,
    ) -> Result<(), String> {
        let mut state = self.state();
        state
            .unpins
            .push((scope, channel_id, message_id, fallback_channel_id));
        if state.fail_cleanup {
            Err("unpin failed".to_owned())
        } else {
            Ok(())
        }
    }

    async fn respond_ephemerally(&self, content: &str) -> Result<(), String> {
        self.state().responses.push(content.to_owned());
        Ok(())
    }
}

#[derive(Debug, Default)]
struct PendingMatches(Mutex<Vec<ScopedPendingMatch>>);

impl PendingMatches {
    fn new(matches: Vec<ScopedPendingMatch>) -> Self {
        Self(Mutex::new(matches))
    }
}

#[async_trait]
impl ResetPendingMatchPort for PendingMatches {
    async fn pending_matches(&self, _guild_id: GuildId) -> Result<Vec<ScopedPendingMatch>, String> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone())
    }
}

#[derive(Clone, Copy, Debug)]
struct BrokenPendingGuard;

#[async_trait]
impl ResetPendingMatchPort for BrokenPendingGuard {
    async fn pending_matches(&self, _guild_id: GuildId) -> Result<Vec<ScopedPendingMatch>, String> {
        Err("database credentials must stay private".to_owned())
    }
}

fn pending(kind: Option<LobbyKind>, jump_url: Option<&str>) -> ScopedPendingMatch {
    ScopedPendingMatch {
        lobby_kind: kind,
        shuffle_message_jump_url: jump_url.map(str::to_owned),
    }
}

fn reset_request(
    user_id: i64,
    is_admin: bool,
    explicit_kind: Option<LobbyKind>,
) -> ResetLobbyRequest {
    ResetLobbyRequest {
        guild_id: GUILD,
        user_id: UserId(user_id),
        is_admin,
        explicit_kind,
        interaction_channel_id: ChannelId(456),
    }
}

async fn reset(
    runtime: &TestRuntime,
    request: ResetLobbyRequest,
    pending_matches: &dyn ResetPendingMatchPort,
    drafts: &dyn ActiveDraftPort,
    transport: &RecordingTransport,
) -> ResetLobbyOutcome {
    runtime
        .reset_lobby(&request, pending_matches, drafts, transport)
        .await
}

#[test]
fn test_readycheck_asks_which_lobby_when_the_caller_is_in_both() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 99);
    open_lobby(&runtime, LobbyKind::LowSkill, 99);
    seat(&runtime, 1, &[LobbyKind::Open, LobbyKind::LowSkill]);

    assert_eq!(
        runtime.select_readycheck_lobby(UserId(1), GUILD, None),
        Err(LobbySelectionError::Ambiguous)
    );
    assert_eq!(
        match runtime.select_readycheck_lobby(UserId(1), GUILD, None) {
            Err(LobbySelectionError::Ambiguous) => AMBIGUOUS_LOBBY_MESSAGE,
            _ => "wrong selection outcome",
        },
        AMBIGUOUS_LOBBY_MESSAGE
    );
}

#[test]
fn test_readycheck_accepts_an_explicit_lobby_from_a_dual_queued_caller() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 99);
    open_lobby(&runtime, LobbyKind::LowSkill, 99);
    seat(&runtime, 1, &[LobbyKind::Open, LobbyKind::LowSkill]);

    assert_eq!(
        runtime.select_readycheck_lobby(UserId(1), GUILD, Some(LobbyKind::LowSkill)),
        Ok(LobbyKind::LowSkill)
    );
}

#[test]
fn test_readycheck_still_infers_a_single_seat() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::LowSkill, 99);
    seat(&runtime, 1, &[LobbyKind::LowSkill]);

    assert_eq!(
        runtime.select_readycheck_lobby(UserId(1), GUILD, None),
        Ok(LobbyKind::LowSkill)
    );
}

#[tokio::test]
async fn test_resetlobby_allows_admin() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 99);
    seat(&runtime, 42, &[LobbyKind::Open]);
    seat(&runtime, 1, &[LobbyKind::Open]);
    let transport = RecordingTransport::default();

    let outcome = reset(&runtime, reset_request(1, true, None), &(), &(), &transport).await;

    assert!(matches!(outcome, ResetLobbyOutcome::Reset { .. }));
    assert_eq!(runtime.service.get_lobby(scope(LobbyKind::Open)), None);
    assert!(transport.state().responses[0].contains("All You Can Feed reset"));
}

#[tokio::test]
async fn test_resetlobby_allows_creator() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 7);
    seat(&runtime, 7, &[LobbyKind::Open]);

    let outcome = reset(
        &runtime,
        reset_request(7, false, None),
        &(),
        &(),
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(outcome, ResetLobbyOutcome::Reset { .. }));
    assert_eq!(runtime.service.get_lobby(scope(LobbyKind::Open)), None);
}

#[tokio::test]
async fn test_resetlobby_infers_creator_lowskill_membership() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 99);
    open_lobby(&runtime, LobbyKind::LowSkill, 7);
    seat(&runtime, 7, &[LobbyKind::LowSkill]);

    reset(
        &runtime,
        reset_request(7, false, None),
        &(),
        &(),
        &RecordingTransport::default(),
    )
    .await;

    assert_eq!(runtime.service.get_lobby(scope(LobbyKind::LowSkill)), None);
    assert!(runtime.service.get_lobby(scope(LobbyKind::Open)).is_some());
}

#[tokio::test]
async fn test_resetlobby_blocks_pending_match() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 99);
    seat(&runtime, 1, &[LobbyKind::Open]);
    let pending_matches = PendingMatches::new(vec![pending(None, Some("http://example.com"))]);

    let outcome = reset(
        &runtime,
        reset_request(1, true, None),
        &pending_matches,
        &(),
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(
        outcome,
        ResetLobbyOutcome::Refused {
            reason: ResetRefusal::PendingMatch,
            ..
        }
    ));
    assert!(runtime.service.get_lobby(scope(LobbyKind::Open)).is_some());
}

#[tokio::test]
async fn test_resetlobby_blocks_when_multiple_matches_are_pending() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 99);
    seat(&runtime, 1, &[LobbyKind::Open]);
    let pending_matches = PendingMatches::new(vec![
        pending(Some(LobbyKind::Open), Some("http://example.com/1")),
        pending(Some(LobbyKind::Open), Some("http://example.com/2")),
    ]);

    let outcome = reset(
        &runtime,
        reset_request(1, true, None),
        &pending_matches,
        &(),
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(
        outcome,
        ResetLobbyOutcome::Refused {
            reason: ResetRefusal::PendingMatch,
            ..
        }
    ));
    assert!(runtime.service.get_lobby(scope(LobbyKind::Open)).is_some());
}

#[tokio::test]
async fn test_resetlobby_ignores_pending_match_from_sibling_lobby() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::LowSkill, 7);
    seat(&runtime, 7, &[LobbyKind::LowSkill]);
    let pending_matches = PendingMatches::new(vec![pending(Some(LobbyKind::Open), None)]);

    let outcome = reset(
        &runtime,
        reset_request(7, false, None),
        &pending_matches,
        &(),
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(outcome, ResetLobbyOutcome::Reset { .. }));
    assert_eq!(runtime.service.get_lobby(scope(LobbyKind::LowSkill)), None);
}

#[tokio::test]
async fn test_resetlobby_ignores_active_draft_from_sibling_lobby() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::LowSkill, 7);
    seat(&runtime, 7, &[LobbyKind::LowSkill]);
    let drafts = DraftStateManager::default();
    drafts
        .create_draft(Some(GUILD.0), LobbyKind::Open)
        .expect("open draft");

    let outcome = reset(
        &runtime,
        reset_request(7, false, None),
        &(),
        &drafts,
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(outcome, ResetLobbyOutcome::Reset { .. }));
    assert_eq!(runtime.service.get_lobby(scope(LobbyKind::LowSkill)), None);
}

#[tokio::test]
async fn test_resetlobby_blocks_active_draft_from_same_lobby() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::LowSkill, 7);
    seat(&runtime, 7, &[LobbyKind::LowSkill]);
    let drafts = DraftStateManager::default();
    drafts
        .create_draft(Some(GUILD.0), LobbyKind::LowSkill)
        .expect("low-skill draft");

    let outcome = reset(
        &runtime,
        reset_request(7, false, None),
        &(),
        &drafts,
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(
        outcome,
        ResetLobbyOutcome::Refused {
            reason: ResetRefusal::ActiveDraft,
            ..
        }
    ));
    assert!(
        runtime
            .service
            .get_lobby(scope(LobbyKind::LowSkill))
            .is_some()
    );
}

#[tokio::test]
async fn test_resetlobby_blocks_in_flight_shuffle_from_same_lobby() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 7);
    seat(&runtime, 7, &[LobbyKind::Open]);
    assert!(
        runtime
            .service
            .reserve_lobby_players(&users([7]), scope(LobbyKind::Open))
    );

    let outcome = reset(
        &runtime,
        reset_request(7, false, None),
        &(),
        &(),
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(
        outcome,
        ResetLobbyOutcome::Refused {
            reason: ResetRefusal::InFlight,
            ..
        }
    ));
    assert!(runtime.service.get_lobby(scope(LobbyKind::Open)).is_some());
}

#[tokio::test]
async fn test_resetlobby_serializes_discord_cleanup_with_match_start() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 7);
    seat(&runtime, 7, &[LobbyKind::Open]);
    seat(&runtime, 8, &[LobbyKind::Open]);
    let close_started = Arc::new(Notify::new());
    let release_close = Arc::new(Notify::new());
    let transport = Arc::new(RecordingTransport::blocking_close(
        Arc::clone(&close_started),
        Arc::clone(&release_close),
    ));

    let reset_runtime = Arc::clone(&runtime);
    let reset_transport = Arc::clone(&transport);
    let reset_task = tokio::spawn(async move {
        reset_runtime
            .reset_lobby(
                &reset_request(7, false, None),
                &(),
                &(),
                reset_transport.as_ref(),
            )
            .await
    });
    close_started.notified().await;

    // A match start reserves while holding the same scope operation lock.
    let reserve_runtime = Arc::clone(&runtime);
    let mut reserve_task = tokio::spawn(async move {
        let lock = reserve_runtime.scope_operation_lock(scope(LobbyKind::Open));
        let _guard = lock.lock().await;
        reserve_runtime
            .service
            .reserve_lobby_players(&users([7, 8]), scope(LobbyKind::Open))
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut reserve_task)
            .await
            .is_err()
    );

    release_close.notify_one();
    let outcome = reset_task.await.expect("reset task");
    assert!(matches!(outcome, ResetLobbyOutcome::Reset { .. }));
    assert!(!reserve_task.await.expect("reserve task"));
    assert_eq!(runtime.service.get_lobby(scope(LobbyKind::Open)), None);
}

#[tokio::test]
async fn test_resetlobby_denies_non_admin_non_creator() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 5);
    seat(&runtime, 5, &[LobbyKind::Open]);
    seat(&runtime, 6, &[LobbyKind::Open]);

    let outcome = reset(
        &runtime,
        reset_request(6, false, None),
        &(),
        &(),
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(
        outcome,
        ResetLobbyOutcome::Refused {
            reason: ResetRefusal::PermissionDenied,
            ..
        }
    ));
    assert!(runtime.service.get_lobby(scope(LobbyKind::Open)).is_some());
}

#[tokio::test]
async fn test_resetlobby_new_lobby_is_empty() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 99);
    for player_id in [1, 2, 3] {
        seat(&runtime, player_id, &[LobbyKind::Open]);
    }
    assert_eq!(
        runtime
            .service
            .get_lobby(scope(LobbyKind::Open))
            .expect("lobby")
            .players
            .len(),
        3
    );

    reset(
        &runtime,
        reset_request(1, true, None),
        &(),
        &(),
        &RecordingTransport::default(),
    )
    .await;
    let new_lobby = runtime
        .service
        .get_or_create_lobby(Some(UserId(99)), scope(LobbyKind::Open))
        .expect("new lobby");

    assert!(new_lobby.players.is_empty());
}

#[tokio::test]
async fn test_abort_resets_lobby_message_id() {
    let runtime = runtime();
    let open = scope(LobbyKind::Open);
    open_lobby(&runtime, LobbyKind::Open, 99);
    for player_id in 1..=10 {
        seat(&runtime, player_id, &[LobbyKind::Open]);
    }
    assert!(
        runtime.service.set_lobby_message_ids(
            open,
            LobbyMessageIds {
                channel_id: Some(ChannelId(456)),
                message_id: Some(MessageId(12_345)),
                ..LobbyMessageIds::default()
            }
        ) == Ok(true)
    );
    assert_eq!(
        runtime
            .service
            .get_lobby(open)
            .and_then(|lobby| lobby.message_ids.message_id),
        Some(MessageId(12_345))
    );

    let outcome = reset(
        &runtime,
        reset_request(1, true, Some(LobbyKind::Open)),
        &(),
        &(),
        &RecordingTransport::default(),
    )
    .await;
    assert!(matches!(outcome, ResetLobbyOutcome::Reset { .. }));
    assert_eq!(
        runtime
            .service
            .get_lobby(open)
            .and_then(|lobby| lobby.message_ids.message_id),
        None
    );
    assert!(runtime.service.get_lobby(open).is_none());

    let fresh = runtime
        .service
        .get_or_create_lobby(Some(UserId(99)), open)
        .expect("create fresh lobby after abort/reset");
    assert!(fresh.players.is_empty());
    assert!(
        runtime.service.set_lobby_message_ids(
            open,
            LobbyMessageIds {
                channel_id: Some(ChannelId(456)),
                message_id: Some(MessageId(99_999)),
                ..LobbyMessageIds::default()
            }
        ) == Ok(true)
    );
    assert_eq!(
        runtime
            .service
            .get_lobby(open)
            .and_then(|lobby| lobby.message_ids.message_id),
        Some(MessageId(99_999))
    );
}

#[tokio::test]
async fn test_resetlobby_admin_can_reset_lobby_without_membership() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 99);
    seat(&runtime, 42, &[LobbyKind::Open]);

    let outcome = reset(
        &runtime,
        reset_request(1, true, Some(LobbyKind::Open)),
        &(),
        &(),
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(outcome, ResetLobbyOutcome::Reset { .. }));
    assert_eq!(runtime.service.get_lobby(scope(LobbyKind::Open)), None);
}

#[tokio::test]
async fn test_resetlobby_departed_creator_can_reset_with_choice() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 7);
    seat(&runtime, 42, &[LobbyKind::Open]);

    let outcome = reset(
        &runtime,
        reset_request(7, false, Some(LobbyKind::Open)),
        &(),
        &(),
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(outcome, ResetLobbyOutcome::Reset { .. }));
    assert_eq!(runtime.service.get_lobby(scope(LobbyKind::Open)), None);
}

#[tokio::test]
async fn test_resetlobby_choice_still_enforces_permissions() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 99);
    seat(&runtime, 42, &[LobbyKind::Open]);

    let outcome = reset(
        &runtime,
        reset_request(6, false, Some(LobbyKind::Open)),
        &(),
        &(),
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(
        outcome,
        ResetLobbyOutcome::Refused {
            reason: ResetRefusal::PermissionDenied,
            ..
        }
    ));
    assert!(runtime.service.get_lobby(scope(LobbyKind::Open)).is_some());
}

#[tokio::test]
async fn test_resetlobby_non_member_without_choice_gets_hint() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 99);
    seat(&runtime, 42, &[LobbyKind::Open]);

    let outcome = reset(
        &runtime,
        reset_request(1, true, None),
        &(),
        &(),
        &RecordingTransport::default(),
    )
    .await;

    assert!(matches!(
        outcome,
        ResetLobbyOutcome::Refused {
            reason: ResetRefusal::NoLobbySelection,
            ref content,
            ..
        } if content.contains("`lobby` option")
    ));
    assert!(runtime.service.get_lobby(scope(LobbyKind::Open)).is_some());
}

#[tokio::test]
async fn reset_cleanup_failures_are_reported_but_do_not_resurrect_the_lobby() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 7);
    seat(&runtime, 7, &[LobbyKind::Open]);
    assert!(
        runtime.service.set_lobby_message_ids(
            scope(LobbyKind::Open),
            LobbyMessageIds {
                message_id: Some(MessageId(10)),
                channel_id: Some(ChannelId(20)),
                thread_id: Some(ChannelId(30)),
                ..LobbyMessageIds::default()
            }
        ) == Ok(true)
    );
    let transport = RecordingTransport::default();
    transport.state().fail_cleanup = true;

    let outcome = reset(
        &runtime,
        reset_request(7, false, None),
        &(),
        &(),
        &transport,
    )
    .await;

    let ResetLobbyOutcome::Reset {
        publication_failures,
        ..
    } = outcome
    else {
        panic!("cleanup failures must remain fail-soft");
    };
    assert_eq!(publication_failures.len(), 3);
    assert_eq!(runtime.service.get_lobby(scope(LobbyKind::Open)), None);
    assert_eq!(transport.state().responses.len(), 1);
}

#[tokio::test]
async fn reset_fails_closed_when_the_pending_match_guard_errors() {
    let runtime = runtime();
    open_lobby(&runtime, LobbyKind::Open, 7);
    seat(&runtime, 7, &[LobbyKind::Open]);
    let transport = RecordingTransport::default();

    let outcome = reset(
        &runtime,
        reset_request(7, false, None),
        &BrokenPendingGuard,
        &(),
        &transport,
    )
    .await;

    assert!(matches!(
        outcome,
        ResetLobbyOutcome::Refused {
            reason: ResetRefusal::GuardFailure,
            ref content,
            ..
        } if content.contains("Could not verify pending matches")
            && !content.contains("credentials")
    ));
    assert!(runtime.service.get_lobby(scope(LobbyKind::Open)).is_some());
}

#[tokio::test]
async fn test_shuffle_locks_are_per_guild() {
    let runtime = runtime();
    let first = runtime.scope_operation_lock(LobbyScope::new(GuildId(11_111), LobbyKind::Open));
    let second = runtime.scope_operation_lock(LobbyScope::new(GuildId(22_222), LobbyKind::Open));
    assert!(!Arc::ptr_eq(&first, &second));

    let first_guard = first.lock().await;
    let second_guard = second
        .try_lock()
        .expect("another guild must remain independently acquirable");
    drop(second_guard);
    drop(first_guard);
}

#[tokio::test]
async fn test_get_shuffle_lock_creates_new_lock() {
    let runtime = runtime();
    let requested_scope = LobbyScope::new(GuildId(99_999), LobbyKind::Open);
    let first = runtime.scope_operation_lock(requested_scope);
    let second = runtime.scope_operation_lock(requested_scope);
    assert!(Arc::ptr_eq(&first, &second));
    assert!(first.try_lock().is_ok());
}

#[tokio::test]
async fn test_shuffle_locks_are_per_lobby_kind() {
    let runtime = runtime();
    let open = runtime.scope_operation_lock(scope(LobbyKind::Open));
    let low_skill = runtime.scope_operation_lock(scope(LobbyKind::LowSkill));
    assert!(!Arc::ptr_eq(&open, &low_skill));

    let open_guard = open.lock().await;
    assert!(low_skill.try_lock().is_ok());
    drop(open_guard);
}

#[tokio::test]
async fn test_creation_lock_prevents_race_condition() {
    let runtime = runtime();
    let target = LobbyScope::new(GuildId(55_001), LobbyKind::Open);
    let first_inside = Arc::new(Notify::new());
    let first_may_finish = Arc::new(Notify::new());
    let creation_count = Arc::new(AtomicUsize::new(0));

    let first_runtime = Arc::clone(&runtime);
    let first_inside_signal = Arc::clone(&first_inside);
    let first_release = Arc::clone(&first_may_finish);
    let first_count = Arc::clone(&creation_count);
    let first = tokio::spawn(async move {
        let lock = first_runtime.scope_operation_lock(target);
        let _guard = lock.lock().await;
        assert!(first_runtime.service.get_lobby(target).is_none());
        first_inside_signal.notify_one();
        first_release.notified().await;
        first_runtime
            .service
            .get_or_create_lobby(Some(UserId(1)), target)
            .expect("first creator");
        first_count.fetch_add(1, Ordering::SeqCst);
        "created"
    });

    first_inside.notified().await;
    let second_runtime = Arc::clone(&runtime);
    let second_count = Arc::clone(&creation_count);
    let second = tokio::spawn(async move {
        let lock = second_runtime.scope_operation_lock(target);
        let _guard = lock.lock().await;
        if second_runtime.service.get_lobby(target).is_some() {
            return "existing";
        }
        second_runtime
            .service
            .get_or_create_lobby(Some(UserId(2)), target)
            .expect("second creator");
        second_count.fetch_add(1, Ordering::SeqCst);
        "created"
    });
    tokio::task::yield_now().await;
    first_may_finish.notify_one();

    let results = [first.await.unwrap(), second.await.unwrap()];
    assert_eq!(creation_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| **result == "created")
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|result| **result == "existing")
            .count(),
        1
    );
}

#[tokio::test]
async fn test_lock_serializes_access() {
    let runtime = runtime();
    let target = LobbyScope::new(GuildId(55_002), LobbyKind::Open);
    let order = Arc::new(Mutex::new(Vec::new()));
    let first_inside = Arc::new(Notify::new());
    let first_may_finish = Arc::new(Notify::new());

    let first_runtime = Arc::clone(&runtime);
    let first_order = Arc::clone(&order);
    let first_signal = Arc::clone(&first_inside);
    let first_release = Arc::clone(&first_may_finish);
    let first = tokio::spawn(async move {
        let lock = first_runtime.scope_operation_lock(target);
        let _guard = lock.lock().await;
        first_order.lock().unwrap().push("task1_start");
        first_signal.notify_one();
        first_release.notified().await;
        first_order.lock().unwrap().push("task1_end");
    });

    first_inside.notified().await;
    let second_runtime = Arc::clone(&runtime);
    let second_order = Arc::clone(&order);
    let second = tokio::spawn(async move {
        let lock = second_runtime.scope_operation_lock(target);
        let _guard = lock.lock().await;
        let mut order = second_order.lock().unwrap();
        order.push("task2_start");
        order.push("task2_end");
    });
    tokio::task::yield_now().await;
    first_may_finish.notify_one();
    first.await.unwrap();
    second.await.unwrap();

    assert_eq!(
        *order.lock().unwrap(),
        ["task1_start", "task1_end", "task2_start", "task2_end"]
    );
}

#[tokio::test]
async fn test_lock_property_returns_same_instance() {
    let runtime = runtime();
    let target = LobbyScope::new(GuildId(55_003), LobbyKind::Open);
    let first = runtime.scope_operation_lock(target);
    let second = runtime.scope_operation_lock(target);
    assert!(Arc::ptr_eq(&first, &second));
}

#[tokio::test]
async fn test_creation_locks_are_per_guild() {
    let runtime = runtime();
    let first = runtime.scope_operation_lock(LobbyScope::new(GuildId(1), LobbyKind::Open));
    let first_again = runtime.scope_operation_lock(LobbyScope::new(GuildId(1), LobbyKind::Open));
    let second = runtime.scope_operation_lock(LobbyScope::new(GuildId(2), LobbyKind::Open));
    assert!(Arc::ptr_eq(&first, &first_again));
    assert!(!Arc::ptr_eq(&first, &second));
}

#[tokio::test]
async fn test_multiple_concurrent_calls_only_one_creates() {
    let runtime = runtime();
    let target = LobbyScope::new(GuildId(55_004), LobbyKind::Open);
    let creation_count = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for user_id in 1..=5 {
        let runtime = Arc::clone(&runtime);
        let creation_count = Arc::clone(&creation_count);
        tasks.push(tokio::spawn(async move {
            let lock = runtime.scope_operation_lock(target);
            let _guard = lock.lock().await;
            if runtime.service.get_lobby(target).is_some() {
                return "existing";
            }
            tokio::task::yield_now().await;
            runtime
                .service
                .get_or_create_lobby(Some(UserId(user_id)), target)
                .expect("create lobby");
            creation_count.fetch_add(1, Ordering::SeqCst);
            "created"
        }));
    }
    let mut results = Vec::new();
    for task in tasks {
        results.push(task.await.unwrap());
    }

    assert_eq!(creation_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| **result == "created")
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|result| **result == "existing")
            .count(),
        4
    );
}

fn queued_lobby(created_at: &str, joined_at: &[&str]) -> LobbySnapshot {
    let instant = |value: &str| value.parse::<DateTime<Utc>>().expect("RFC 3339 instant");
    let players = users(1..=i64::try_from(joined_at.len()).expect("small roster"));
    #[allow(clippy::cast_precision_loss)]
    let player_join_times = players
        .iter()
        .copied()
        .zip(
            joined_at
                .iter()
                .map(|value| instant(value).timestamp() as f64),
        )
        .collect();
    LobbySnapshot {
        scope: scope(LobbyKind::Open),
        created_by: Some(UserId(1)),
        created_at_ns: instant(created_at)
            .timestamp_nanos_opt()
            .expect("representable instant"),
        players,
        player_join_times,
        message_ids: LobbyMessageIds::default(),
    }
}

#[test]
fn lobby_is_left_over_from_six_am_eastern_in_winter_and_summer() {
    for (created, before, at_reset) in [
        (
            "2026-01-15T03:00:00Z",
            "2026-01-15T10:59:59Z",
            "2026-01-15T11:00:00Z",
        ),
        (
            "2026-07-15T03:00:00Z",
            "2026-07-15T09:59:59Z",
            "2026-07-15T10:00:00Z",
        ),
    ] {
        let lobby = queued_lobby(created, &[created]);
        assert!(!is_left_over_from_last_night(
            &lobby,
            before.parse().unwrap()
        ));
        assert!(is_left_over_from_last_night(
            &lobby,
            at_reset.parse().unwrap()
        ));
    }
}

#[test]
fn late_reset_keeps_lobbies_with_a_join_or_creation_after_the_reset() {
    let now = "2026-01-15T20:00:00Z".parse().unwrap();
    let night = "2026-01-15T03:00:00Z";
    let morning = "2026-01-15T15:00:00Z";
    assert!(is_left_over_from_last_night(
        &queued_lobby(night, &[night, night]),
        now
    ));
    assert!(is_left_over_from_last_night(&queued_lobby(night, &[]), now));
    assert!(!is_left_over_from_last_night(
        &queued_lobby(night, &[night, morning]),
        now
    ));
    assert!(!is_left_over_from_last_night(
        &queued_lobby(morning, &[]),
        now
    ));
}
