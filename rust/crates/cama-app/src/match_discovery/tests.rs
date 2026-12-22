use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use super::*;

const GUILD: GuildId = GuildId(86_753_090);
const MATCH_TIME: i64 = 1_705_320_000;

type ParticipantRows = BTreeMap<(GuildId, InternalMatchId), Vec<InternalParticipant>>;
type SteamIdRows = BTreeMap<(GuildId, UserId), Vec<SteamId>>;
type SteamIdCalls = Vec<(Vec<UserId>, GuildId)>;
type OpenSkillCalls = Vec<(InternalMatchId, Option<GuildId>)>;
type SteamIdBulkLinkCalls = Vec<Vec<(UserId, SteamId)>>;

#[derive(Clone, Default)]
struct FakeMatchRepository {
    gc: Arc<Mutex<Option<String>>>,
    previous: Arc<Mutex<Option<String>>>,
    matches: Arc<Mutex<BTreeMap<(GuildId, InternalMatchId), InternalMatch>>>,
    participants: Arc<Mutex<ParticipantRows>>,
    point_match_calls: Arc<AtomicUsize>,
    point_participant_calls: Arc<AtomicUsize>,
    bulk_participant_calls: Arc<AtomicUsize>,
    valve_owners: Arc<Mutex<BTreeMap<(GuildId, ValveMatchId), InternalMatchId>>>,
    discovery_attempts: Arc<Mutex<Vec<DiscoveryAttemptRecord>>>,
}

impl FakeMatchRepository {
    fn insert(
        &self,
        guild_id: GuildId,
        internal_match: InternalMatch,
        participants: Vec<InternalParticipant>,
    ) {
        let match_id = internal_match.match_id;
        self.matches
            .lock()
            .expect("matches lock")
            .insert((guild_id, match_id), internal_match);
        self.participants
            .lock()
            .expect("participants lock")
            .insert((guild_id, match_id), participants);
    }

    fn claim_valve_match(
        &self,
        guild_id: GuildId,
        valve_match_id: ValveMatchId,
        internal_match_id: InternalMatchId,
    ) {
        self.valve_owners
            .lock()
            .expect("valve owners lock")
            .insert((guild_id, valve_match_id), internal_match_id);
    }
}

impl MatchDiscoveryReadPort for FakeMatchRepository {
    fn gc_statistics(
        &self,
        _: InternalMatchId,
        guild: GuildId,
    ) -> Result<Option<String>, DiscoveryPortError> {
        Ok(if guild == GUILD {
            self.gc.lock().unwrap().clone()
        } else {
            None
        })
    }
    fn enrichment_payload(
        &self,
        _: InternalMatchId,
        _: GuildId,
    ) -> Result<Option<String>, DiscoveryPortError> {
        Ok(self.previous.lock().unwrap().clone())
    }
    fn get_match(
        &self,
        match_id: InternalMatchId,
        guild_id: GuildId,
    ) -> Result<Option<InternalMatch>, DiscoveryPortError> {
        self.point_match_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .matches
            .lock()
            .expect("matches lock")
            .get(&(guild_id, match_id))
            .cloned())
    }

    fn get_match_participants(
        &self,
        match_id: InternalMatchId,
        guild_id: GuildId,
    ) -> Result<Vec<InternalParticipant>, DiscoveryPortError> {
        self.point_participant_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .participants
            .lock()
            .expect("participants lock")
            .get(&(guild_id, match_id))
            .cloned()
            .unwrap_or_default())
    }

    fn get_matches_without_enrichment(
        &self,
        guild_id: GuildId,
        _limit: usize,
    ) -> Result<Vec<InternalMatch>, DiscoveryPortError> {
        Ok(self
            .matches
            .lock()
            .expect("matches lock")
            .iter()
            .filter(|((row_guild, _), _)| *row_guild == guild_id)
            .map(|(_, internal_match)| internal_match.clone())
            .collect())
    }

    fn get_match_participants_bulk(
        &self,
        match_ids: &[InternalMatchId],
        guild_id: GuildId,
    ) -> Result<BTreeMap<InternalMatchId, Vec<InternalParticipant>>, DiscoveryPortError> {
        self.bulk_participant_calls.fetch_add(1, Ordering::SeqCst);
        let participants = self.participants.lock().expect("participants lock");
        Ok(match_ids
            .iter()
            .map(|match_id| {
                (
                    *match_id,
                    participants
                        .get(&(guild_id, *match_id))
                        .cloned()
                        .unwrap_or_default(),
                )
            })
            .collect())
    }

    fn match_id_for_valve_match(
        &self,
        valve_match_id: ValveMatchId,
        guild_id: GuildId,
    ) -> Result<Option<InternalMatchId>, DiscoveryPortError> {
        Ok(self
            .valve_owners
            .lock()
            .expect("valve owners lock")
            .get(&(guild_id, valve_match_id))
            .copied())
    }

    fn record_discovery_attempt(
        &self,
        record: &DiscoveryAttemptRecord,
    ) -> Result<(), DiscoveryPortError> {
        self.discovery_attempts
            .lock()
            .expect("discovery attempts lock")
            .push(record.clone());
        Ok(())
    }
}

#[derive(Clone, Default)]
struct FakePlayerRepository {
    steam_ids: Arc<Mutex<SteamIdRows>>,
    calls: Arc<Mutex<SteamIdCalls>>,
}

impl FakePlayerRepository {
    fn link(&self, guild_id: GuildId, discord_id: UserId, steam_ids: Vec<SteamId>) {
        self.steam_ids
            .lock()
            .expect("steam lock")
            .insert((guild_id, discord_id), steam_ids);
    }
}

impl PlayerSteamIdPort for FakePlayerRepository {
    fn get_steam_ids_bulk(
        &self,
        discord_ids: &[UserId],
        guild_id: GuildId,
    ) -> Result<BTreeMap<UserId, Vec<SteamId>>, DiscoveryPortError> {
        self.calls
            .lock()
            .expect("calls lock")
            .push((discord_ids.to_vec(), guild_id));
        let steam_ids = self.steam_ids.lock().expect("steam lock");
        Ok(discord_ids
            .iter()
            .map(|discord_id| {
                (
                    *discord_id,
                    steam_ids
                        .get(&(guild_id, *discord_id))
                        .cloned()
                        .unwrap_or_default(),
                )
            })
            .collect())
    }
}

type HistoryResponse = Result<Option<Vec<PlayerHistoryMatch>>, DiscoveryPortError>;
type DetailResponse = Result<Option<OpenDotaMatchDetails>, DiscoveryPortError>;

#[derive(Default)]
struct ApiGate {
    blocked: bool,
    entered: bool,
}

#[derive(Clone, Default)]
struct FakeOpenDota {
    histories: Arc<Mutex<BTreeMap<SteamId, VecDeque<HistoryResponse>>>>,
    default_history: Arc<Mutex<Option<HistoryResponse>>>,
    details: Arc<Mutex<BTreeMap<ValveMatchId, VecDeque<DetailResponse>>>>,
    history_calls: Arc<Mutex<Vec<SteamId>>>,
    detail_calls: Arc<Mutex<Vec<ValveMatchId>>>,
    parse_requests: Arc<Mutex<Vec<ValveMatchId>>>,
    gate: Arc<(Mutex<ApiGate>, Condvar)>,
}

impl FakeOpenDota {
    fn set_history(&self, steam_id: SteamId, responses: Vec<HistoryResponse>) {
        self.histories
            .lock()
            .expect("histories lock")
            .insert(steam_id, responses.into());
    }

    fn set_default_history(&self, response: HistoryResponse) {
        *self.default_history.lock().expect("default history lock") = Some(response);
    }

    fn set_details(&self, match_id: ValveMatchId, responses: Vec<DetailResponse>) {
        self.details
            .lock()
            .expect("details lock")
            .insert(match_id, responses.into());
    }

    fn history_call_count(&self) -> usize {
        self.history_calls.lock().expect("history calls lock").len()
    }

    fn detail_call_count(&self) -> usize {
        self.detail_calls.lock().expect("detail calls lock").len()
    }

    fn block_histories(&self) {
        let (gate, _) = &*self.gate;
        gate.lock().expect("gate lock").blocked = true;
    }

    fn wait_until_history_entered(&self) {
        let (gate, condition) = &*self.gate;
        let mut state = gate.lock().expect("gate lock");
        while !state.entered {
            state = condition.wait(state).expect("gate wait");
        }
    }

    fn release_histories(&self) {
        let (gate, condition) = &*self.gate;
        let mut state = gate.lock().expect("gate lock");
        state.blocked = false;
        condition.notify_all();
    }
}

