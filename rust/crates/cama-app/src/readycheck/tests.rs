use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Barrier, mpsc};
use std::thread;
use std::time::Duration;

use crate::embeds::{LobbyEmbedRequest, create_lobby_embed};

use super::*;

const GUILD: GuildId = GuildId(42);
const OTHER_GUILD: GuildId = GuildId(-42);
const MESSAGE: MessageId = MessageId(111);
const CHANNEL: ChannelId = ChannelId(222);

fn scope() -> LobbyScope {
    LobbyScope::new(GUILD, LobbyKind::Open)
}

fn player(value: i64) -> UserId {
    UserId(value)
}

fn lobby_with(players: impl IntoIterator<Item = i64>) -> ReadyLobby {
    let mut lobby = ReadyLobby::new(scope(), player(0), "2026-07-14T12:34:56");
    for (index, player_id) in players.into_iter().enumerate() {
        assert!(lobby.add_player_at(player(player_id), 100.0 + index as f64));
    }
    lobby
}

fn data(ids: impl IntoIterator<Item = i64>) -> BTreeMap<UserId, ReadycheckPlayerData> {
    ids.into_iter()
        .map(|id| {
            (
                player(id),
                ReadycheckPlayerData::named(format!("Player {id}")),
            )
        })
        .collect()
}

fn set_generation(
    service: &ReadycheckService,
    ids: impl IntoIterator<Item = i64>,
    created_at: f64,
) {
    let ids = ids.into_iter().map(player).collect::<BTreeSet<_>>();
    let player_data = ids
        .iter()
        .map(|id| (*id, ReadycheckPlayerData::named(format!("Player {}", id.0))))
        .collect();
    service.set_readycheck_state(
        scope(),
        ReadycheckStateInput {
            message_id: MESSAGE,
            channel_id: CHANNEL,
            lobby_ids: ids,
            player_data,
            created_at: Some(created_at),
            initial_reacted: BTreeSet::new(),
        },
    );
}

#[test]
fn test_add_player_sets_join_time() {
    let mut lobby = lobby_with([]);

    assert!(lobby.add_player_at(player(100), 1_768_307_696.123_456));

    assert_eq!(
        lobby.player_join_times.get(&player(100)),
        Some(&1_768_307_696.123_456)
    );
}

#[test]
fn test_regular_join_clears_legacy_conditional_state() {
    let mut lobby = lobby_with([]);
    lobby.legacy_conditional_players.insert(player(100));
    lobby.player_join_times.insert(player(100), 1_000_000.0);

    assert!(lobby.add_player_at(player(100), 2_000_000.0));

    assert_eq!(lobby.player_join_times[&player(100)], 1_000_000.0);
    assert!(lobby.players.contains(&player(100)));
    assert!(!lobby.legacy_conditional_players.contains(&player(100)));
}

#[test]
fn test_remove_player_clears_join_time() {
    let mut lobby = lobby_with([100]);
    assert!(lobby.player_join_times.contains_key(&player(100)));

    assert!(lobby.remove_player(player(100)));

    assert!(!lobby.player_join_times.contains_key(&player(100)));
}

#[test]
fn test_remove_nonexistent_player_no_error() {
    let mut lobby = lobby_with([]);

    assert!(!lobby.remove_player(player(999)));
    assert!(!lobby.player_join_times.contains_key(&player(999)));
}

#[test]
fn test_lobby_not_ready_under_10() {
    let lobby = lobby_with(0..9);

    assert!(lobby.total_count() < 10);
    assert!(!lobby.is_ready(10));
}

#[test]
fn test_lobby_ready_at_10() {
    let lobby = lobby_with(0..10);

    assert!(lobby.total_count() >= 10);
    assert!(lobby.is_ready(10));
}

#[test]
fn test_lobby_ignores_legacy_conditional_players() {
    let mut lobby = lobby_with(0..7);
    lobby.legacy_conditional_players = (7..10).map(player).collect();

    assert_eq!(lobby.total_count(), 7);
    assert!(!lobby.is_ready(10));
}

#[test]
fn test_ready_lobby_embed_recommends_readycheck_before_shuffle() {
    let embed = create_lobby_embed(
        LobbyEmbedRequest {
            regular_count: 10,
            ready_threshold: 10,
            guild_id: Some(42),
            ..LobbyEmbedRequest::default()
        },
        &[],
        &[],
        None,
    );

    let ready_field = embed
        .fields
        .iter()
        .find(|field| field.name == "✅ Ready!")
        .expect("ready field");
    assert_eq!(ready_field.value, "Run `/readycheck` before `/shuffle`.");
}

#[test]
fn test_set_readycheck_state_records_created_at() {
    let service = ReadycheckService::new();

    set_generation(&service, [1, 2], 1_000.0);

    assert_eq!(service.readycheck_created_at(scope()), Some(1_000.0));
}

#[test]
fn test_set_readycheck_state_defaults_created_at_to_now() {
    let service = ReadycheckService::new();
    let before = unix_time_now();
    service.set_readycheck_state(
        scope(),
        ReadycheckStateInput {
            message_id: MESSAGE,
            channel_id: CHANNEL,
            lobby_ids: BTreeSet::from([player(1)]),
            player_data: data([1]),
            created_at: None,
            initial_reacted: BTreeSet::new(),
        },
    );
    let after = unix_time_now();

    let timestamp = service
        .readycheck_created_at(scope())
        .expect("created timestamp");
    assert!((before..=after).contains(&timestamp));
}

#[test]
fn test_get_readycheck_created_at_defaults_none() {
    assert_eq!(
        ReadycheckService::new().readycheck_created_at(scope()),
        None
    );
}

#[test]
fn test_reset_lobby_clears_created_at() {
    let service = ReadycheckService::new();
    service.put_lobby(lobby_with([1]));
    set_generation(&service, [1], 1_000.0);

    service.reset_lobby(scope());

    assert_eq!(service.readycheck_created_at(scope()), None);
}

