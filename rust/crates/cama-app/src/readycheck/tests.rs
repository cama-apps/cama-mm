use std::collections::{BTreeMap, BTreeSet};
use std::sync::Barrier;
use std::thread;

use cama_domain::guild::GuildId;

use super::*;

const GUILD: GuildId = GuildId(42);
const MESSAGE: MessageId = MessageId(111);
const NEXT_MESSAGE: MessageId = MessageId(222);
const THREAD: ChannelId = ChannelId(999);

fn scope() -> LobbyScope {
    LobbyScope::new(GUILD, LobbyKind::Open)
}

fn player(value: i64) -> UserId {
    UserId(value)
}

fn players(ids: impl IntoIterator<Item = i64>) -> BTreeSet<UserId> {
    ids.into_iter().map(player).collect()
}

fn grouped_data(
    entries: impl IntoIterator<Item = (i64, ReadinessGroup)>,
) -> BTreeMap<UserId, ReadycheckPlayerData> {
    entries
        .into_iter()
        .map(|(id, group)| {
            (
                player(id),
                ReadycheckPlayerData {
                    name: format!("Player {id}"),
                    group,
                    ..ReadycheckPlayerData::default()
                },
            )
        })
        .collect()
}

fn data(ids: impl IntoIterator<Item = i64>) -> BTreeMap<UserId, ReadycheckPlayerData> {
    grouped_data(ids.into_iter().map(|id| (id, ReadinessGroup::Afk)))
}

fn lobby(ids: impl IntoIterator<Item = i64>) -> ReadycheckService {
    let service = ReadycheckService::new();
    roster(&service, ids);
    service
}

fn roster(service: &ReadycheckService, ids: impl IntoIterator<Item = i64>) {
    service.put_lobby(scope(), players(ids), Some(THREAD));
}

/// Player 1 runs `/readycheck` and there is no message to refresh.
fn request(now: f64) -> ReadycheckCommandRequest {
    ReadycheckCommandRequest {
        scope: scope(),
        invoker_id: player(1),
        confirm_invoker: true,
        message_available: false,
        minimum_players: 0,
        now,
    }
}

fn refresh_request(now: f64) -> ReadycheckCommandRequest {
    ReadycheckCommandRequest {
        message_available: true,
        ..request(now)
    }
}

fn permit(plan: &ReadycheckCommandPlan) -> ReadycheckPermit {
    match &plan.publication {
        ReadycheckPublication::Post { permit, .. } => permit.clone(),
        ReadycheckPublication::Refresh { .. } => panic!("expected a new message"),
    }
}

/// Run `/readycheck` and post its message.
fn publish(
    service: &ReadycheckService,
    request: ReadycheckCommandRequest,
    message_id: MessageId,
    player_data: BTreeMap<UserId, ReadycheckPlayerData>,
) -> ReadycheckCommandPlan {
    let plan = service
        .prepare_command(request, player_data.clone())
        .expect("prepare a new ready check");
    assert_eq!(
        service.commit_publication(permit(&plan), message_id, THREAD, player_data, request.now),
        CommitPublicationResult::Applied
    );
    plan
}

/// An open ready check that player 1 started at `now`.
fn published(ids: impl IntoIterator<Item = i64> + Clone, now: f64) -> ReadycheckService {
    let service = lobby(ids.clone());
    publish(&service, request(now), MESSAGE, data(ids));
    service
}

fn react(service: &ReadycheckService, id: i64) -> bool {
    service.add_readycheck_reaction(scope(), player(id), MESSAGE, 1_000.0)
}

fn withdraw(service: &ReadycheckService, id: i64) -> bool {
    service.remove_readycheck_reaction(scope(), player(id), MESSAGE)
}

fn generation(service: &ReadycheckService) -> ReadycheckGeneration {
    service
        .readycheck_generation(scope())
        .expect("current ready check")
}

fn reacted(service: &ReadycheckService) -> BTreeSet<UserId> {
    generation(service).reacted
}

fn declined(service: &ReadycheckService) -> BTreeSet<UserId> {
    generation(service).declined
}

#[test]
fn description_and_announcement_name_the_configured_threshold() {
    assert_eq!(
        readycheck_description(4, 10),
        "**4** players in lobby — need 6 more for a full game"
    );
    assert_eq!(readycheck_description(10, 10), "**10** players in lobby");
    assert!(ready_announcement(LobbyKind::Open, 3).contains("3+ players are ready"));
}