impl OpenDotaDiscoveryPort for FakeOpenDota {
    fn player_matches(
        &self,
        steam_id: SteamId,
        limit: usize,
    ) -> Result<Option<Vec<PlayerHistoryMatch>>, DiscoveryPortError> {
        assert_eq!(limit, 100);
        self.history_calls
            .lock()
            .expect("history calls lock")
            .push(steam_id);
        let (gate, condition) = &*self.gate;
        let mut gate_state = gate.lock().expect("gate lock");
        if gate_state.blocked {
            gate_state.entered = true;
            condition.notify_all();
            while gate_state.blocked {
                gate_state = condition.wait(gate_state).expect("gate wait");
            }
        }
        drop(gate_state);

        if let Some(queue) = self
            .histories
            .lock()
            .expect("histories lock")
            .get_mut(&steam_id)
            && let Some(response) = queue.pop_front()
        {
            return response;
        }
        self.default_history
            .lock()
            .expect("default history lock")
            .clone()
            .unwrap_or(Ok(Some(Vec::new())))
    }

    fn match_details(
        &self,
        match_id: ValveMatchId,
    ) -> Result<Option<OpenDotaMatchDetails>, DiscoveryPortError> {
        self.detail_calls
            .lock()
            .expect("detail calls lock")
            .push(match_id);
        self.details
            .lock()
            .expect("details lock")
            .get_mut(&match_id)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| {
                Ok(Some(roster(
                    match_id,
                    (1..=10).map(|id| SteamId(id + 1_000)),
                )))
            })
    }

    fn request_parse(&self, match_id: ValveMatchId) -> Result<(), DiscoveryPortError> {
        self.parse_requests
            .lock()
            .expect("parse requests lock")
            .push(match_id);
        Ok(())
    }
}

#[derive(Clone)]
struct FakeEnrichment {
    requests: Arc<Mutex<Vec<DiscoveryEnrichmentRequest>>>,
    outcome: Arc<Mutex<DiscoveryEnrichmentOutcome>>,
}

impl Default for FakeEnrichment {
    fn default() -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            outcome: Arc::new(Mutex::new(DiscoveryEnrichmentOutcome {
                success: true,
                validation_error: None,
            })),
        }
    }
}

impl DiscoveryEnrichmentPort for FakeEnrichment {
    fn enrich_match(
        &self,
        request: DiscoveryEnrichmentRequest,
    ) -> Result<DiscoveryEnrichmentOutcome, DiscoveryPortError> {
        self.requests
            .lock()
            .expect("enrichment requests lock")
            .push(request);
        Ok(self.outcome.lock().expect("outcome lock").clone())
    }
}

#[derive(Clone, Default)]
struct FakeClock {
    now: Arc<AtomicI64>,
    sleeps: Arc<Mutex<Vec<Duration>>>,
}

impl DiscoveryClock for FakeClock {
    fn now_epoch_seconds(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }

    fn sleep(&self, duration: Duration) {
        self.sleeps.lock().expect("sleeps lock").push(duration);
    }
}

type TestService = MatchDiscoveryService<
    FakeMatchRepository,
    FakePlayerRepository,
    FakeOpenDota,
    FakeEnrichment,
    FakeClock,
>;

fn participants() -> Vec<InternalParticipant> {
    (1..=10)
        .map(|discord_id| InternalParticipant {
            discord_id: UserId(discord_id),
            side: if discord_id <= 5 {
                TeamSide::Radiant
            } else {
                TeamSide::Dire
            },
        })
        .collect()
}

fn internal_match(match_id: i64, timestamp: i64) -> InternalMatch {
    InternalMatch {
        match_id: InternalMatchId(match_id),
        match_date: MatchTimeValue::Unix(timestamp as f64),
        winning_team: TeamSide::Radiant,
    }
}

fn setup_single() -> (
    TestService,
    FakeMatchRepository,
    FakePlayerRepository,
    FakeOpenDota,
    FakeEnrichment,
    FakeClock,
) {
    let matches = FakeMatchRepository::default();
    matches.insert(GUILD, internal_match(1, MATCH_TIME), participants());
    let players = FakePlayerRepository::default();
    for discord_id in 1..=10 {
        players.link(GUILD, UserId(discord_id), vec![SteamId(discord_id + 1_000)]);
    }
    let api = FakeOpenDota::default();
    let enrichment = FakeEnrichment::default();
    let clock = FakeClock::default();
    clock.now.store(MATCH_TIME + 1_000, Ordering::SeqCst);
    let service = MatchDiscoveryService::new(
        matches.clone(),
        players.clone(),
        api.clone(),
        enrichment.clone(),
        clock.clone(),
    );
    (service, matches, players, api, enrichment, clock)
}

fn history(match_id: i64, timestamp: i64) -> Vec<PlayerHistoryMatch> {
    vec![PlayerHistoryMatch {
        match_id: ValveMatchId(match_id),
        start_time: timestamp,
    }]
}

fn shared_batch() -> (
    TestService,
    FakeMatchRepository,
    FakePlayerRepository,
    FakeOpenDota,
    FakeEnrichment,
    FakeClock,
) {
    let (service, matches, players, api, enrichment, clock) = setup_single();
    matches.insert(
        GUILD,
        internal_match(2, MATCH_TIME + 86_400),
        participants(),
    );
    api.set_default_history(Ok(Some(vec![
        PlayerHistoryMatch {
            match_id: ValveMatchId(9_001),
            start_time: MATCH_TIME,
        },
        PlayerHistoryMatch {
            match_id: ValveMatchId(9_002),
            start_time: MATCH_TIME + 86_400,
        },
    ])));
    (service, matches, players, api, enrichment, clock)
}

/// A Radiant win with these accounts in slot order.
pub(crate) fn roster(
    match_id: ValveMatchId,
    account_ids: impl IntoIterator<Item = SteamId>,
) -> OpenDotaMatchDetails {
    OpenDotaMatchDetails {
        match_id,
        duration_seconds: 0,
        radiant_win: true,
        radiant_score: 0,
        dire_score: 0,
        game_mode: 0,
        radiant_captain: None,
        dire_captain: None,
        comeback: None,
        throw_amount: None,
        raw_payload: None,
        players: (0_u16..5)
            .chain(128..133)
            .zip(account_ids)
            .map(|(player_slot, account_id)| OpenDotaPlayer {
                account_id: Some(account_id),
                player_slot: Some(player_slot),
                ..OpenDotaPlayer::default()
            })
            .collect(),
    }
}

#[test]
fn test_discover_match_high_confidence() {
    let (service, _, _, api, _, _) = setup_single();
    api.set_default_history(Ok(Some(history(99_999, MATCH_TIME + 60))));

    let result = service.discover_match(InternalMatchId(1), Some(GUILD), true);

    assert_eq!(result.status, DiscoveryStatus::Discovered);
    assert_eq!(result.valve_match_id, Some(ValveMatchId(99_999)));
    assert_eq!(result.confidence, Some(1.0));
    assert_eq!(result.player_count, 10);
}

#[test]
fn test_discovery_stops_after_anchor_when_details_validate_roster() {
    let (service, _, _, api, _, _) = setup_single();
    api.set_default_history(Ok(Some(history(99_999, MATCH_TIME))));
    api.set_details(
        ValveMatchId(99_999),
        vec![Ok(Some(roster(
            ValveMatchId(99_999),
            (1..=10).map(|id| SteamId(id + 1_000)),
        )))],
    );

    let result = service.discover_match(InternalMatchId(1), Some(GUILD), true);

    assert_eq!(result.status, DiscoveryStatus::Discovered);
    assert_eq!(result.player_count, 10);
    assert_eq!(api.history_call_count(), 1);
    assert_eq!(api.detail_call_count(), 1);
}

#[test]
fn test_discovery_reuses_validated_details_during_enrichment() {
    let (service, _, _, api, enrichment, _) = setup_single();
    api.set_default_history(Ok(Some(history(99_999, MATCH_TIME))));
    let details = roster(ValveMatchId(99_999), (1..=10).map(|id| SteamId(id + 1_000)));
    api.set_details(ValveMatchId(99_999), vec![Ok(Some(details.clone()))]);

    let result = service.discover_match(InternalMatchId(1), Some(GUILD), false);

    assert_eq!(result.status, DiscoveryStatus::Discovered);
    assert_eq!(api.detail_call_count(), 1);
    let requests = enrichment.requests.lock().expect("requests lock");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].source, EnrichmentSource::Auto);
    assert_eq!(requests[0].confidence, Some(1.0));
    assert_eq!(requests[0].validated_details.as_ref(), Some(&details));
}

#[test]
fn test_validated_candidate_not_replaced_by_unvalidated_naive_count() {
    let (service, _, _, api, _, _) = setup_single();
    api.set_default_history(Ok(Some(vec![
        PlayerHistoryMatch {
            match_id: ValveMatchId(99_999),
            start_time: MATCH_TIME,
        },
        PlayerHistoryMatch {
            match_id: ValveMatchId(88_888),
            start_time: MATCH_TIME - 1_800,
        },
    ])));
    let mut wrong_winner = roster(ValveMatchId(99_999), (1..=10).map(|id| SteamId(id + 1_000)));
    wrong_winner.radiant_win = false;
    api.set_details(ValveMatchId(99_999), vec![Ok(Some(wrong_winner))]);
    let mut correct = roster(ValveMatchId(88_888), (1..=10).map(|id| SteamId(id + 1_000)));
    correct.duration_seconds = 1_800;
    api.set_details(ValveMatchId(88_888), vec![Ok(Some(correct))]);

    let result = service.discover_match(InternalMatchId(1), Some(GUILD), true);

    assert_eq!(result.status, DiscoveryStatus::Discovered);
    assert_eq!(result.valve_match_id, Some(ValveMatchId(88_888)));
    assert_eq!(result.player_count, 10);
}