#[test]
fn test_snapshot_identifies_current_generation_and_copies_confirmations() {
    let service = ReadycheckService::new();
    set_generation(&service, [1, 2], 1_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(1), None));

    let snapshot = service
        .confirmation_snapshot(scope())
        .expect("current readycheck");
    assert_eq!(snapshot.message_id, MESSAGE);
    assert_eq!(snapshot.confirmed_ids, BTreeSet::from([player(1)]));

    assert!(service.add_readycheck_reaction(scope(), player(2), None));
    service.set_readycheck_state(
        scope(),
        ReadycheckStateInput {
            message_id: MessageId(333),
            channel_id: CHANNEL,
            lobby_ids: BTreeSet::from([player(1), player(2)]),
            player_data: data([1, 2]),
            created_at: Some(2_000.0),
            initial_reacted: BTreeSet::new(),
        },
    );

    assert_eq!(snapshot.confirmed_ids, BTreeSet::from([player(1)]));
    assert_eq!(
        service.confirmation_snapshot(scope()),
        Some(ConfirmationSnapshot {
            message_id: MessageId(333),
            confirmed_ids: BTreeSet::new(),
        })
    );
}

#[test]
fn test_snapshot_is_none_without_a_current_readycheck() {
    assert_eq!(
        ReadycheckService::new().confirmation_snapshot(scope()),
        None
    );
}

#[test]
fn test_player_who_joins_after_readycheck_can_confirm() {
    let service = ReadycheckService::new();
    assert!(service.join_lobby_at(scope(), player(1), 100.0));
    set_generation(&service, [1], 1_000.0);

    assert!(service.join_lobby_at(scope(), player(2), 200.0));

    assert!(service.add_readycheck_reaction(scope(), player(2), Some(MESSAGE),));
    assert_eq!(
        service.readycheck_reacted(scope()),
        BTreeSet::from([player(2)])
    );
}

#[test]
fn test_player_who_left_after_readycheck_cannot_confirm() {
    let service = ReadycheckService::new();
    assert!(service.join_lobby_at(scope(), player(1), 100.0));
    assert!(service.join_lobby_at(scope(), player(2), 200.0));
    set_generation(&service, [1, 2], 1_000.0);

    assert!(service.leave_lobby(scope(), player(2)));

    assert!(!service.add_readycheck_reaction(scope(), player(2), Some(MESSAGE),));
    assert!(service.readycheck_reacted(scope()).is_empty());
}

#[test]
fn test_roster_update_returns_departed_confirmations() {
    let service = ReadycheckService::new();
    set_generation(&service, [1, 2], 1_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(2), None));

    let update = service
        .update_readycheck_data(scope(), BTreeSet::from([player(1)]), data([1]), MESSAGE)
        .expect("current generation update");

    assert_eq!(update.removed_confirmations, BTreeSet::from([player(2)]));
    assert_eq!(
        service.readycheck_lobby_ids(scope()),
        BTreeSet::from([player(1)])
    );
    assert!(service.readycheck_reacted(scope()).is_empty());
}

#[test]
fn test_replaced_readycheck_rejects_old_roster_update() {
    let service = ReadycheckService::new();
    service.set_readycheck_state(
        scope(),
        ReadycheckStateInput {
            message_id: MessageId(222),
            channel_id: ChannelId(333),
            lobby_ids: BTreeSet::from([player(7)]),
            player_data: data([7]),
            created_at: Some(1_000.0),
            initial_reacted: BTreeSet::new(),
        },
    );

    let update =
        service.update_readycheck_data(scope(), BTreeSet::from([player(1)]), data([1]), MESSAGE);

    assert_eq!(update, None);
    assert_eq!(
        service.readycheck_lobby_ids(scope()),
        BTreeSet::from([player(7)])
    );
    assert_eq!(service.readycheck_player_data(scope()), data([7]));
}

#[test]
fn test_snapshot_copies_current_lobby_and_confirmations_together() {
    let service = ReadycheckService::new();
    let mut lobby = lobby_with([1, 2]);
    lobby.player_join_times = BTreeMap::from([(player(1), 100.5), (player(2), 200.5)]);
    service.put_lobby(lobby);
    set_generation(&service, [1, 2], 1_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(1), None));

    let snapshot = service
        .lobby_readycheck_snapshot(scope())
        .expect("open lobby snapshot");

    assert_eq!(
        snapshot.player_ids.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([player(1), player(2)])
    );
    assert_eq!(
        snapshot.player_join_times,
        BTreeMap::from([(player(1), 100.5), (player(2), 200.5)])
    );
    assert_eq!(
        snapshot.readycheck,
        Some(ConfirmationSnapshot {
            message_id: MESSAGE,
            confirmed_ids: BTreeSet::from([player(1)]),
        })
    );

    assert!(service.join_lobby_at(scope(), player(3), 300.5));
    let mut changed = service.lobby(scope()).expect("lobby");
    changed.player_join_times.insert(player(1), 999.5);
    service.put_lobby(changed);
    assert!(service.add_readycheck_reaction(scope(), player(2), None));

    // All snapshot fields are owned copies, unaffected by later mutations.
    assert_eq!(
        snapshot.player_join_times,
        BTreeMap::from([(player(1), 100.5), (player(2), 200.5)])
    );
    assert_eq!(
        snapshot.readycheck.expect("readycheck").confirmed_ids,
        BTreeSet::from([player(1)])
    );
}