#[test]
fn refused_commands_say_why_and_leave_the_cooldown_alone() {
    let service = ReadycheckService::new();
    let attempt =
        |request: ReadycheckCommandRequest| service.prepare_command(request, data([1, 2]));
    assert_eq!(
        attempt(request(1_000.0)),
        Err(ReadycheckCommandFailure::NoLobby)
    );
    service.put_lobby(scope(), players([1, 2]), None);
    assert_eq!(
        attempt(ReadycheckCommandRequest {
            minimum_players: 3,
            ..request(1_000.0)
        }),
        Err(ReadycheckCommandFailure::TooFewPlayers {
            minimum: 3,
            current: 2
        })
    );
    assert_eq!(
        attempt(ReadycheckCommandRequest {
            invoker_id: player(9),
            ..request(1_000.0)
        }),
        Err(ReadycheckCommandFailure::NotMember)
    );
    assert_eq!(
        attempt(request(1_000.0)),
        Err(ReadycheckCommandFailure::NoThread)
    );

    roster(&service, [1, 2]);
    let plan = attempt(ReadycheckCommandRequest {
        minimum_players: 2,
        ..request(1_000.0)
    })
    .expect("a lobby at the minimum is allowed");
    assert_eq!(
        attempt(request(1_000.0)),
        Err(ReadycheckCommandFailure::PublicationInFlight)
    );
    service.abort_publication(&permit(&plan));
    assert_eq!(
        attempt(request(1_010.5)),
        Err(ReadycheckCommandFailure::Cooldown {
            retry_after_seconds: 110
        })
    );
    assert!(attempt(request(1_120.0)).is_ok());
}