#[test]
fn test_discover_match_low_confidence_skipped() {
    let (service, matches, _, api, _, _) = setup_single();
    for id in 1..=5 {
        api.set_history(
            SteamId(id + 1_000),
            vec![Ok(Some(history(99_999, MATCH_TIME)))],
        );
    }
    api.set_details(
        ValveMatchId(99_999),
        vec![Ok(Some(roster(
            ValveMatchId(99_999),
            (1..=5).map(|id| SteamId(id + 1_000)),
        )))],
    );

    let result = service.discover_match(InternalMatchId(1), Some(GUILD), true);

    assert_eq!(result.status, DiscoveryStatus::LowConfidence);
    assert_eq!(result.confidence, Some(0.5));
    assert_eq!(result.player_count, 5);
    let attempts = matches
        .discovery_attempts
        .lock()
        .expect("discovery attempts lock");
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, DiscoveryStatus::LowConfidence);
    assert!(attempts[0].diagnostics_json.contains("roster_rejected"));
    assert!(attempts[0].diagnostics_json.contains("99999"));
}

#[test]
fn discovery_rejects_nine_of_ten_players() {
    let (service, _, _, api, enrichment, _) = setup_single();
    api.set_default_history(Ok(Some(history(99_999, MATCH_TIME))));
    api.set_details(
        ValveMatchId(99_999),
        vec![Ok(Some(roster(
            ValveMatchId(99_999),
            (1..=9).map(|id| SteamId(id + 1_000)),
        )))],
    );

    let result = service.discover_match(InternalMatchId(1), Some(GUILD), false);

    assert_eq!(result.status, DiscoveryStatus::LowConfidence);
    assert_eq!(result.player_count, 9);
    assert!(
        enrichment
            .requests
            .lock()
            .expect("requests lock")
            .is_empty()
    );
}

#[test]
fn discovery_skips_a_valve_id_owned_by_another_internal_match() {
    let (service, matches, _, api, _, _) = setup_single();
    matches.claim_valve_match(GUILD, ValveMatchId(99_999), InternalMatchId(2));
    api.set_default_history(Ok(Some(vec![
        PlayerHistoryMatch {
            match_id: ValveMatchId(99_999),
            start_time: MATCH_TIME,
        },
        PlayerHistoryMatch {
            match_id: ValveMatchId(88_888),
            start_time: MATCH_TIME - 60,
        },
    ])));

    let result = service.discover_match(InternalMatchId(1), Some(GUILD), true);

    assert_eq!(result.status, DiscoveryStatus::Discovered);
    assert_eq!(result.valve_match_id, Some(ValveMatchId(88_888)));
    let attempts = matches
        .discovery_attempts
        .lock()
        .expect("discovery attempts lock");
    assert!(attempts[0].diagnostics_json.contains("duplicate_rejected"));
}

#[test]
fn test_discover_match_not_enough_steam_ids() {
    let (service, _, players, api, _, _) = setup_single();
    for id in 4..=10 {
        players.link(GUILD, UserId(id), Vec::new());
    }

    let result = service.discover_match(InternalMatchId(1), Some(GUILD), true);

    assert_eq!(result.status, DiscoveryStatus::NoSteamIds);
    assert_eq!(result.players_with_steam_id, 3);
    assert_eq!(api.history_call_count(), 0);
}

#[test]
fn test_discover_match_outside_time_window() {
    let (service, _, _, api, _, _) = setup_single();
    api.set_default_history(Ok(Some(history(99_999, MATCH_TIME + 5 * 3_600))));

    let result = service.discover_match(InternalMatchId(1), Some(GUILD), true);

    assert_eq!(result.status, DiscoveryStatus::NoCandidates);
}

#[test]
fn test_discover_match_dry_run_no_enrichment() {
    let (service, _, _, api, enrichment, _) = setup_single();
    api.set_default_history(Ok(Some(history(99_999, MATCH_TIME))));

    let result = service.discover_match(InternalMatchId(1), Some(GUILD), true);

    assert_eq!(result.status, DiscoveryStatus::Discovered);
    assert!(
        enrichment
            .requests
            .lock()
            .expect("requests lock")
            .is_empty()
    );
}

#[test]
fn test_discover_all_matches() {
    let (service, matches, players, _, _, _) = setup_single();
    matches.insert(
        GUILD,
        internal_match(2, MATCH_TIME + 86_400),
        participants(),
    );
    for id in 4..=10 {
        players.link(GUILD, UserId(id), Vec::new());
    }

    let result = service.discover_all_matches(Some(GUILD), true);

    assert_eq!(result.total_unenriched, 2);
    assert_eq!(result.skipped_no_steam_ids, 2);
    assert_eq!(result.discovered, 0);
}

#[test]
fn test_discover_all_matches_reuses_shared_player_histories() {
    let (service, matches, players, api, _, _) = shared_batch();

    let result = service.discover_all_matches(Some(GUILD), true);

    assert_eq!(result.discovered, 2);
    assert_eq!(api.history_call_count(), 1);
    assert_eq!(matches.bulk_participant_calls.load(Ordering::SeqCst), 1);
    assert_eq!(matches.point_match_calls.load(Ordering::SeqCst), 0);
    assert_eq!(matches.point_participant_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        players.calls.lock().expect("player calls").as_slice(),
        &[((1..=10).map(UserId).collect(), GUILD)]
    );
}

#[test]
fn test_discover_all_matches_does_not_throttle_without_history_requests() {
    let (service, _, players, api, _, clock) = setup_single();
    for id in 1..=10 {
        players.link(GUILD, UserId(id), Vec::new());
    }

    let result = service.discover_all_matches(Some(GUILD), true);

    assert_eq!(result.skipped_no_steam_ids, 1);
    assert_eq!(api.history_call_count(), 0);
    assert!(clock.sleeps.lock().expect("sleeps lock").is_empty());
}

fn assert_batch_defers_after_transient_history_failure(first: HistoryResponse) {
    let (service, matches, _, api, _, clock) = shared_batch();
    let histories = vec![
        PlayerHistoryMatch {
            match_id: ValveMatchId(9_001),
            start_time: MATCH_TIME,
        },
        PlayerHistoryMatch {
            match_id: ValveMatchId(9_002),
            start_time: MATCH_TIME + 86_400,
        },
    ];
    api.set_history(SteamId(1_001), vec![first, Ok(Some(histories.clone()))]);

    let result = service.discover_all_matches(Some(GUILD), true);

    assert_eq!(result.upstream_unavailable, 1);
    assert_eq!(result.deferred, 1);
    assert_eq!(result.discovered, 0);
    assert_eq!(api.history_call_count(), 1);
    assert!(clock.sleeps.lock().expect("sleeps lock").is_empty());
    let attempts = matches
        .discovery_attempts
        .lock()
        .expect("discovery attempts lock");
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].status, DiscoveryStatus::UpstreamUnavailable);
    assert_eq!(attempts[1].status, DiscoveryStatus::Deferred);
    assert!(attempts[0].diagnostics_json.contains("upstream_error"));
}

#[test]
fn test_discover_all_matches_caches_transient_history_failures_none() {
    assert_batch_defers_after_transient_history_failure(Ok(None));
}

#[test]
fn test_discover_all_matches_caches_transient_history_failures_failure1() {
    assert_batch_defers_after_transient_history_failure(Err(DiscoveryPortError::new(
        "temporary failure",
    )));
}

#[test]
fn test_discover_all_matches_caches_failed_history_for_one_batch_only() {
    let (service, matches, _, api, _, _) = setup_single();
    matches.insert(GUILD, internal_match(2, MATCH_TIME), participants());
    api.set_history(
        SteamId(1_001),
        vec![Err(DiscoveryPortError::new("temporary failure"))],
    );
    api.set_default_history(Ok(Some(history(99_999, MATCH_TIME))));

    let first = service.discover_all_matches(Some(GUILD), true);
    let second = service.discover_all_matches(Some(GUILD), true);

    assert_eq!(first.upstream_unavailable, 1);
    assert_eq!(first.deferred, 1);
    assert_eq!(second.discovered, 2);
    assert_eq!(api.history_call_count(), 2);
}

#[test]
fn test_discover_all_matches_caches_successful_empty_histories() {
    let (service, _, _, api, _, clock) = shared_batch();
    api.set_history(SteamId(1_001), vec![Ok(Some(Vec::new()))]);

    let result = service.discover_all_matches(Some(GUILD), true);

    assert_eq!(result.discovered, 2);
    assert_eq!(api.history_call_count(), 2);
    assert!(clock.sleeps.lock().expect("sleeps lock").is_empty());
}