#[test]
fn test_lobby_mutation_cannot_interleave_with_snapshot() {
    let service = ReadycheckService::new();
    let mut lobby = lobby_with(1..=10);
    lobby.player_join_times = (1..=10).map(|id| (player(id), id as f64)).collect();
    service.put_lobby(lobby);
    set_generation(&service, 1..=10, 1_000.0);
    for id in 1..=10 {
        assert!(service.add_readycheck_reaction(scope(), player(id), None,));
    }

    let (iteration_started_tx, iteration_started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let snapshot_service = service.clone();
    let snapshot_thread = thread::spawn(move || {
        snapshot_service.lobby_readycheck_snapshot_with_test_hook(scope(), || {
            iteration_started_tx
                .send(())
                .expect("announce locked snapshot");
            release_rx.recv().expect("release locked snapshot");
        })
    });
    iteration_started_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("snapshot acquired service lock");

    let (leave_started_tx, leave_started_rx) = mpsc::channel();
    let (leave_done_tx, leave_done_rx) = mpsc::channel();
    let leave_service = service.clone();
    let leave_thread = thread::spawn(move || {
        leave_started_tx.send(()).expect("announce leave attempt");
        leave_done_tx
            .send(leave_service.leave_lobby(scope(), player(10)))
            .expect("return leave result");
    });
    leave_started_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("leave attempted");
    assert!(
        leave_done_rx
            .recv_timeout(Duration::from_millis(50))
            .is_err()
    );

    release_tx.send(()).expect("release snapshot");
    let snapshot = snapshot_thread
        .join()
        .expect("snapshot thread")
        .expect("snapshot");
    assert!(
        leave_done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("leave completes after snapshot")
    );
    leave_thread.join().expect("leave thread");

    assert_eq!(
        snapshot.player_ids.into_iter().collect::<BTreeSet<_>>(),
        (1..=10).map(player).collect()
    );
    assert_eq!(
        snapshot.readycheck.expect("readycheck").confirmed_ids,
        (1..=10).map(player).collect()
    );
}

#[test]
fn test_remove_reaction_marks_player_declined() {
    let service = ReadycheckService::new();
    assert!(service.join_lobby_at(scope(), player(1), 100.0));
    set_generation(&service, [1], 1_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(1), None));

    assert!(service.remove_readycheck_reaction(scope(), player(1), None));

    assert_eq!(
        service.readycheck_declined(scope()),
        BTreeSet::from([player(1)])
    );
}

#[test]
fn test_removing_absent_reaction_does_not_mark_declined() {
    let service = ReadycheckService::new();
    assert!(service.join_lobby_at(scope(), player(1), 100.0));
    set_generation(&service, [1], 1_000.0);

    assert!(!service.remove_readycheck_reaction(scope(), player(1), None));
    assert!(service.readycheck_declined(scope()).is_empty());
}

#[test]
fn test_confirming_again_clears_declined_marker() {
    let service = ReadycheckService::new();
    assert!(service.join_lobby_at(scope(), player(1), 100.0));
    set_generation(&service, [1], 1_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(1), None));
    assert!(service.remove_readycheck_reaction(scope(), player(1), None));

    assert!(service.add_readycheck_reaction(scope(), player(1), None));

    assert!(service.readycheck_declined(scope()).is_empty());
}

#[test]
fn test_new_readycheck_generation_resets_declined() {
    let service = ReadycheckService::new();
    assert!(service.join_lobby_at(scope(), player(1), 100.0));
    set_generation(&service, [1], 1_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(1), None));
    assert!(service.remove_readycheck_reaction(scope(), player(1), None));

    service.set_readycheck_state(
        scope(),
        ReadycheckStateInput {
            message_id: MessageId(333),
            channel_id: CHANNEL,
            lobby_ids: BTreeSet::from([player(1)]),
            player_data: data([1]),
            created_at: Some(2_000.0),
            initial_reacted: BTreeSet::new(),
        },
    );

    assert!(service.readycheck_declined(scope()).is_empty());
}

#[test]
fn test_departed_player_declined_marker_is_pruned() {
    let service = ReadycheckService::new();
    assert!(service.join_lobby_at(scope(), player(1), 100.0));
    assert!(service.join_lobby_at(scope(), player(2), 200.0));
    set_generation(&service, [1, 2], 1_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(2), None));
    assert!(service.remove_readycheck_reaction(scope(), player(2), None));

    service
        .update_readycheck_data(scope(), BTreeSet::from([player(1)]), data([1]), MESSAGE)
        .expect("current generation");

    assert!(service.readycheck_declined(scope()).is_empty());
}

#[test]
fn test_reset_lobby_clears_declined() {
    let service = ReadycheckService::new();
    assert!(service.join_lobby_at(scope(), player(1), 100.0));
    set_generation(&service, [1], 1_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(1), None));
    assert!(service.remove_readycheck_reaction(scope(), player(1), None));

    service.reset_lobby(scope());

    assert!(service.readycheck_declined(scope()).is_empty());
}

fn command_ready_service() -> ReadycheckService {
    let service = ReadycheckService::new();
    let mut lobby = lobby_with([1, 2]);
    lobby.thread_id = Some(ChannelId(999));
    service.put_lobby(lobby);
    service
}

fn request(now: f64) -> ReadycheckCommandRequest {
    ReadycheckCommandRequest {
        guild_id: Some(GUILD),
        kind: LobbyKind::Open,
        invoker_id: player(1),
        invocation_channel_id: ChannelId(555),
        now,
        confirm_invoker: true,
        existing_message: ExistingMessageState::Unknown,
        minimum_players: 0,
    }
}

#[test]
fn command_below_minimum_player_count_is_rejected() {
    let service = command_ready_service();
    let mut too_small = request(10_000.0);
    too_small.minimum_players = MINIMUM_READYCHECK_PLAYERS;

    let failure = service
        .prepare_command(too_small, data([1, 2]))
        .expect_err("a 2-player lobby must not clear the minimum floor");

    assert_eq!(
        failure,
        ReadycheckCommandFailure::TooFewPlayers {
            minimum: MINIMUM_READYCHECK_PLAYERS,
            current: 2,
        }
    );
}

#[test]
fn command_at_minimum_player_count_is_allowed() {
    let service = ReadycheckService::new();
    let mut lobby = lobby_with(1..=MINIMUM_READYCHECK_PLAYERS as i64);
    lobby.thread_id = Some(ChannelId(999));
    service.put_lobby(lobby);
    let mut at_minimum = request(10_000.0);
    at_minimum.minimum_players = MINIMUM_READYCHECK_PLAYERS;

    let plan = service
        .prepare_command(at_minimum, data(1..=MINIMUM_READYCHECK_PLAYERS as i64))
        .expect("a lobby at the minimum floor clears it");

    assert_eq!(plan.mode, PublicationMode::New);
}

#[test]
fn stronger_concurrent_publication_reservation_is_atomic() {
    let service = command_ready_service();
    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let service = service.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            service.prepare_command(request(10_000.0), data([1, 2]))
        }));
    }
    barrier.wait();
    let results = handles
        .into_iter()
        .map(|handle| handle.join().expect("command thread"))
        .collect::<Vec<_>>();

    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| {
                matches!(result, Err(ReadycheckCommandFailure::PublicationInFlight))
            })
            .count(),
        1
    );
}