#[test]
fn only_one_of_two_simultaneous_commands_may_post() {
    let service = lobby([1, 2]);
    let barrier = Barrier::new(2);
    let results = thread::scope(|threads| {
        [(); 2]
            .map(|()| {
                threads.spawn(|| {
                    barrier.wait();
                    service.prepare_command(request(10_000.0), data([1, 2]))
                })
            })
            .map(|handle| handle.join().expect("command thread"))
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(results.contains(&Err(ReadycheckCommandFailure::PublicationInFlight)));
}

#[test]
fn a_permit_commits_once() {
    let service = lobby([1, 2]);
    let plan = publish(&service, request(1_000.0), MESSAGE, data([1, 2]));
    let commit_again =
        || service.commit_publication(permit(&plan), NEXT_MESSAGE, THREAD, data([1, 2]), 1_002.0);
    assert_eq!(commit_again(), CommitPublicationResult::StalePermit);
    assert_eq!(generation(&service).message_id, MESSAGE);

    service.reset_lobby(scope());
    assert_eq!(commit_again(), CommitPublicationResult::StalePermit);
    assert_eq!(service.readycheck_generation(scope()), None);
}

#[test]
fn the_invoker_and_recent_joiners_are_confirmed_from_the_start() {
    let service = lobby([1, 2, 3]);
    let plan = publish(
        &service,
        request(1_000.0),
        MESSAGE,
        grouped_data([
            (1, ReadinessGroup::Afk),
            (2, ReadinessGroup::Recent),
            (3, ReadinessGroup::Ready),
        ]),
    );
    assert_eq!(plan.mention_ids, players([3]));
    assert_eq!(reacted(&service), players([1, 2]));
}

#[test]
fn an_unconfirmed_invoker_is_pinged_like_everyone_else() {
    let service = lobby([1, 2]);
    let plan = publish(
        &service,
        ReadycheckCommandRequest {
            confirm_invoker: false,
            ..request(1_000.0)
        },
        MESSAGE,
        data([1, 2]),
    );
    assert_eq!(plan.mention_ids, players([1, 2]));
    assert!(reacted(&service).is_empty());
}

#[test]
fn only_current_lobby_members_can_confirm() {
    let service = published([1, 2], 1_000.0);
    roster(&service, [1, 3]);
    assert!(react(&service, 3), "joined after the ready check");
    assert!(!react(&service, 2), "left after the ready check");
    assert!(!service.add_readycheck_reaction(scope(), player(3), MessageId(9), 1_000.0));
    assert_eq!(reacted(&service), players([1, 3]));
}

#[test]
fn withdrawing_declines_until_the_player_confirms_again() {
    let service = published([1, 2], 1_000.0);
    assert!(!withdraw(&service, 2), "never confirmed");
    assert!(declined(&service).is_empty());

    assert!(react(&service, 2));
    assert!(!service.remove_readycheck_reaction(scope(), player(2), MessageId(9)));
    assert!(withdraw(&service, 2));
    assert_eq!(declined(&service), players([2]));
    assert!(!service.auto_confirm_readycheck_player(scope(), player(2), MESSAGE));

    assert!(react(&service, 2));
    assert!(declined(&service).is_empty());
    assert_eq!(reacted(&service), players([1, 2]));
}

#[test]
fn a_roster_update_forgets_the_answers_of_players_who_left() {
    let service = published([1, 2, 3], 1_000.0);
    assert!(react(&service, 2));
    assert!(react(&service, 3));
    assert!(withdraw(&service, 3));

    assert!(!service.update_readycheck_data(scope(), data([7]), MessageId(9)));
    assert_eq!(generation(&service).lobby_ids, players([1, 2, 3]));

    assert!(service.update_readycheck_data(scope(), data([1]), MESSAGE));
    let generation = generation(&service);
    assert_eq!(generation.lobby_ids, players([1]));
    assert_eq!(generation.player_data, data([1]));
    assert_eq!(generation.reacted, players([1]));
    assert!(generation.declined.is_empty());
}

#[test]
fn a_refresh_keeps_answers_and_reports_confirmations_of_leavers() {
    let service = published([1, 2, 3, 4], 1_000.0);
    assert!(react(&service, 2));
    assert!(react(&service, 3));
    assert!(react(&service, 4));
    assert!(withdraw(&service, 4));
    assert!(withdraw(&service, 1));
    roster(&service, [1, 3, 4]);

    let plan = service
        .prepare_command(refresh_request(1_120.0), data([1, 3, 4]))
        .expect("refresh");

    assert_eq!(
        plan,
        ReadycheckCommandPlan {
            mention_ids: players([4]),
            publication: ReadycheckPublication::Refresh {
                departed_confirmations: players([2]),
            },
        }
    );
    let generation = generation(&service);
    assert_eq!(generation.message_id, MESSAGE);
    assert_eq!(generation.lobby_ids, players([1, 3, 4]));
    assert_eq!(generation.reacted, players([1, 3]));
    assert_eq!(generation.declined, players([4]));
}

#[test]
fn a_missing_message_is_posted_again() {
    let service = published([1, 2], 1_000.0);
    let plan = publish(&service, request(1_120.0), NEXT_MESSAGE, data([1, 2]));
    assert!(matches!(
        plan.publication,
        ReadycheckPublication::Post {
            thread_id: THREAD,
            stale_message: None,
            ..
        }
    ));
    assert_eq!(generation(&service).message_id, NEXT_MESSAGE);
}

#[test]
fn an_outdated_ready_check_is_replaced_and_starts_over() {
    let service = published([1, 2, 3], 1_000.0);
    assert!(react(&service, 2));
    assert!(react(&service, 3));
    assert!(withdraw(&service, 3));
    let now = 1_000.0 + READYCHECK_STALE_SECONDS + 1.0;

    let plan = publish(
        &service,
        refresh_request(now),
        NEXT_MESSAGE,
        data([1, 2, 3]),
    );

    assert_eq!(plan.mention_ids, players([2, 3]));
    assert!(matches!(
        plan.publication,
        ReadycheckPublication::Post {
            stale_message: Some((THREAD, MESSAGE)),
            ..
        }
    ));
    assert_eq!(reacted(&service), players([1]));
    assert!(declined(&service).is_empty());
    assert!(!react(&service, 2), "the old message no longer counts");
}

#[test]
fn completion_is_announced_once_when_enough_members_confirm() {
    let service = published([1, 2, 3], 1_000.0);
    let take = |message_id, threshold| {
        service.take_completion_notification_at_threshold(scope(), message_id, threshold)
    };
    assert!(!take(MESSAGE, 2));
    assert!(react(&service, 2));
    assert!(!take(MESSAGE, 0));
    assert!(!take(NEXT_MESSAGE, 2));
    assert!(take(MESSAGE, 2));
    assert!(!take(MESSAGE, 2));

    // A failed announcement may be retried, but only for this ready check.
    assert!(!service.release_completion_notification(scope(), NEXT_MESSAGE));
    assert!(service.release_completion_notification(scope(), MESSAGE));
    assert!(!service.release_completion_notification(scope(), MESSAGE));
    roster(&service, [1, 3]);
    assert!(!take(MESSAGE, 2), "a confirmed player left");
    roster(&service, [1, 2, 3]);
    assert!(take(MESSAGE, 2));
}

#[test]
fn guilds_and_lobby_kinds_do_not_share_ready_checks() {
    let service = published([1, 2], 1_000.0);
    assert!(react(&service, 2));
    for other in [
        LobbyScope::new(GuildId(-42), LobbyKind::Open),
        LobbyScope::new(GUILD, LobbyKind::LowSkill),
    ] {
        service.put_lobby(other, players([1, 2]), Some(THREAD));
        let plan = publish(
            &service,
            ReadycheckCommandRequest {
                scope: other,
                ..request(1_301.0)
            },
            NEXT_MESSAGE,
            data([1, 2]),
        );
        assert_eq!(plan.mention_ids, players([2]), "{other:?}");
        let confirmed = service
            .readycheck_generation(other)
            .expect("other ready check")
            .reacted;
        assert_eq!(confirmed, players([1]), "{other:?}");
    }
    assert_eq!(generation(&service).message_id, MESSAGE);
}

#[test]
fn halfway_reminder_targets_live_unconfirmed_members_once_and_refresh_rearms_it() {
    let service = lobby(1..=5);
    publish(
        &service,
        request(1_000.0),
        MESSAGE,
        grouped_data([
            (1, ReadinessGroup::Afk),
            (2, ReadinessGroup::Recent),
            (3, ReadinessGroup::Afk),
            (4, ReadinessGroup::Afk),
            (5, ReadinessGroup::Afk),
        ]),
    );
    assert!(react(&service, 3));
    roster(&service, [1, 2, 3, 5]);
    assert!(service.due_reminder(scope(), 1_209.9).is_none());
    let reminder = service.due_reminder(scope(), 1_210.0).unwrap();
    assert_eq!(reminder.unconfirmed, players([5]));
    assert!(!service.mark_reminder_sent(scope(), NEXT_MESSAGE));
    assert_eq!(service.due_reminder(scope(), 1_215.0), Some(reminder));
    assert!(service.mark_reminder_sent(scope(), MESSAGE));
    assert!(!service.mark_reminder_sent(scope(), MESSAGE));
    assert!(service.due_reminder(scope(), 1_220.0).is_none());

    service
        .prepare_command(refresh_request(1_250.0), data([1, 2, 3, 5]))
        .unwrap();
    assert!(service.due_reminder(scope(), 1_459.9).is_none());
    assert_eq!(
        service.due_reminder(scope(), 1_460.0).unwrap().unconfirmed,
        players([5])
    );
    assert!(service.due_reminder(scope(), 1_670.0).is_none());
    assert!(service.due_sweep(scope(), 1_669.9).is_none());
    assert!(service.due_sweep(scope(), 1_670.0).is_some());
}

#[test]
fn empty_halfway_reminder_can_be_consumed_without_pinging_a_late_joiner() {
    let service = published([1], 1_000.0);
    let reminder = service.due_reminder(scope(), 1_210.0).unwrap();
    assert!(reminder.unconfirmed.is_empty());
    assert!(service.mark_reminder_sent(scope(), MESSAGE));
    roster(&service, [1, 2]);
    assert!(service.due_reminder(scope(), 1_212.0).is_none());
    assert_eq!(
        service.due_sweep(scope(), 1_420.0).unwrap().unconfirmed,
        players([2])
    );
}

#[test]
fn a_due_sweep_names_unconfirmed_members_regardless_of_presence() {
    let service = lobby(1..=6);
    publish(
        &service,
        request(1_000.0),
        MESSAGE,
        grouped_data([
            (1, ReadinessGroup::Afk),
            (2, ReadinessGroup::Recent),
            (3, ReadinessGroup::Ready),
            (4, ReadinessGroup::PlayingDota),
            (5, ReadinessGroup::Afk),
            (6, ReadinessGroup::Afk),
        ]),
    );
    assert!(withdraw(&service, 2));
    assert!(react(&service, 5));
    roster(&service, 1..=5);

    assert_eq!(service.due_sweep(scope(), 1_419.0), None);
    assert_eq!(
        service.due_sweep(scope(), 1_420.0),
        Some(ReadycheckSweep {
            message_id: MESSAGE,
            channel_id: THREAD,
            deadline_unix_seconds: 1_420,
            unconfirmed: players([2, 3, 4]),
        })
    );
}

#[test]
fn a_completed_sweep_retires_the_ready_check() {
    let service = published([1, 2], 1_000.0);
    assert_eq!(service.complete_sweep(scope(), NEXT_MESSAGE), None);
    let retired = service
        .complete_sweep(scope(), MESSAGE)
        .expect("the swept ready check comes back for its final repaint");
    assert_eq!(retired.message_id, MESSAGE);
    assert_eq!(retired.reacted, players([1]));

    assert_eq!(service.readycheck_generation(scope()), None);
    assert_eq!(service.due_sweep(scope(), 9_000.0), None);
    assert_eq!(service.complete_sweep(scope(), MESSAGE), None);
    assert!(!react(&service, 2));
    assert!(!withdraw(&service, 1));

    // Its message is still there, but a retired check cannot be refreshed.
    let plan = publish(
        &service,
        refresh_request(1_400.0),
        NEXT_MESSAGE,
        data([1, 2]),
    );
    assert!(matches!(
        plan.publication,
        ReadycheckPublication::Post {
            stale_message: None,
            ..
        }
    ));
    assert!(service.due_sweep(scope(), 1_820.0).is_some());
}

#[test]
fn a_recent_manual_confirmation_carries_over_without_renewing_itself() {
    for (elapsed, carried) in [(599.0, true), (600.0, false), (601.0, false)] {
        let service = published([1, 2], 1_000.0);
        assert!(react(&service, 2));
        service.complete_sweep(scope(), MESSAGE);
        publish(&service, request(1_301.0), MESSAGE, data([1, 2]));
        assert!(reacted(&service).contains(&player(2)));
        service.complete_sweep(scope(), MESSAGE);

        let plan = publish(&service, request(1_000.0 + elapsed), MESSAGE, data([1, 2]));
        assert_eq!(reacted(&service).contains(&player(2)), carried, "{elapsed}");
        assert_eq!(plan.mention_ids.contains(&player(2)), !carried, "{elapsed}");
    }
}

#[test]
fn automatic_confirmations_do_not_carry_over() {
    let service = lobby([1, 2, 3]);
    publish(
        &service,
        request(1_000.0),
        MESSAGE,
        grouped_data([
            (1, ReadinessGroup::Afk),
            (2, ReadinessGroup::Recent),
            (3, ReadinessGroup::Afk),
        ]),
    );
    assert!(service.auto_confirm_readycheck_player(scope(), player(3), MESSAGE));
    service.complete_sweep(scope(), MESSAGE);
    publish(
        &service,
        ReadycheckCommandRequest {
            confirm_invoker: false,
            ..request(1_301.0)
        },
        NEXT_MESSAGE,
        data([1, 2, 3]),
    );
    assert!(reacted(&service).is_empty());
}

#[test]
fn a_reaction_from_an_auto_confirmed_player_starts_the_carry_over() {
    let service = lobby([1, 2]);
    publish(
        &service,
        request(1_000.0),
        MESSAGE,
        grouped_data([(1, ReadinessGroup::Afk), (2, ReadinessGroup::Recent)]),
    );
    // The roster is unchanged, but the explicit action must still be recorded.
    assert!(!service.add_readycheck_reaction(scope(), player(2), MESSAGE, 1_300.0));
    service.complete_sweep(scope(), MESSAGE);
    publish(&service, request(1_700.0), NEXT_MESSAGE, data([1, 2]));
    assert!(reacted(&service).contains(&player(2)));
}

#[test]
fn withdrawing_or_leaving_ends_the_carry_over() {
    for action in ["withdraw", "leave", "reset"] {
        let service = published([1, 2], 1_000.0);
        assert!(react(&service, 2));
        match action {
            "withdraw" => assert!(withdraw(&service, 2)),
            "leave" => roster(&service, [1]),
            _ => service.reset_lobby(scope()),
        }
        roster(&service, [1, 2]);
        service.complete_sweep(scope(), MESSAGE);
        let plan = publish(&service, request(1_301.0), NEXT_MESSAGE, data([1, 2]));
        assert_eq!(reacted(&service), players([1]), "{action}");
        assert_eq!(plan.mention_ids, players([2]), "{action}");
    }
}

#[test]
fn carry_over_is_decided_when_the_check_starts_but_withdrawing_still_wins() {
    for withdrew in [false, true] {
        let service = published([1, 2], 1_000.0);
        assert!(react(&service, 2));
        let plan = service
            .prepare_command(request(1_599.0), data([1, 2]))
            .unwrap();
        assert!(plan.mention_ids.is_empty());
        if withdrew {
            assert!(withdraw(&service, 2));
        }
        service.commit_publication(permit(&plan), NEXT_MESSAGE, THREAD, data([1, 2]), 1_601.0);
        assert_eq!(reacted(&service).contains(&player(2)), !withdrew);
    }
}