#[test]
fn test_discover_all_matches_caches_unavailable_details_for_one_batch() {
    let (service, matches, _, api, _, _) = setup_single();
    matches.insert(GUILD, internal_match(2, MATCH_TIME), participants());
    api.set_default_history(Ok(Some(history(99_999, MATCH_TIME))));
    api.set_details(ValveMatchId(99_999), vec![Ok(None)]);

    let result = service.discover_all_matches(Some(GUILD), true);

    assert_eq!(result.details.len(), 2);
    assert_eq!(result.upstream_unavailable, 1);
    assert_eq!(result.deferred, 1);
    assert_eq!(api.history_call_count(), 1);
    assert_eq!(api.detail_call_count(), 1);
}

#[test]
fn test_parse_match_time_iso_format() {
    assert!(parse_match_time(&MatchTimeValue::Text("2024-01-15T12:00:00Z".to_owned())).is_some());
    assert!(
        parse_match_time(&MatchTimeValue::Text(
            "2024-01-15T12:00:00+00:00".to_owned()
        ))
        .is_some()
    );
}

#[test]
fn test_parse_match_time_sqlite_format() {
    assert!(parse_match_time(&MatchTimeValue::Text("2024-01-15 12:00:00".to_owned())).is_some());
}

#[test]
fn test_parse_match_time_unix_timestamp() {
    assert_eq!(
        parse_match_time(&MatchTimeValue::Unix(1_705_320_000.0)),
        Some(1_705_320_000)
    );
}

#[test]
fn test_parse_match_time_invalid() {
    assert_eq!(parse_match_time(&MatchTimeValue::Missing), None);
    assert_eq!(
        parse_match_time(&MatchTimeValue::Text("invalid".to_owned())),
        None
    );
}

#[test]
fn test_parse_match_time_sqlite_utc_correct() {
    assert_eq!(
        parse_match_time(&MatchTimeValue::Text("2024-01-15 12:00:00".to_owned())),
        Some(1_705_320_000)
    );
}

#[derive(Clone, Default)]
struct RecordingWriter {
    writes: Arc<Mutex<Vec<EnrichmentWrite>>>,
}

impl EnrichmentWritePort for RecordingWriter {
    fn apply_enrichment_atomic(&self, write: EnrichmentWrite) -> Result<(), DiscoveryPortError> {
        self.writes.lock().expect("writes lock").push(write);
        Ok(())
    }
}

struct RecordingDraftEnrichment {
    calls: Mutex<Vec<(i64, i64)>>,
    writer: RecordingWriter,
    failure: Option<String>,
}

impl DraftEnrichmentPort for RecordingDraftEnrichment {
    fn enrich_draft(
        &self,
        match_id: i64,
        guild_id: i64,
        details: &OpenDotaMatchDetails,
        discord_to_steam_ids: &BTreeMap<UserId, Vec<SteamId>>,
    ) -> Result<(), String> {
        assert_eq!(self.writer.writes.lock().unwrap().len(), 1);
        assert_eq!(details.match_id, ValveMatchId(8_181_518_332));
        assert_eq!(details.radiant_captain, Some(SteamId(12_345)));
        assert_eq!(
            discord_to_steam_ids.get(&UserId(100)),
            Some(&vec![SteamId(12_345)])
        );
        self.calls.lock().unwrap().push((match_id, guild_id));
        self.failure.clone().map_or(Ok(()), Err)
    }
}

#[derive(Clone, Default)]
struct FakeOpenSkill {
    calls: Arc<Mutex<OpenSkillCalls>>,
}

impl OpenSkillEnrichmentPort for FakeOpenSkill {
    fn update_openskill_ratings_for_match(
        &self,
        match_id: InternalMatchId,
        guild_id: Option<GuildId>,
    ) -> Result<OpenSkillEnrichmentResult, DiscoveryPortError> {
        self.calls
            .lock()
            .expect("openskill calls lock")
            .push((match_id, guild_id));
        Ok(OpenSkillEnrichmentResult {
            success: true,
            players_updated: 1,
            error: None,
        })
    }
}

#[derive(Clone, Default)]
struct FakeBackfillRepository {
    candidates: Arc<Mutex<Vec<SteamIdBackfillCandidate>>>,
    outcomes: Arc<Mutex<Vec<BulkSteamIdLinkOutcome>>>,
    calls: Arc<Mutex<SteamIdBulkLinkCalls>>,
}

impl SteamIdBackfillPort for FakeBackfillRepository {
    fn players_missing_steam_ids(
        &self,
    ) -> Result<Vec<SteamIdBackfillCandidate>, DiscoveryPortError> {
        Ok(self.candidates.lock().expect("candidates lock").clone())
    }

    fn add_steam_ids_bulk(
        &self,
        links: &[(UserId, SteamId)],
    ) -> Result<Vec<BulkSteamIdLinkOutcome>, DiscoveryPortError> {
        self.calls
            .lock()
            .expect("bulk link calls lock")
            .push(links.to_vec());
        Ok(self.outcomes.lock().expect("outcomes lock").clone())
    }
}

#[derive(Clone, Default)]
struct FakeDotabuffExtractor {
    responses: Arc<Mutex<VecDeque<Option<SteamId>>>>,
}

impl DotabuffIdExtractionPort for FakeDotabuffExtractor {
    fn extract_player_id_from_dotabuff(&self, _url: &str) -> Option<SteamId> {
        self.responses
            .lock()
            .expect("dotabuff responses lock")
            .pop_front()
            .flatten()
    }
}

fn enrichment_player(account_id: i64) -> OpenDotaPlayer {
    OpenDotaPlayer {
        account_id: Some(SteamId(account_id)),
        player_slot: Some(0),
        stats: EnrichedParticipantStats {
            hero_id: 1,
            kills: 10,
            deaths: 2,
            assists: 5,
            gpm: 600,
            xpm: 550,
            hero_damage: 25_000,
            tower_damage: 3_000,
            last_hits: 200,
            denies: 10,
            net_worth: 20_000,
            hero_healing: 0,
            lane_role: Some(2),
            lane_efficiency: None,
            ..EnrichedParticipantStats::default()
        },
        fantasy: FantasyStats {
            kills: 10.0,
            deaths: Some(2.0),
            assists: 5.0,
            gold_per_min: 600.0,
            xp_per_min: 550.0,
            last_hits: 200.0,
            denies: 10.0,
            ..FantasyStats::default()
        },
        wrapped: WrappedPlayerTelemetry::default(),
    }
}

fn enrichment_details(players: Vec<OpenDotaPlayer>) -> OpenDotaMatchDetails {
    OpenDotaMatchDetails {
        match_id: ValveMatchId(8_181_518_332),
        duration_seconds: 2_400,
        radiant_win: true,
        radiant_score: 35,
        dire_score: 22,
        game_mode: 2,
        radiant_captain: None,
        dire_captain: None,
        comeback: None,
        throw_amount: None,
        raw_payload: Some("{\"match_id\":8181518332}".to_owned()),
        players,
    }
}

fn service_request() -> EnrichMatchRequest {
    EnrichMatchRequest {
        internal_match_id: InternalMatchId(1),
        valve_match_id: ValveMatchId(8_181_518_332),
        guild_id: Some(GUILD),
        source: EnrichmentSource::Manual,
        confidence: None,
        skip_validation: true,
        opendota_match_data: None,
    }
}

fn one_player_enrichment_fixture() -> (
    FakeMatchRepository,
    FakePlayerRepository,
    FakeOpenDota,
    RecordingWriter,
    FakeOpenSkill,
) {
    let matches = FakeMatchRepository::default();
    matches.insert(
        GUILD,
        internal_match(1, MATCH_TIME),
        vec![InternalParticipant {
            discord_id: UserId(100),
            side: TeamSide::Radiant,
        }],
    );
    let players = FakePlayerRepository::default();
    players.link(GUILD, UserId(100), vec![SteamId(12_345)]);
    (
        matches,
        players,
        FakeOpenDota::default(),
        RecordingWriter::default(),
        FakeOpenSkill::default(),
    )
}

fn one_player_input(source: EnrichmentSource, confidence: Option<f64>) -> EnrichmentInput {
    EnrichmentInput {
        internal_match: internal_match(1, MATCH_TIME),
        valve_match_id: ValveMatchId(99_999),
        guild_id: GUILD,
        details: OpenDotaMatchDetails {
            match_id: ValveMatchId(99_999),
            duration_seconds: 2_400,
            radiant_win: true,
            radiant_score: 35,
            dire_score: 22,
            game_mode: 2,
            radiant_captain: None,
            dire_captain: None,
            players: vec![OpenDotaPlayer {
                account_id: Some(SteamId(42)),
                player_slot: Some(0),
                fantasy: FantasyStats {
                    kills: 3.0,
                    deaths: Some(2.0),
                    assists: 5.0,
                    ..FantasyStats::default()
                },
                ..OpenDotaPlayer::default()
            }],
            comeback: None,
            throw_amount: None,
            raw_payload: None,
        },
        participants: vec![InternalParticipant {
            discord_id: UserId(111),
            side: TeamSide::Radiant,
        }],
        discord_to_steam_ids: BTreeMap::from([(UserId(111), vec![SteamId(42)])]),
        source,
        confidence,
        skip_validation: true,
        minimum_roster_matches: 10,
    }
}