#[test]
fn stronger_stale_recovery_orders_transport_without_pruning() {
    let service = ReadycheckService::new();
    let mut lobby = lobby_with(1..=6);
    lobby.thread_id = Some(ChannelId(999));
    lobby.player_join_times = BTreeMap::from([
        (player(1), 0.0),
        (player(2), 0.0),
        (player(3), 9_500.0),
        (player(4), 0.0),
        (player(5), 0.0),
        (player(6), 0.0),
    ]);
    service.put_lobby(lobby);
    set_generation(&service, 1..=6, 8_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(4), None));
    let mut classifications = data(1..=6);
    classifications.get_mut(&player(6)).expect("player 6").group = ReadinessGroup::PlayingDota;
    let mut stale_request = request(10_000.0);
    stale_request.existing_message = ExistingMessageState::Available;

    let plan = service
        .prepare_command(stale_request, classifications)
        .expect("stale replacement plan");

    assert_eq!(plan.mode, PublicationMode::ReplaceStale);
    assert_eq!(service.lobby(scope()).expect("lobby").total_count(), 6);
    assert_eq!(
        plan.transport.operations,
        vec![
            ReadycheckTransportOperation::DeleteReadycheck {
                channel_id: CHANNEL,
                message_id: MESSAGE,
                requirement: DeliveryRequirement::BestEffort,
            },
            ReadycheckTransportOperation::PostReadycheck {
                thread_id: ChannelId(999),
                requirement: DeliveryRequirement::Required,
            },
            ReadycheckTransportOperation::ReactToPostedReadycheck {
                emoji: "✅",
                requirement: DeliveryRequirement::BestEffort,
            },
            ReadycheckTransportOperation::MirrorPing {
                channel_id: ChannelId(555),
                mentioned_users: (2..=6).map(player).collect(),
                requirement: DeliveryRequirement::Required,
            },
        ]
    );
}

#[test]
fn stronger_generation_permit_is_single_use_and_rejects_stale_commit() {
    let service = command_ready_service();
    let plan = service
        .prepare_command(request(10_000.0), data([1, 2]))
        .expect("new publication plan");
    let permit = plan.permit.expect("publication permit");

    assert_eq!(
        service.commit_publication(
            permit.clone(),
            MessageId(777),
            ChannelId(999),
            data([1, 2]),
            10_001.0,
        ),
        CommitPublicationResult::Applied
    );
    assert_eq!(
        service.commit_publication(
            permit,
            MessageId(778),
            ChannelId(999),
            data([1, 2]),
            10_002.0,
        ),
        CommitPublicationResult::StalePermit
    );
    assert_eq!(
        service
            .confirmation_snapshot(scope())
            .expect("committed generation")
            .message_id,
        MessageId(777)
    );
}

#[test]
fn stronger_completion_notification_is_exactly_once_per_generation() {
    let service = ReadycheckService::new();
    service.put_lobby(lobby_with([1, 2]));
    set_generation(&service, [1, 2], 1_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(1), None));
    assert!(service.add_readycheck_reaction(scope(), player(2), None));

    assert!(service.take_completion_notification(scope(), MESSAGE));
    assert!(!service.take_completion_notification(scope(), MESSAGE));
    assert!(!service.take_completion_notification(scope(), MessageId(999)));
}

#[test]
fn failed_completion_delivery_can_retry_only_the_current_generation() {
    let service = ReadycheckService::new();
    service.put_lobby(lobby_with([1, 2]));
    set_generation(&service, [1, 2], 1_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(1), None));
    assert!(service.add_readycheck_reaction(scope(), player(2), None));

    assert!(service.take_completion_notification(scope(), MESSAGE));
    assert!(!service.release_completion_notification(scope(), MessageId(999)));
    assert!(service.release_completion_notification(scope(), MESSAGE));
    assert!(service.take_completion_notification(scope(), MESSAGE));
}

#[test]
fn stronger_readycheck_state_is_isolated_by_signed_guild() {
    let service = ReadycheckService::new();
    let other_scope = LobbyScope::new(OTHER_GUILD, LobbyKind::Open);
    set_generation(&service, [-1], 1_000.0);
    service.set_readycheck_state(
        other_scope,
        ReadycheckStateInput {
            message_id: MessageId(-111),
            channel_id: ChannelId(-222),
            lobby_ids: BTreeSet::from([player(-1)]),
            player_data: data([-1]),
            created_at: Some(2_000.0),
            initial_reacted: BTreeSet::new(),
        },
    );

    assert!(service.add_readycheck_reaction(scope(), player(-1), None));
    assert!(service.add_readycheck_reaction(other_scope, player(-1), Some(MessageId(-111)),));

    assert_eq!(
        service.readycheck_reacted(scope()),
        BTreeSet::from([player(-1)])
    );
    assert_eq!(
        service.readycheck_reacted(other_scope),
        BTreeSet::from([player(-1)])
    );
}

fn staleness_service(ids: impl IntoIterator<Item = i64>) -> ReadycheckService {
    let service = ReadycheckService::new();
    let mut lobby = lobby_with(ids);
    lobby.thread_id = Some(ChannelId(999));
    service.put_lobby(lobby);
    service
}

fn grouped_data(entries: &[(i64, ReadinessGroup)]) -> BTreeMap<UserId, ReadycheckPlayerData> {
    entries
        .iter()
        .map(|(id, group)| {
            (
                player(*id),
                ReadycheckPlayerData {
                    name: format!("Player {id}"),
                    group: *group,
                    signals: String::new(),
                    joined_at: None,
                },
            )
        })
        .collect()
}

fn publish_new(
    service: &ReadycheckService,
    now: f64,
    player_data: BTreeMap<UserId, ReadycheckPlayerData>,
) -> ReadycheckCommandPlan {
    let plan = service
        .prepare_command(request(now), player_data.clone())
        .expect("prepare new readycheck");
    assert_eq!(plan.mode, PublicationMode::New);
    assert_eq!(
        service.commit_publication(
            plan.permit.clone().expect("new publication permit"),
            MESSAGE,
            CHANNEL,
            player_data,
            now,
        ),
        CommitPublicationResult::Applied
    );
    plan
}

#[test]
fn test_readycheck_allowed_under_10_players() {
    let service = staleness_service(1..=4);
    let plan = publish_new(&service, 1_000.0, data(1..=4));

    assert_eq!(plan.mode, PublicationMode::New);
    assert!(readycheck_description(4, 10).contains("need 6 more for a full game"));
}