#[test]
fn test_enrich_match_default_source_manual() {
    let writer = RecordingWriter::default();
    let policy = MatchEnrichmentPolicy::new(writer.clone());

    let result = policy.enrich_match(one_player_input(EnrichmentSource::default(), None));

    assert!(result.success);
    let writes = writer.writes.lock().expect("writes lock");
    assert_eq!(writes[0].source, EnrichmentSource::Manual);
    assert_eq!(writes[0].confidence, None);
}

#[test]
fn test_enrich_match_auto_source() {
    let writer = RecordingWriter::default();
    let policy = MatchEnrichmentPolicy::new(writer.clone());

    let result = policy.enrich_match(one_player_input(EnrichmentSource::Auto, Some(0.9)));

    assert!(result.success);
    let writes = writer.writes.lock().expect("writes lock");
    assert_eq!(writes[0].source, EnrichmentSource::Auto);
    assert_eq!(writes[0].confidence, Some(0.9));
}

#[test]
fn test_calculate_fantasy_points_basic() {
    let stats = FantasyStats {
        kills: 10.0,
        deaths: Some(5.0),
        assists: 15.0,
        last_hits: 200.0,
        denies: 10.0,
        gold_per_min: 500.0,
        xp_per_min: 450.0,
        ..FantasyStats::default()
    };

    assert_eq!(calculate_fantasy_points(&stats), 9.28);
}

#[test]
fn test_calculate_fantasy_points_with_objectives() {
    let stats = FantasyStats {
        kills: 5.0,
        deaths: Some(2.0),
        assists: 10.0,
        last_hits: 100.0,
        denies: 5.0,
        gold_per_min: 400.0,
        xp_per_min: 350.0,
        towers_killed: 3.0,
        roshans_killed: 1.0,
        ..FantasyStats::default()
    };

    assert_eq!(calculate_fantasy_points(&stats), 11.21);
}

#[test]
fn test_calculate_fantasy_points_support_style() {
    let stats = FantasyStats {
        kills: 2.0,
        deaths: Some(8.0),
        assists: 25.0,
        last_hits: 50.0,
        gold_per_min: 250.0,
        xp_per_min: 300.0,
        obs_placed: 15.0,
        sen_placed: 10.0,
        camps_stacked: 8.0,
        teamfight_participation: 0.85,
        hero_healing: 5_000.0,
        ..FantasyStats::default()
    };

    assert_eq!(calculate_fantasy_points(&stats), 27.25);
}

#[test]
fn test_calculate_fantasy_points_first_blood() {
    let stats = FantasyStats {
        kills: 1.0,
        deaths: Some(0.0),
        firstblood_claimed: true,
        ..FantasyStats::default()
    };

    assert_eq!(calculate_fantasy_points(&stats), 7.3);
}

#[test]
fn test_calculate_fantasy_points_stuns() {
    let stats = FantasyStats {
        deaths: Some(0.0),
        stuns: 100.0,
        ..FantasyStats::default()
    };

    assert_eq!(calculate_fantasy_points(&stats), 10.0);
}

#[test]
fn test_calculate_fantasy_points_offlane_style() {
    let stats = FantasyStats {
        kills: 4.0,
        deaths: Some(6.0),
        assists: 18.0,
        last_hits: 150.0,
        denies: 8.0,
        gold_per_min: 380.0,
        xp_per_min: 550.0,
        towers_killed: 2.0,
        stuns: 85.0,
        teamfight_participation: 0.75,
        ..FantasyStats::default()
    };

    assert_eq!(calculate_fantasy_points(&stats), 17.63);
}

#[test]
fn test_calculate_fantasy_points_empty() {
    assert_eq!(calculate_fantasy_points(&FantasyStats::default()), 0.0);
}

#[test]
fn test_validation_winning_team_mismatch() {
    let writer = RecordingWriter::default();
    let policy = MatchEnrichmentPolicy::new(writer.clone());
    let mut input = one_player_input(EnrichmentSource::Manual, None);
    input.participants.clear();
    input.discord_to_steam_ids.clear();
    input.details.players.clear();
    input.details.radiant_win = false;
    input.skip_validation = false;
    input.minimum_roster_matches = 0;

    let result = policy.enrich_match(input);

    assert!(!result.success);
    assert!(matches!(
        result.validation_error,
        Some(EnrichmentValidationError::WinningTeamMismatch { .. })
    ));
    assert!(writer.writes.lock().expect("writes lock").is_empty());
}

#[test]
fn test_validation_player_side_mismatch() {
    let writer = RecordingWriter::default();
    let policy = MatchEnrichmentPolicy::new(writer.clone());
    let mut input = one_player_input(EnrichmentSource::Manual, None);
    input.details.players[0].player_slot = Some(128);
    input.skip_validation = false;
    input.minimum_roster_matches = 1;

    let result = policy.enrich_match(input);

    assert!(!result.success);
    assert!(matches!(
        result.validation_error,
        Some(EnrichmentValidationError::PlayerSideMismatch { .. })
    ));
    assert!(writer.writes.lock().expect("writes lock").is_empty());
}

#[test]
fn test_validation_success_with_full_match() {
    let writer = RecordingWriter::default();
    let policy = MatchEnrichmentPolicy::new(writer.clone());
    let participants = participants();
    let steam_ids = (1..=10)
        .map(|id| (UserId(id), vec![SteamId(id + 1_000)]))
        .collect::<BTreeMap<_, _>>();
    let players = participants
        .iter()
        .map(|participant| OpenDotaPlayer {
            account_id: Some(SteamId(participant.discord_id.0 + 1_000)),
            player_slot: Some(match participant.side {
                TeamSide::Radiant => (participant.discord_id.0 - 1) as u16,
                TeamSide::Dire => (128 + participant.discord_id.0 - 6) as u16,
            }),
            fantasy: FantasyStats {
                kills: 5.0,
                deaths: Some(2.0),
                assists: 10.0,
                last_hits: 100.0,
                gold_per_min: 400.0,
                ..FantasyStats::default()
            },
            ..OpenDotaPlayer::default()
        })
        .collect();
    let input = EnrichmentInput {
        internal_match: internal_match(1, MATCH_TIME),
        valve_match_id: ValveMatchId(99_999),
        guild_id: GUILD,
        details: OpenDotaMatchDetails {
            match_id: ValveMatchId(99_999),
            duration_seconds: 2_400,
            radiant_win: true,
            radiant_score: 35,
            dire_score: 22,
            game_mode: 2,
            radiant_captain: None,
            dire_captain: None,
            comeback: None,
            throw_amount: None,
            raw_payload: None,
            players,
        },
        participants,
        discord_to_steam_ids: steam_ids,
        source: EnrichmentSource::Manual,
        confidence: None,
        skip_validation: false,
        minimum_roster_matches: 10,
    };

    let result = policy.enrich_match(input);

    assert!(result.success);
    assert_eq!(result.players_enriched, 10);
    assert!(result.radiant_fantasy > 0.0);
    assert!(result.dire_fantasy > 0.0);
    assert_eq!(writer.writes.lock().expect("writes lock").len(), 1);
}

#[test]
fn test_enrich_match_success() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    api.set_details(
        ValveMatchId(8_181_518_332),
        vec![Ok(Some(enrichment_details(vec![enrichment_player(
            12_345,
        )])))],
    );
    let service =
        MatchEnrichmentService::new(matches, players, api, writer.clone(), None::<FakeOpenSkill>);

    let result = service.enrich_match(service_request());

    assert!(result.success);
    assert_eq!(result.players_enriched, 1);
    assert_eq!(result.duration_seconds, 2_400);
    assert!(result.radiant_win);
    assert!(result.fantasy_points_calculated);
    let writes = writer.writes.lock().expect("writes lock");
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].participant_updates[0].stats.hero_id, 1);
    assert_eq!(writes[0].participant_updates[0].stats.kills, 10);
}

#[test]
fn draft_hook_runs_after_saved_enrichment_and_failure_remains_optional() {
    for failure in [None, Some("draft provider unavailable".to_owned())] {
        let (matches, players, api, writer, openskill) = one_player_enrichment_fixture();
        let mut details = enrichment_details(vec![enrichment_player(12_345)]);
        details.radiant_captain = Some(SteamId(12_345));
        api.set_details(details.match_id, vec![Ok(Some(details))]);
        let hook = Arc::new(RecordingDraftEnrichment {
            calls: Mutex::new(Vec::new()),
            writer: writer.clone(),
            failure: failure.clone(),
        });
        let service = MatchEnrichmentService::new(
            matches,
            players,
            api,
            writer.clone(),
            Some(openskill.clone()),
        )
        .with_draft_analysis(hook.clone());
        let result = service.enrich_match(service_request());
        assert!(result.success);
        assert_eq!(result.error, None);
        assert_eq!(result.draft_analysis_error, failure);
        assert!(result.fantasy_points_calculated);
        assert_eq!(writer.writes.lock().unwrap().len(), 1);
        assert_eq!(hook.calls.lock().unwrap().as_slice(), &[(1, GUILD.0)]);
        assert_eq!(openskill.calls.lock().unwrap().len(), 1);
    }
}