#[test]
fn test_trigger_er_auto_counted_ready() {
    let service = staleness_service([1, 2]);
    let plan = publish_new(&service, 1_000.0, data([1, 2]));

    assert_eq!(plan.mention_ids, BTreeSet::from([player(2)]));
    assert_eq!(
        service.readycheck_reacted(scope()),
        BTreeSet::from([player(1)])
    );
}

#[test]
fn test_new_readycheck_accepts_reaction_before_checkmark_and_ping() {
    let service = staleness_service([1, 2]);
    let plan = publish_new(&service, 1_000.0, data([1, 2]));
    assert!(service.add_readycheck_reaction(scope(), player(2), Some(MESSAGE)));

    assert_eq!(
        service.readycheck_reacted(scope()),
        BTreeSet::from([player(1), player(2)])
    );
    assert!(matches!(
        plan.transport.operations.last(),
        Some(ReadycheckTransportOperation::MirrorPing { .. })
    ));
}

#[test]
fn test_new_readycheck_keeps_auto_confirms_when_ping_delivery_fails() {
    let service = staleness_service([1, 2]);
    let plan = publish_new(&service, 1_000.0, data([1, 2]));
    let mirror_delivery_failed = plan
        .transport
        .operations
        .iter()
        .any(|operation| matches!(operation, ReadycheckTransportOperation::MirrorPing { .. }));

    assert!(mirror_delivery_failed);
    assert_eq!(
        service.readycheck_reacted(scope()),
        BTreeSet::from([player(1)])
    );
}

#[test]
fn test_players_joined_under_ten_minutes_are_auto_counted_ready() {
    let service = staleness_service([1, 2, 3]);
    let player_data = grouped_data(&[
        (1, ReadinessGroup::Afk),
        (2, ReadinessGroup::Recent),
        (3, ReadinessGroup::Afk),
    ]);
    let plan = publish_new(&service, 2_000_000.0, player_data);

    assert_eq!(
        service.readycheck_reacted(scope()),
        BTreeSet::from([player(1), player(2)])
    );
    assert_eq!(plan.mention_ids, BTreeSet::from([player(3)]));
}

#[test]
fn test_fresh_refresh_edits_in_place_and_preserves_reacted() {
    let service = staleness_service(1..=10);
    publish_new(&service, 1_000.0, data(1..=10));
    assert!(service.add_readycheck_reaction(scope(), player(2), None));
    let mut refresh = request(1_121.0);
    refresh.existing_message = ExistingMessageState::Available;

    let plan = service
        .prepare_command(refresh, data(1..=10))
        .expect("fresh refresh");

    assert_eq!(plan.mode, PublicationMode::Refresh);
    assert!(service.readycheck_reacted(scope()).contains(&player(2)));
    assert_eq!(
        plan.transport.operations,
        [ReadycheckTransportOperation::EditReadycheck {
            channel_id: CHANNEL,
            message_id: MESSAGE,
            requirement: DeliveryRequirement::Required,
        }]
    );
}

#[test]
fn test_fresh_refresh_clears_departed_players_physical_reactions() {
    let service = staleness_service([1, 2, 3]);
    publish_new(&service, 1_000.0, data([1, 2, 3]));
    assert!(service.add_readycheck_reaction(scope(), player(2), None));
    assert!(service.leave_lobby(scope(), player(2)));
    let mut refresh = request(1_121.0);
    refresh.existing_message = ExistingMessageState::Available;

    let plan = service
        .prepare_command(refresh, data([1, 3]))
        .expect("refresh after departure");

    assert_eq!(
        service.readycheck_reacted(scope()),
        BTreeSet::from([player(1)])
    );
    assert!(readycheck_description(2, 10).starts_with("**2** players"));
    assert!(matches!(
        plan.transport.operations.first(),
        Some(ReadycheckTransportOperation::RemoveDepartedReaction {
            player_id: UserId(2),
            requirement: DeliveryRequirement::BestEffort,
            ..
        })
    ));
}

#[test]
fn test_refresh_invoker_reaching_ten_announces_shuffle() {
    let service = staleness_service(1..=10);
    publish_new(&service, 1_000.0, data(1..=10));
    for id in 2..10 {
        assert!(service.add_readycheck_reaction(scope(), player(id), None));
    }
    let mut refresh = request(1_121.0);
    refresh.invoker_id = player(10);
    refresh.existing_message = ExistingMessageState::Available;
    service
        .prepare_command(refresh, data(1..=10))
        .expect("invoker completes threshold");

    assert_eq!(service.readycheck_reacted(scope()).len(), 10);
    assert!(service.take_completion_notification(scope(), MESSAGE));
    assert!(ready_announcement(LobbyKind::Open, 10).contains("10+ players are ready"));
}

#[test]
fn test_stale_repost_deletes_old_and_resets_confirmations() {
    let service = staleness_service(1..=10);
    set_generation(&service, 1..=10, 0.0);
    assert!(service.add_readycheck_reaction(scope(), player(2), None));
    let mut stale = request(2_000.0);
    stale.existing_message = ExistingMessageState::Available;

    let plan = service
        .prepare_command(stale, data(1..=10))
        .expect("stale replacement");
    assert_eq!(plan.mode, PublicationMode::ReplaceStale);
    assert!(matches!(
        plan.transport.operations.first(),
        Some(ReadycheckTransportOperation::DeleteReadycheck { .. })
    ));
    assert_eq!(
        service.commit_publication(
            plan.permit.expect("replacement permit"),
            MessageId(222),
            CHANNEL,
            data(1..=10),
            2_000.0,
        ),
        CommitPublicationResult::Applied
    );
    assert_eq!(
        service.readycheck_reacted(scope()),
        BTreeSet::from([player(1)])
    );
}

#[test]
fn test_stale_repost_removes_no_one() {
    let service = staleness_service(1..=3);
    set_generation(&service, 1..=3, 5_000.0);

    let plan = service
        .prepare_command(request(7_000.0), data(1..=3))
        .expect("stale repost");

    assert_eq!(plan.mode, PublicationMode::ReplaceStale);
    assert_eq!(service.lobby(scope()).expect("lobby").total_count(), 3);
}

#[test]
fn halfway_reminder_targets_live_unconfirmed_members_once_and_refresh_rearms_it() {
    let service = staleness_service(1..=5);
    publish_new(
        &service,
        1_000.0,
        grouped_data(&[
            (1, ReadinessGroup::Afk),
            (2, ReadinessGroup::Recent),
            (3, ReadinessGroup::Afk),
            (4, ReadinessGroup::Afk),
            (5, ReadinessGroup::Afk),
        ]),
    );
    assert!(service.add_readycheck_reaction(scope(), player(3), Some(MESSAGE)));
    assert!(service.leave_lobby(scope(), player(4)));
    assert!(service.due_reminder(scope(), 1_209.9).is_none());
    let reminder = service.due_reminder(scope(), 1_210.0).unwrap();
    assert_eq!(reminder.unconfirmed, BTreeSet::from([player(5)]));
    assert!(!service.mark_reminder_sent(scope(), MessageId(999)));
    assert_eq!(service.due_reminder(scope(), 1_215.0), Some(reminder));
    assert!(service.mark_reminder_sent(scope(), MESSAGE));
    assert!(!service.mark_reminder_sent(scope(), MESSAGE));
    assert!(service.due_reminder(scope(), 1_220.0).is_none());

    let mut refresh = request(1_250.0);
    refresh.existing_message = ExistingMessageState::Available;
    service
        .prepare_command(refresh, data([1, 2, 3, 5]))
        .unwrap();
    assert!(service.due_reminder(scope(), 1_459.9).is_none());
    assert_eq!(
        service.due_reminder(scope(), 1_460.0).unwrap().unconfirmed,
        BTreeSet::from([player(5)])
    );
    assert!(service.due_reminder(scope(), 1_670.0).is_none());
    assert!(service.due_sweep(scope(), 1_669.9).is_none());
    assert!(service.due_sweep(scope(), 1_670.0).is_some());
}

#[test]
fn empty_halfway_reminder_can_be_consumed_without_pinging_a_late_joiner() {
    let service = staleness_service([1]);
    publish_new(&service, 1_000.0, data([1]));
    assert!(
        service
            .due_reminder(scope(), 1_210.0)
            .unwrap()
            .unconfirmed
            .is_empty()
    );
    assert!(service.mark_reminder_sent(scope(), MESSAGE));
    assert!(service.join_lobby_at(scope(), player(2), 1_211.0));
    assert!(service.due_reminder(scope(), 1_212.0).is_none());
    assert_eq!(
        service.due_sweep(scope(), 1_420.0).unwrap().unconfirmed,
        BTreeSet::from([player(2)])
    );
}

#[test]
fn test_sweep_is_not_due_before_the_response_deadline() {
    let service = staleness_service([1, 2, 3]);
    publish_new(&service, 1_000.0, data([1, 2, 3]));

    assert_eq!(
        service.due_sweep(scope(), 1_000.0 + READYCHECK_SWEEP_SECONDS - 1.0),
        None
    );
}

#[test]
fn test_due_sweep_names_unconfirmed_players_regardless_of_presence() {
    let service = staleness_service(1..=5);
    publish_new(
        &service,
        1_000.0,
        grouped_data(&[
            (1, ReadinessGroup::Afk),
            (2, ReadinessGroup::Recent),
            (3, ReadinessGroup::Ready),
            (4, ReadinessGroup::PlayingDota),
            (5, ReadinessGroup::Afk),
        ]),
    );
    assert!(service.add_readycheck_reaction(scope(), player(5), None));

    assert_eq!(
        service.due_sweep(scope(), 1_000.0 + READYCHECK_SWEEP_SECONDS),
        Some(ReadycheckSweep {
            message_id: MESSAGE,
            channel_id: CHANNEL,
            deadline_unix_seconds: 1_420,
            unconfirmed: BTreeSet::from([player(3), player(4)]),
        })
    );
}

#[test]
fn test_due_sweep_takes_a_player_who_explicitly_unreadied() {
    let service = staleness_service([1, 2, 3]);
    publish_new(&service, 1_000.0, data([1, 2, 3]));
    assert!(service.add_readycheck_reaction(scope(), player(2), None));
    assert!(service.add_readycheck_reaction(scope(), player(3), None));
    assert!(service.remove_readycheck_reaction(scope(), player(2), None));

    let sweep = service
        .due_sweep(scope(), 1_000.0 + READYCHECK_SWEEP_SECONDS)
        .expect("due sweep");

    assert_eq!(sweep.unconfirmed, BTreeSet::from([player(2)]));
}

#[test]
fn test_due_sweep_only_names_live_lobby_members() {
    let service = staleness_service([1, 2, 3]);
    publish_new(&service, 1_000.0, data([1, 2, 3]));
    assert!(service.leave_lobby(scope(), player(2)));

    let sweep = service
        .due_sweep(scope(), 1_000.0 + READYCHECK_SWEEP_SECONDS)
        .expect("due sweep");

    assert_eq!(sweep.unconfirmed, BTreeSet::from([player(3)]));
}

#[test]
fn test_completed_sweep_retires_the_ready_check() {
    let service = staleness_service([1, 2]);
    publish_new(&service, 1_000.0, data([1, 2]));

    assert_eq!(service.complete_sweep(scope(), MessageId(999)), None);
    assert!(
        service
            .due_sweep(scope(), 1_000.0 + READYCHECK_SWEEP_SECONDS)
            .is_some()
    );
    let retired = service
        .complete_sweep(scope(), MESSAGE)
        .expect("the swept generation is handed back for its final repaint");
    assert_eq!(retired.message_id, MESSAGE);
    assert_eq!(retired.reacted, BTreeSet::from([player(1)]));

    assert_eq!(service.readycheck_generation(scope()), None);
    assert_eq!(service.confirmation_snapshot(scope()), None);
    assert_eq!(service.due_sweep(scope(), 9_000.0), None);
    assert_eq!(service.complete_sweep(scope(), MESSAGE), None);
}