#[test]
fn draft_hook_is_skipped_when_enrichment_validation_fails() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    api.set_details(
        ValveMatchId(8_181_518_332),
        vec![Ok(Some(enrichment_details(vec![enrichment_player(
            99_999,
        )])))],
    );
    let hook = Arc::new(RecordingDraftEnrichment {
        calls: Mutex::new(Vec::new()),
        writer: writer.clone(),
        failure: None,
    });
    let service =
        MatchEnrichmentService::new(matches, players, api, writer.clone(), None::<FakeOpenSkill>)
            .with_draft_analysis(hook.clone());
    let result = service.enrich_match(service_request());
    assert!(!result.success);
    assert_eq!(result.draft_analysis_error, None);
    assert!(writer.writes.lock().unwrap().is_empty());
    assert!(hook.calls.lock().unwrap().is_empty());
}

#[test]
fn test_unparsed_fetch_requests_a_parse_once_across_retries() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    let unparsed = || Ok(Some(enrichment_details(vec![enrichment_player(12_345)])));
    api.set_details(ValveMatchId(8_181_518_332), vec![unparsed(), unparsed()]);
    let service =
        MatchEnrichmentService::new(matches, players, api.clone(), writer, None::<FakeOpenSkill>);

    assert!(service.enrich_match(service_request()).success);
    assert!(service.enrich_match(service_request()).success);

    assert_eq!(
        *api.parse_requests.lock().expect("parse requests lock"),
        [ValveMatchId(8_181_518_332)],
        "the retry inside the cooldown must not spend a second parse request"
    );
}

#[test]
fn test_failed_fetch_still_requests_a_parse() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    api.set_details(ValveMatchId(8_181_518_332), vec![Ok(None)]);
    let service =
        MatchEnrichmentService::new(matches, players, api.clone(), writer, None::<FakeOpenSkill>);

    assert!(!service.enrich_match(service_request()).success);

    assert_eq!(
        *api.parse_requests.lock().expect("parse requests lock"),
        [ValveMatchId(8_181_518_332)]
    );
}

#[test]
fn test_parsed_fetch_and_supplied_details_request_no_parse() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    let mut parsed_player = enrichment_player(12_345);
    parsed_player.wrapped.lane_role = Some(2);
    api.set_details(
        ValveMatchId(8_181_518_332),
        vec![Ok(Some(enrichment_details(vec![parsed_player])))],
    );
    let service =
        MatchEnrichmentService::new(matches, players, api.clone(), writer, None::<FakeOpenSkill>);

    assert!(service.enrich_match(service_request()).success);
    let mut supplied = service_request();
    supplied.opendota_match_data = Some(enrichment_details(vec![enrichment_player(12_345)]));
    assert!(service.enrich_match(supplied).success);

    assert!(
        api.parse_requests
            .lock()
            .expect("parse requests lock")
            .is_empty()
    );
}

#[test]
fn test_zero_matched_participants_is_a_failure_and_writes_nothing() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    api.set_details(
        ValveMatchId(8_181_518_332),
        vec![Ok(Some(enrichment_details(vec![enrichment_player(
            99_999,
        )])))],
    );
    let service =
        MatchEnrichmentService::new(matches, players, api, writer.clone(), None::<FakeOpenSkill>);

    let result = service.enrich_match(service_request());

    assert!(!result.success);
    assert_eq!(result.players_enriched, 0);
    assert!(writer.writes.lock().expect("writes lock").is_empty());
}

#[test]
fn test_one_matched_participant_still_enriches() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    api.set_details(
        ValveMatchId(8_181_518_332),
        vec![Ok(Some(enrichment_details(vec![enrichment_player(
            12_345,
        )])))],
    );
    let service =
        MatchEnrichmentService::new(matches, players, api, writer.clone(), None::<FakeOpenSkill>);

    let result = service.enrich_match(service_request());

    assert!(result.success);
    assert_eq!(result.players_enriched, 1);
    let writes = writer.writes.lock().expect("writes lock");
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].participant_updates.len(), 1);
}

#[test]
fn test_enrich_match_projects_wrapped_facts_for_every_participant() {
    let matches = FakeMatchRepository::default();
    matches.insert(
        GUILD,
        internal_match(1, MATCH_TIME),
        vec![
            InternalParticipant {
                discord_id: UserId(100),
                side: TeamSide::Radiant,
            },
            InternalParticipant {
                discord_id: UserId(200),
                side: TeamSide::Dire,
            },
        ],
    );
    let players = FakePlayerRepository::default();
    players.link(GUILD, UserId(100), vec![SteamId(12_345)]);
    players.link(GUILD, UserId(200), vec![SteamId(67_890)]);
    let mut matched_player = enrichment_player(12_345);
    matched_player.wrapped = WrappedPlayerTelemetry {
        actions_per_min: Some(321),
        courier_kills: Some(2),
        pings: Some(44),
        lane_role: Some(2),
        buyback_count: Some(2),
        purchase_keys: Some(vec![
            "rapier".to_owned(),
            "ward_observer".to_owned(),
            "magic_wand".to_owned(),
            "rapier".to_owned(),
            "magic_wand".to_owned(),
            "blink".to_owned(),
        ]),
    };
    let mut details = enrichment_details(vec![matched_player]);
    details.comeback = Some(9_000);
    details.throw_amount = Some(4_000);
    let api = FakeOpenDota::default();
    api.set_details(ValveMatchId(8_181_518_332), vec![Ok(Some(details))]);
    let writer = RecordingWriter::default();
    let service = MatchEnrichmentService::new(
        matches,
        players.clone(),
        api,
        writer.clone(),
        None::<FakeOpenSkill>,
    );

    let result = service.enrich_match(service_request());

    assert!(result.success);
    assert_eq!(result.players_enriched, 1);
    assert_eq!(
        players.calls.lock().expect("steam lookup calls").as_slice(),
        &[(vec![UserId(100), UserId(200)], GUILD)]
    );
    let writes = writer.writes.lock().expect("writes lock");
    assert_eq!(writes[0].guild_id, GUILD);
    assert_eq!(
        writes[0].wrapped_facts,
        [
            WrappedEnrichmentFact {
                discord_id: UserId(100),
                actions_per_min: Some(321),
                courier_kills: Some(2),
                pings: Some(44),
                rapier_count: 2,
                lane_role: Some(2),
                comeback: Some(9_000),
                throw_amount: Some(4_000),
                buybacks: Some(2),
                item_counts: Some(BTreeMap::from([
                    ("blink".to_owned(), 1),
                    ("magic_wand".to_owned(), 2),
                    ("rapier".to_owned(), 2),
                    ("ward_observer".to_owned(), 1),
                ])),
            },
            WrappedEnrichmentFact {
                discord_id: UserId(200),
                actions_per_min: None,
                courier_kills: None,
                pings: None,
                rapier_count: 0,
                lane_role: None,
                comeback: Some(9_000),
                throw_amount: Some(4_000),
                buybacks: None,
                item_counts: None,
            },
        ]
    );
}

#[test]
fn wrapped_projection_reads_buybacks_and_keeps_missing_purchase_log_unknown() {
    let details = statistics::project_match_details(
        serde_json::json!({"players": [
            {"account_id": 1, "buyback_count": 2, "purchase_log": [{"key": "blink"}]},
            {"account_id": 2, "purchase_log": []},
            {"account_id": 3}
        ]}),
        7,
    )
    .expect("projection");
    let wrapped = details
        .players
        .iter()
        .map(|player| {
            (
                player.wrapped.buyback_count,
                player.wrapped.purchase_keys.clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        wrapped,
        [
            (Some(2), Some(vec!["blink".to_owned()])),
            (None, Some(Vec::new())),
            (None, None),
        ]
    );
}

#[test]
fn test_enrich_match_api_failure() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    api.set_details(ValveMatchId(8_181_518_332), vec![Ok(None)]);
    let service = MatchEnrichmentService::new(matches, players, api, writer, None::<FakeOpenSkill>);

    let result = service.enrich_match(service_request());

    assert!(!result.success);
    assert!(
        result
            .error
            .as_deref()
            .is_some_and(|error| error.contains("Failed to fetch"))
    );
}

#[test]
fn test_enrich_match_reuses_preloaded_opendota_payload() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    let service =
        MatchEnrichmentService::new(matches, players, api.clone(), writer, None::<FakeOpenSkill>);
    let mut request = service_request();
    request.opendota_match_data = Some(enrichment_details(vec![enrichment_player(12_345)]));

    assert!(service.enrich_match(request).success);
    assert_eq!(api.detail_call_count(), 0);
}