#[test]
fn test_retired_ready_check_ignores_reactions() {
    let service = staleness_service([1, 2]);
    publish_new(&service, 1_000.0, data([1, 2]));
    assert!(service.complete_sweep(scope(), MESSAGE).is_some());

    assert!(!service.add_readycheck_reaction(scope(), player(2), Some(MESSAGE)));
    assert!(!service.remove_readycheck_reaction(scope(), player(1), Some(MESSAGE)));
    assert_eq!(
        service
            .lobby_readycheck_snapshot(scope())
            .expect("open lobby")
            .readycheck,
        None
    );
}

#[test]
fn test_refresh_restarts_the_sweep_clock() {
    let service = staleness_service([1, 2]);
    publish_new(&service, 1_000.0, data([1, 2]));
    let mut refresh = request(1_121.0);
    refresh.existing_message = ExistingMessageState::Available;
    service
        .prepare_command(refresh, data([1, 2]))
        .expect("fresh refresh");

    assert_eq!(
        service.due_sweep(scope(), 1_000.0 + READYCHECK_SWEEP_SECONDS),
        None
    );
    let sweep = service
        .due_sweep(scope(), 1_121.0 + READYCHECK_SWEEP_SECONDS)
        .expect("sweep due at the refreshed deadline");
    assert_eq!(sweep.unconfirmed, BTreeSet::from([player(2)]));
}

#[test]
fn test_readycheck_after_a_completed_sweep_posts_a_new_one() {
    let service = staleness_service([1, 2]);
    publish_new(&service, 1_000.0, data([1, 2]));
    assert!(service.complete_sweep(scope(), MESSAGE).is_some());
    let mut repeat = request(1_400.0);
    repeat.existing_message = ExistingMessageState::Available;

    let plan = service
        .prepare_command(repeat, data([1, 2]))
        .expect("a retired ready check cannot be refreshed");

    assert_eq!(plan.mode, PublicationMode::New);
    assert!(matches!(
        plan.transport.operations.first(),
        Some(ReadycheckTransportOperation::PostReadycheck { .. })
    ));
    assert_eq!(
        service.commit_publication(
            plan.permit.expect("new publication permit"),
            MessageId(222),
            CHANNEL,
            data([1, 2]),
            1_400.0,
        ),
        CommitPublicationResult::Applied
    );
    assert!(
        service
            .due_sweep(scope(), 1_400.0 + READYCHECK_SWEEP_SECONDS)
            .is_some()
    );
}

#[test]
fn test_explicit_unready_is_not_reconfirmed_by_refresh() {
    let service = staleness_service([1, 2, 3]);
    let player_data = grouped_data(&[
        (1, ReadinessGroup::Afk),
        (2, ReadinessGroup::Recent),
        (3, ReadinessGroup::Afk),
    ]);
    publish_new(&service, 1_000.0, player_data.clone());
    assert!(service.remove_readycheck_reaction(scope(), player(2), None));
    let mut refresh = request(1_121.0);
    refresh.existing_message = ExistingMessageState::Available;
    service
        .prepare_command(refresh, player_data)
        .expect("fresh refresh");

    assert!(!service.readycheck_reacted(scope()).contains(&player(2)));
    assert!(service.readycheck_reacted(scope()).contains(&player(1)));
}

#[test]
fn test_explicit_unready_survives_other_player_leaving() {
    let service = staleness_service([1, 2, 3]);
    set_generation(&service, [1, 2, 3], 1_000.0);
    assert!(service.add_readycheck_reaction(scope(), player(2), None));
    assert!(service.remove_readycheck_reaction(scope(), player(2), None));
    assert!(service.leave_lobby(scope(), player(3)));
    let mut refresh = request(1_121.0);
    refresh.existing_message = ExistingMessageState::Available;
    service
        .prepare_command(refresh, data([1, 2]))
        .expect("sync after departure");

    assert!(!service.readycheck_reacted(scope()).contains(&player(2)));
}

#[test]
fn test_refresh_reconfirms_invoker_who_previously_unreadied() {
    let service = staleness_service([1, 2]);
    publish_new(&service, 1_000.0, data([1, 2]));
    assert!(service.remove_readycheck_reaction(scope(), player(1), None));
    let mut refresh = request(1_121.0);
    refresh.existing_message = ExistingMessageState::Available;
    service
        .prepare_command(refresh, data([1, 2]))
        .expect("invoker refresh");

    assert!(service.readycheck_reacted(scope()).contains(&player(1)));
    assert!(service.readycheck_declined(scope()).is_empty());
}

#[test]
fn test_reclicking_checkmark_after_unready_confirms_again() {
    let service = staleness_service([1, 2]);
    publish_new(
        &service,
        1_000.0,
        grouped_data(&[(1, ReadinessGroup::Afk), (2, ReadinessGroup::Recent)]),
    );
    assert!(service.remove_readycheck_reaction(scope(), player(2), None));
    assert!(service.add_readycheck_reaction(scope(), player(2), None));

    assert!(service.readycheck_reacted(scope()).contains(&player(2)));
    assert!(!service.readycheck_declined(scope()).contains(&player(2)));
}

#[test]
fn test_failed_reaction_removal_still_prunes_departed_confirmation() {
    let service = staleness_service([1, 2, 3]);
    publish_new(&service, 1_000.0, data([1, 2, 3]));
    assert!(service.add_readycheck_reaction(scope(), player(2), None));
    assert!(service.leave_lobby(scope(), player(2)));
    let mut refresh = request(1_121.0);
    refresh.existing_message = ExistingMessageState::Available;

    service
        .prepare_command(refresh, data([1, 3]))
        .expect("state sync succeeds independently of physical removal");

    assert_eq!(
        service.readycheck_reacted(scope()),
        BTreeSet::from([player(1)])
    );
}

#[test]
fn test_ready_announcement_uses_configured_threshold() {
    assert!(ready_announcement(LobbyKind::Open, 3).contains("3+ players are ready"));
    assert!(!ready_announcement(LobbyKind::Open, 3).contains("10+ players"));
}

#[test]
fn manual_ready_carries_over_after_the_previous_check_expires() {
    let service = staleness_service([1, 2]);
    let now = 1_000.0;
    publish_new(&service, now, data([1, 2]));
    assert!(service.add_readycheck_reaction_at(scope(), player(2), Some(MESSAGE), now));
    assert!(service.complete_sweep(scope(), MESSAGE).is_some());

    let plan = publish_new(&service, now + 301.0, data([1, 2]));

    assert!(service.readycheck_reacted(scope()).contains(&player(2)));
    assert!(!plan.mention_ids.contains(&player(2)));
}

#[test]
fn manual_ready_grace_expires_without_automatic_renewal() {
    for (elapsed, expected) in [(599.0, true), (600.0, false), (601.0, false)] {
        let service = staleness_service([1, 2]);
        publish_new(&service, 1_000.0, data([1, 2]));
        assert!(service.add_readycheck_reaction_at(scope(), player(2), Some(MESSAGE), 1_000.0));
        service.complete_sweep(scope(), MESSAGE);
        publish_new(&service, 1_301.0, data([1, 2]));
        service.complete_sweep(scope(), MESSAGE);

        let plan = publish_new(&service, 1_000.0 + elapsed, data([1, 2]));
        assert_eq!(
            service.readycheck_reacted(scope()).contains(&player(2)),
            expected
        );
        assert_eq!(!plan.mention_ids.contains(&player(2)), expected);
    }
}

#[test]
fn automatic_confirmations_do_not_create_manual_ready_credit() {
    let service = staleness_service([1, 2, 3]);
    publish_new(
        &service,
        1_000.0,
        grouped_data(&[
            (1, ReadinessGroup::Afk),
            (2, ReadinessGroup::Recent),
            (3, ReadinessGroup::Afk),
        ]),
    );
    assert!(service.auto_confirm_readycheck_player(scope(), player(3), Some(MESSAGE)));
    service.complete_sweep(scope(), MESSAGE);
    let mut next = request(1_301.0);
    next.confirm_invoker = false;
    let plan = service.prepare_command(next, data([1, 2, 3])).unwrap();
    service.commit_publication(
        plan.permit.unwrap(),
        MessageId(112),
        CHANNEL,
        data([1, 2, 3]),
        1_301.0,
    );
    assert!(service.readycheck_reacted(scope()).is_empty());
}

#[test]
fn manual_reaction_from_an_auto_confirmed_player_starts_the_grace_window() {
    let service = staleness_service([1, 2]);
    publish_new(
        &service,
        1_000.0,
        grouped_data(&[(1, ReadinessGroup::Afk), (2, ReadinessGroup::Recent)]),
    );
    // The roster is unchanged, but the explicit action must still be recorded.
    assert!(!service.add_readycheck_reaction_at(scope(), player(2), Some(MESSAGE), 1_300.0));
    service.complete_sweep(scope(), MESSAGE);
    publish_new(&service, 1_700.0, data([1, 2]));
    assert!(service.readycheck_reacted(scope()).contains(&player(2)));
}

#[test]
fn withdrawing_or_leaving_clears_manual_ready_credit() {
    for action in ["withdraw", "leave", "sync_leave", "reset"] {
        let service = staleness_service([1, 2]);
        publish_new(&service, 1_000.0, data([1, 2]));
        assert!(service.add_readycheck_reaction_at(scope(), player(2), Some(MESSAGE), 1_000.0));
        match action {
            "withdraw" => {
                assert!(service.remove_readycheck_reaction(scope(), player(2), Some(MESSAGE)));
            }
            "leave" => {
                assert!(service.leave_lobby(scope(), player(2)));
            }
            "sync_leave" => service.put_lobby(lobby_with([1])),
            "reset" => service.reset_lobby(scope()),
            _ => unreachable!(),
        }
        let mut lobby = lobby_with([1, 2]);
        lobby.thread_id = Some(CHANNEL);
        service.put_lobby(lobby);
        service.complete_sweep(scope(), MESSAGE);
        let plan = publish_new(&service, 1_301.0, data([1, 2]));
        assert!(
            !service.readycheck_reacted(scope()).contains(&player(2)),
            "{action}"
        );
        assert!(plan.mention_ids.contains(&player(2)), "{action}");
    }
}

#[test]
fn stale_reactions_and_other_scopes_do_not_grant_manual_ready_credit() {
    let service = staleness_service([1, 2, 3]);
    publish_new(&service, 1_000.0, data([1, 2, 3]));
    assert!(service.add_readycheck_reaction_at(scope(), player(2), Some(MESSAGE), 1_000.0));
    assert!(!service.add_readycheck_reaction_at(scope(), player(3), Some(MessageId(999)), 1_000.0));
    service.complete_sweep(scope(), MESSAGE);
    let plan = publish_new(&service, 1_301.0, data([1, 2, 3]));
    assert!(plan.mention_ids.contains(&player(3)));
    for other_scope in [
        LobbyScope::new(OTHER_GUILD, LobbyKind::Open),
        LobbyScope::new(GUILD, LobbyKind::LowSkill),
    ] {
        let mut lobby = lobby_with([1, 2]);
        lobby.scope = other_scope;
        lobby.thread_id = Some(CHANNEL);
        service.put_lobby(lobby);
        let mut next = request(1_301.0);
        next.guild_id = Some(other_scope.guild_id);
        next.kind = other_scope.kind;
        let plan = service.prepare_command(next, data([1, 2])).unwrap();
        assert!(plan.mention_ids.contains(&player(2)));
        service.commit_publication(
            plan.permit.unwrap(),
            MessageId(112),
            CHANNEL,
            data([1, 2]),
            1_301.0,
        );
        assert!(!service.readycheck_reacted(other_scope).contains(&player(2)));
    }
}

#[test]
fn manual_ready_is_decided_when_the_new_check_starts_but_withdrawal_still_wins() {
    for withdraw in [false, true] {
        let service = staleness_service([1, 2]);
        publish_new(&service, 1_000.0, data([1, 2]));
        assert!(service.add_readycheck_reaction_at(scope(), player(2), Some(MESSAGE), 1_000.0));
        let plan = service
            .prepare_command(request(1_599.0), data([1, 2]))
            .unwrap();
        assert!(!plan.mention_ids.contains(&player(2)));
        if withdraw {
            assert!(service.remove_readycheck_reaction(scope(), player(2), Some(MESSAGE)));
        }
        service.commit_publication(
            plan.permit.unwrap(),
            MessageId(112),
            CHANNEL,
            data([1, 2]),
            1_601.0,
        );
        assert_eq!(
            service.readycheck_reacted(scope()).contains(&player(2)),
            !withdraw
        );
    }
}