#[test]
fn test_enrich_match_player_not_found() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    api.set_details(
        ValveMatchId(8_181_518_332),
        vec![Ok(Some(enrichment_details(vec![enrichment_player(
            99_999,
        )])))],
    );
    let service =
        MatchEnrichmentService::new(matches, players, api, writer.clone(), None::<FakeOpenSkill>);

    let result = service.enrich_match(service_request());

    assert!(!result.success);
    assert_eq!(result.players_enriched, 0);
    assert_eq!(result.players_not_found, [SteamId(12_345)]);
    assert!(writer.writes.lock().expect("writes lock").is_empty());
}

#[test]
fn test_enrich_match_no_steam_id() {
    let (matches, _, api, writer, _) = one_player_enrichment_fixture();
    api.set_details(
        ValveMatchId(8_181_518_332),
        vec![Ok(Some(enrichment_details(Vec::new())))],
    );
    let service = MatchEnrichmentService::new(
        matches,
        FakePlayerRepository::default(),
        api,
        writer.clone(),
        None::<FakeOpenSkill>,
    );

    let result = service.enrich_match(service_request());

    assert!(!result.success);
    assert_eq!(result.players_enriched, 0);
    assert!(result.players_not_found.is_empty());
    assert!(writer.writes.lock().expect("writes lock").is_empty());
}

#[test]
fn test_backfill_steam_ids() {
    let repository = FakeBackfillRepository::default();
    *repository.candidates.lock().expect("candidates lock") = vec![
        SteamIdBackfillCandidate {
            discord_id: UserId(100),
            dotabuff_url: "https://www.dotabuff.com/players/76561198012345678".to_owned(),
        },
        SteamIdBackfillCandidate {
            discord_id: UserId(101),
            dotabuff_url: "https://www.dotabuff.com/players/76561198087654321".to_owned(),
        },
    ];
    *repository.outcomes.lock().expect("outcomes lock") = vec![
        BulkSteamIdLinkOutcome {
            success: true,
            is_primary: true,
            error: None,
        },
        BulkSteamIdLinkOutcome {
            success: true,
            is_primary: true,
            error: None,
        },
    ];
    let extractor = FakeDotabuffExtractor::default();
    *extractor.responses.lock().expect("responses lock") =
        [Some(SteamId(52_079_950)), Some(SteamId(127_388_593))].into();
    let service = MatchEnrichmentService::new((), repository.clone(), extractor, (), None::<()>);

    let result = service.backfill_steam_ids().unwrap();

    assert_eq!(result.players_updated, 2);
    assert!(result.players_failed.is_empty());
    assert_eq!(
        repository.calls.lock().expect("bulk calls lock").as_slice(),
        &[vec![
            (UserId(100), SteamId(52_079_950)),
            (UserId(101), SteamId(127_388_593)),
        ]]
    );
}

#[test]
fn test_backfill_steam_ids_with_failures() {
    let repository = FakeBackfillRepository::default();
    *repository.candidates.lock().expect("candidates lock") = vec![
        SteamIdBackfillCandidate {
            discord_id: UserId(100),
            dotabuff_url: "valid".to_owned(),
        },
        SteamIdBackfillCandidate {
            discord_id: UserId(101),
            dotabuff_url: "invalid_url".to_owned(),
        },
    ];
    *repository.outcomes.lock().expect("outcomes lock") = vec![BulkSteamIdLinkOutcome {
        success: true,
        is_primary: true,
        error: None,
    }];
    let extractor = FakeDotabuffExtractor::default();
    *extractor.responses.lock().expect("responses lock") = [Some(SteamId(52_079_950)), None].into();
    let service = MatchEnrichmentService::new((), repository, extractor, (), None::<()>);

    assert_eq!(
        service.backfill_steam_ids().unwrap(),
        SteamIdBackfillResult {
            players_updated: 1,
            players_failed: vec![UserId(101)],
        }
    );
}

#[test]
fn test_backfill_steam_ids_preserves_failure_order_and_batch_conflicts() {
    let repository = FakeBackfillRepository::default();
    *repository.candidates.lock().expect("candidates lock") = vec![
        SteamIdBackfillCandidate {
            discord_id: UserId(10),
            dotabuff_url: "bad".to_owned(),
        },
        SteamIdBackfillCandidate {
            discord_id: UserId(11),
            dotabuff_url: "conflict".to_owned(),
        },
        SteamIdBackfillCandidate {
            discord_id: UserId(12),
            dotabuff_url: "ok".to_owned(),
        },
    ];
    *repository.outcomes.lock().expect("outcomes lock") = vec![
        BulkSteamIdLinkOutcome {
            success: false,
            is_primary: false,
            error: Some("Steam ID 500 is already linked to another player".to_owned()),
        },
        BulkSteamIdLinkOutcome {
            success: true,
            is_primary: true,
            error: None,
        },
    ];
    let extractor = FakeDotabuffExtractor::default();
    *extractor.responses.lock().expect("responses lock") =
        [None, Some(SteamId(500)), Some(SteamId(600))].into();
    let service = MatchEnrichmentService::new((), repository.clone(), extractor, (), None::<()>);

    assert_eq!(
        service.backfill_steam_ids().unwrap(),
        SteamIdBackfillResult {
            players_updated: 1,
            players_failed: vec![UserId(10), UserId(11)],
        }
    );
    assert_eq!(
        repository.calls.lock().expect("bulk calls lock").as_slice(),
        &[vec![(UserId(11), SteamId(500)), (UserId(12), SteamId(600)),]]
    );
}

#[test]
fn test_enrich_match_forwards_guild_id_to_openskill_update() {
    let target_guild = GuildId(9_876_543_210);
    let matches = FakeMatchRepository::default();
    matches.insert(
        target_guild,
        internal_match(1, MATCH_TIME),
        vec![InternalParticipant {
            discord_id: UserId(100),
            side: TeamSide::Radiant,
        }],
    );
    let players = FakePlayerRepository::default();
    players.link(target_guild, UserId(100), vec![SteamId(12_345)]);
    let api = FakeOpenDota::default();
    api.set_details(
        ValveMatchId(8_181_518_332),
        vec![Ok(Some(enrichment_details(vec![enrichment_player(
            12_345,
        )])))],
    );
    let openskill = FakeOpenSkill::default();
    let service = MatchEnrichmentService::new(
        matches,
        players,
        api,
        RecordingWriter::default(),
        Some(openskill.clone()),
    );
    let mut request = service_request();
    request.guild_id = Some(target_guild);

    assert!(service.enrich_match(request).success);
    assert_eq!(
        openskill
            .calls
            .lock()
            .expect("openskill calls lock")
            .as_slice(),
        &[(InternalMatchId(1), Some(target_guild))]
    );
}

#[test]
fn manual_enrichment_cannot_reuse_a_valve_id_owned_by_another_match() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    matches.claim_valve_match(GUILD, ValveMatchId(8_181_518_332), InternalMatchId(99));
    let service = MatchEnrichmentService::new(
        matches,
        players,
        api.clone(),
        writer.clone(),
        None::<FakeOpenSkill>,
    );

    let result = service.enrich_match(service_request());

    assert!(!result.success);
    assert!(
        result
            .error
            .as_deref()
            .is_some_and(|error| error.contains("already linked to internal match #99"))
    );
    assert_eq!(api.detail_call_count(), 0);
    assert!(writer.writes.lock().expect("writes lock").is_empty());
}

#[test]
fn forced_enrichment_relaxes_roster_validation_but_keeps_the_ownership_guard() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    api.set_details(
        ValveMatchId(8_181_518_332),
        vec![
            Ok(Some(enrichment_details(vec![enrichment_player(12_345)]))),
            Ok(Some(enrichment_details(vec![enrichment_player(12_345)]))),
        ],
    );
    let service = MatchEnrichmentService::new(
        matches.clone(),
        players,
        api.clone(),
        writer.clone(),
        None::<FakeOpenSkill>,
    );

    // Strict validation refuses a 1/10 roster.
    let mut strict = service_request();
    strict.skip_validation = false;
    let strict_result = service.enrich_match(strict);
    assert!(!strict_result.success);
    assert!(
        strict_result
            .validation_error
            .as_deref()
            .is_some_and(|error| error.contains("(need 10)"))
    );
    assert!(writer.writes.lock().expect("writes lock").is_empty());

    // The forced (skip_validation) path enriches the same roster.
    let forced_result = service.enrich_match(service_request());
    assert!(forced_result.success);
    assert_eq!(forced_result.players_enriched, 1);
    assert_eq!(writer.writes.lock().expect("writes lock").len(), 1);

    // Forcing never overrides another internal match's claim on the Valve ID.
    matches.claim_valve_match(GUILD, ValveMatchId(8_181_518_332), InternalMatchId(99));
    let details_before_guard = api.detail_call_count();
    let stolen = service.enrich_match(service_request());
    assert!(!stolen.success);
    assert!(
        stolen
            .error
            .as_deref()
            .is_some_and(|error| error.contains("already linked to internal match #99"))
    );
    assert_eq!(api.detail_call_count(), details_before_guard);
    assert_eq!(writer.writes.lock().expect("writes lock").len(), 1);
}

#[test]
fn stronger_concurrent_live_discovery_is_single_flight_and_idempotent() {
    let (service, _, _, api, enrichment, _) = setup_single();
    api.set_default_history(Ok(Some(history(99_999, MATCH_TIME))));
    api.block_histories();
    let service = Arc::new(service);
    let first_service = Arc::clone(&service);
    let first =
        thread::spawn(move || first_service.discover_match(InternalMatchId(1), Some(GUILD), false));
    api.wait_until_history_entered();

    let concurrent = service.discover_match(InternalMatchId(1), Some(GUILD), false);
    assert_eq!(concurrent.status, DiscoveryStatus::InProgress);

    api.release_histories();
    let completed = first.join().expect("discovery thread");
    assert_eq!(completed.status, DiscoveryStatus::Discovered);
    let calls_after_completion = api.history_call_count();
    let repeated = service.discover_match(InternalMatchId(1), Some(GUILD), false);
    assert_eq!(repeated, completed);
    assert_eq!(api.history_call_count(), calls_after_completion);
    assert_eq!(enrichment.requests.lock().expect("requests lock").len(), 1);
}

#[test]
fn stronger_completed_runs_are_isolated_by_signed_guild() {
    let (service, matches, players, api, enrichment, _) = setup_single();
    let signed_guild = GuildId(-42);
    matches.insert(signed_guild, internal_match(1, MATCH_TIME), participants());
    for id in 1..=10 {
        players.link(signed_guild, UserId(id), vec![SteamId(id + 2_000)]);
    }
    api.set_default_history(Ok(Some(history(-99_999, MATCH_TIME))));
    api.set_details(
        ValveMatchId(-99_999),
        vec![
            Ok(Some(roster(
                ValveMatchId(-99_999),
                (1..=10).map(|id| SteamId(id + 1_000)),
            ))),
            Ok(Some(roster(
                ValveMatchId(-99_999),
                (1..=10).map(|id| SteamId(id + 2_000)),
            ))),
        ],
    );

    let first = service.discover_match(InternalMatchId(1), Some(GUILD), false);
    let second = service.discover_match(InternalMatchId(1), Some(signed_guild), false);

    assert_eq!(first.status, DiscoveryStatus::Discovered);
    assert_eq!(second.status, DiscoveryStatus::Discovered);
    let requests = enrichment.requests.lock().expect("requests lock");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].guild_id, GUILD);
    assert_eq!(requests[1].guild_id, signed_guild);
}

#[test]
fn stronger_transient_failures_are_retryable_but_successes_are_cached() {
    let (service, _, _, api, _, _) = setup_single();
    api.set_history(
        SteamId(1_001),
        vec![
            Err(DiscoveryPortError::new("temporary")),
            Ok(Some(history(99_999, MATCH_TIME))),
        ],
    );
    api.set_default_history(Ok(Some(history(99_999, MATCH_TIME))));

    let first = service.discover_match(InternalMatchId(1), Some(GUILD), true);
    let second = service.discover_match(InternalMatchId(1), Some(GUILD), true);

    assert_eq!(first.status, DiscoveryStatus::UpstreamUnavailable);
    assert_eq!(second.status, DiscoveryStatus::Discovered);
}

#[test]
fn stronger_parse_time_rejects_non_finite_unix_values() {
    assert_eq!(parse_match_time(&MatchTimeValue::Unix(f64::NAN)), None);
    assert_eq!(parse_match_time(&MatchTimeValue::Unix(f64::INFINITY)), None);
}

#[test]
fn stronger_roster_count_deduplicates_multiple_accounts_per_player() {
    let details = roster(ValveMatchId(1), [SteamId(10), SteamId(11), SteamId(20)]);
    let participants = vec![
        InternalParticipant {
            discord_id: UserId(1),
            side: TeamSide::Radiant,
        },
        InternalParticipant {
            discord_id: UserId(2),
            side: TeamSide::Dire,
        },
    ];
    let steam_ids = BTreeMap::from([
        (UserId(1), vec![SteamId(10), SteamId(11)]),
        (UserId(2), vec![SteamId(20)]),
    ]);

    assert_eq!(count_roster_matches(&details, &participants, &steam_ids), 2);
}

#[test]
fn coordinator_statistics_win_over_api_by_presence_and_account_identity() {
    let (matches, players, api, writer, _) = one_player_enrichment_fixture();
    *matches.gc.lock().unwrap() = Some(serde_json::json!({"match_id":8181518332_i64,"radiant_win":true,"players":[{"account_id":12345,"player_slot":0,"hero_id":1,"kills":0,"gold_per_min":601}]}).to_string());
    let api_raw = serde_json::json!({"match_id":8181518332_i64,"radiant_win":true,"players":[{"account_id":999,"kills":99},{"account_id":12345,"player_slot":0,"hero_id":2,"kills":12,"deaths":3,"xp_per_min":702}],"radiant_gold_adv":[0,100],"radiant_xp_adv":[0,200]});
    api.set_details(
        ValveMatchId(8181518332),
        vec![Ok(project_match_details(api_raw, 8181518332))],
    );
    let service =
        MatchEnrichmentService::new(matches, players, api, writer.clone(), None::<FakeOpenSkill>);
    let result = service.enrich_match(service_request());
    assert!(result.success);
    assert!(!result.fantasy_points_calculated);
    let writes = writer.writes.lock().unwrap();
    let stats = &writes[0].participant_updates[0];
    assert_eq!(
        (
            stats.stats.hero_id,
            stats.stats.kills,
            stats.stats.deaths,
            stats.stats.gpm,
            stats.stats.xpm
        ),
        (1, 0, 3, 601, 702)
    );
    let raw: serde_json::Value =
        serde_json::from_str(writes[0].raw_payload.as_deref().unwrap()).unwrap();
    assert_eq!(raw["players"].as_array().unwrap().len(), 1);
    assert_eq!(raw["radiant_gold_adv"], serde_json::json!([0, 100]));
}

#[test]
fn coordinator_statistics_survive_api_outage_without_fabricating_missing_stats_or_fantasy() {
    let (matches, players, api, writer, openskill) = one_player_enrichment_fixture();
    *matches.gc.lock().unwrap() = Some(serde_json::json!({"match_id":8181518332_i64,"radiant_win":true,"players":[{"account_id":12345,"player_slot":0,"hero_id":1,"kills":0}]}).to_string());
    api.set_details(
        ValveMatchId(8181518332),
        vec![Err(DiscoveryPortError::new("unavailable"))],
    );
    let service = MatchEnrichmentService::new(
        matches,
        players,
        api,
        writer.clone(),
        Some(openskill.clone()),
    );
    let result = service.enrich_match(service_request());
    assert!(result.success);
    assert!(!result.fantasy_points_calculated);
    assert!(result.openskill_update.is_none());
    let writes = writer.writes.lock().unwrap();
    let update = &writes[0].participant_updates[0];
    assert_eq!(update.stats.kills, 0);
    assert!(update.present_stats.as_ref().unwrap().contains("kills"));
    assert!(!update.present_stats.as_ref().unwrap().contains("deaths"));
    assert!(!update.fantasy_complete);
    let raw: serde_json::Value =
        serde_json::from_str(writes[0].raw_payload.as_deref().unwrap()).unwrap();
    assert!(raw.get("radiant_gold_adv").is_none());
}

#[test]
fn later_partial_api_refresh_preserves_gc_zeros_and_previous_parsed_graphs() {
    let gc = serde_json::json!({"match_id":42,"radiant_win":true,"players":[{"account_id":1,"hero_id":2,"kills":0}]}).to_string();
    let previous = serde_json::json!({"match_id":42,"players":[{"account_id":1,"deaths":5,"lane_role":2,"lh_t":[0,1]}],"radiant_gold_adv":[0,100],"radiant_xp_adv":[0,200]}).to_string();
    let incoming = project_match_details(
        serde_json::json!({"match_id":42,"players":[{"account_id":1,"kills":9,"deaths":null,"lane_role":null}],"radiant_gold_adv":[],"radiant_xp_adv":null}),
        42,
    );
    let merged = statistics::merged_details(Some(&previous), incoming, &gc, 42).unwrap();
    assert_eq!(
        (
            merged.players[0].stats.kills,
            merged.players[0].stats.deaths,
            merged.players[0].stats.lane_role
        ),
        (0, 5, Some(2))
    );
    let raw: serde_json::Value =
        serde_json::from_str(merged.raw_payload.as_deref().unwrap()).unwrap();
    assert_eq!(raw["radiant_gold_adv"], serde_json::json!([0, 100]));
    assert_eq!(raw["radiant_xp_adv"], serde_json::json!([0, 200]));
}
