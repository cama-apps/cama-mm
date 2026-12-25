use std::collections::HashSet;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use gif::{ColorOutput, DecodeOptions};

use super::*;
use crate::test_support::fast_migrated_database;

const UPLOAD_LIMIT: usize = 4 * 1024 * 1024;

struct NoNames;

impl NeonPlayerNames for NoNames {
    fn cached_display_name(&self, _guild_id: i64, _discord_id: i64) -> Option<String> {
        None
    }
}

/// A service for hooks that never reach the one-time store.
fn service() -> NeonDegenService {
    service_at(Path::new("unused.db"))
}

fn service_at(database: &Path) -> NeonDegenService {
    NeonDegenService::new(
        NeonConfig::default(),
        NeonEventRepository::new(database),
        Arc::new(NoNames),
    )
}

fn text(result: &NeonResult) -> &str {
    result.text_block.as_deref().expect("text block")
}

#[test]
fn freefall_needs_a_high_balance_before_the_spin() {
    let mut low = service();
    low.queue_rolls([0.99, 0.0]);
    assert!(low.on_wheel_loss(7, 42, -10, 99, -1).is_none());

    let mut high = service();
    high.queue_rolls([0.99, 0.0]);
    let result = high
        .on_wheel_loss(7, 42, -10, 100, -1)
        .expect("freefall animation");
    assert!(result.text_block.is_none());
    assert_eq!(result.gif_file.map(|gif| gif.kind), Some("freefall"));
    assert_eq!(high.observed_chances(), &[0.30, 0.25]);

    let mut ordinary = service();
    ordinary.queue_rolls([0.0]);
    let result = ordinary
        .on_wheel_loss(7, 42, -10, 100, 90)
        .expect("ordinary loss line");
    assert!(result.gif_file.is_none());
    assert!(result.text_block.is_some());
}

#[test]
fn big_wins_roll_from_the_minimum_payout_up_to_ninety_five_percent() {
    let mut neon = service();
    neon.queue_rolls([1.0, 1.0, 1.0, 0.0]);
    let mut win =
        |payout| neon.on_big_win(7, 42, BigWinSource::Match, payout, BigWinFlavor::TopDog);
    assert!(win(499).is_none());
    assert!(win(500).is_none());
    assert!(win(5_000).is_none());
    assert!(win(50_000).is_none());
    let result = win(5_000).expect("big-win animation");
    assert!(text(&result).contains("[LEDGER] +5,000 JC settled."));
    let gif = result.gif_file.expect("big-win attachment");
    assert_eq!(gif.kind, "bigwin");
    assert_eq!(gif.frame_durations_ms.len(), 40);
    assert_eq!(neon.observed_chances(), &[0.14, 0.95, 0.95, 0.95]);
}

#[test]
fn test_lightning_hook_preserves_total_and_player_count() {
    let mut neon = service();
    neon.queue_rolls([0.0]);
    let result = neon
        .on_lightning_bolt(7, 42, 500, 9)
        .expect("Lightning result");
    let text = result.text_block.expect("Lightning text");
    assert!(text.contains("Accounts levied: 9"));
    assert!(text.contains("Total extracted: 500 JC"));
}

#[test]
fn test_tip_hook_prefers_surveillance_then_layer_one() {
    let mut surveillance = service();
    surveillance.queue_rolls([0.0]);
    let result = surveillance
        .on_tip(7, 42, "Sender", "Recipient", 25, 1)
        .expect("surveillance result");
    assert!(text(&result).contains("Reserve fee: 1 JC"));
    assert_eq!(surveillance.observed_chances(), &[0.05]);

    let mut one_liner = service();
    one_liner.queue_rolls([0.99, 0.0]);
    let result = one_liner
        .on_tip(7, 42, "Sender", "Recipient", 25, 1)
        .expect("layer one result");
    assert!(text(&result).contains("Amount: 25 JC"));
    assert_eq!(one_liner.observed_chances(), &[0.05, 0.20]);
}

#[test]
fn test_ansi_block_wraps_in_code_block() {
    let result = ansi_block("hello");
    assert!(result.starts_with("```ansi\n"));
    assert!(result.ends_with("\n```"));
    assert!(result.contains("hello"));
}

#[test]
fn test_ascii_box_creates_bordered_box() {
    let result = ascii_box(&["line1", "line2"], 20);
    assert!(result.contains('+'));
    assert!(result.contains('-'));
    assert!(result.contains('|'));
}

#[test]
fn test_corrupt_text_modifies_text_at_high_intensity() {
    let original = "abcdefghijklmnop";
    let corrupted = corrupt_text(original, 1.0, &mut RollSource::seeded(7));
    assert_ne!(corrupted, original);
    assert_eq!(corrupted.chars().count(), original.chars().count());
}

#[test]
fn test_corrupt_text_preserves_spaces() {
    let original = "hello world test";
    for seed in 1..=20 {
        let corrupted = corrupt_text(original, 1.0, &mut RollSource::seeded(seed));
        assert_eq!(corrupted.chars().nth(5), Some(' '));
        assert_eq!(corrupted.chars().nth(11), Some(' '));
    }
}

#[test]
fn test_corrupt_text_zero_intensity_is_passthrough() {
    let original = "hello world";
    assert_eq!(
        corrupt_text(original, 0.0, &mut RollSource::seeded(3)),
        original
    );
}

#[test]
fn test_render_contains_signature_keyword_bankruptcy() {
    let result = render_bankruptcy_filing("User", 300, 2);
    assert!(result.contains("```ansi"));
    assert!(result.contains("BANKRUPTCY"));
}

#[test]
fn test_render_contains_signature_keyword_debt_collector() {
    let result = render_debt_collector("User", 400);
    assert!(result.contains("```ansi"));
    assert!(result.contains("DEBT"));
}

#[test]
fn test_render_contains_signature_keyword_system_breach() {
    let result = render_system_breach("User");
    assert!(result.contains("BREACH"));
    assert!(result.contains("SYSTEM"));
}

#[test]
fn test_render_contains_signature_keyword_negative_loan() {
    let result = render_negative_loan("User", 50, -200);
    assert!(result.contains("RECURSIVE"));
    assert!(result.contains("DEBT"));
}

#[test]
fn test_render_contains_signature_keyword_don_loss_box() {
    let result = render_don_loss_box("User", 100);
    assert!(result.contains("DOUBLE"));
    assert!(result.contains("NOTHING"));
}

#[test]
fn test_rivalry_render_labels_head_to_head_games() {
    let result = render_rivalry_detected("Winner", "Loser", 10, 80.0);
    assert!(result.contains("Games against:"));
    assert!(!result.contains("Games together:"));
}

#[test]
fn test_all_renders_produce_ansi_block_under_45_lines() {
    let renders = [
        render_balance_check("User", 100),
        render_balance_check("User", -200),
        render_bet_placed(50, "radiant", 1),
        render_bet_placed(50, "dire", 5),
        render_loan_taken(100, 120),
        render_cooldown_hit("loan"),
        render_bankruptcy_filing("User", 300, 1),
        render_debt_collector("User", 400),
        render_system_breach("User"),
        render_balance_zero("User"),
        render_negative_loan("User", 50, -200),
        render_wheel_bankrupt("User", -100),
        render_don_win("User", 200),
        render_don_lose("User", 100),
        render_don_loss_box("User", 100),
        render_coinflip("Winner", "Loser"),
        render_registration("NewUser"),
        render_lobby_join("QueueUser", 7, &mut RollSource::seeded(41)),
        render_gamba_spectator("Watcher"),
    ];
    for render in renders {
        assert!(render.contains("```ansi"));
        assert!(render.matches('\n').count() <= 45);
    }
}

#[test]
fn every_bankruptcy_gets_a_line_and_milestone_filings_an_animation() {
    for (filing, animation) in [
        (1, Some("void_welcome")),
        (2, None),
        (3, Some("terminal_crash")),
    ] {
        let result = service()
            .on_bankruptcy(123, 456, "Alice", 300, filing)
            .expect("bankruptcy line");
        assert!(text(&result).contains("BANKRUPTCY"));
        assert_eq!(
            result.gif_file.map(|gif| gif.kind),
            animation,
            "filing {filing}"
        );
    }
}

#[test]
fn the_terminal_crash_names_the_bankrupt_player() {
    let gif = service()
        .on_bankruptcy(123, 456, "Alice", 200, 3)
        .and_then(|result| result.gif_file)
        .expect("terminal crash attachment");
    assert_eq!(gif.bytes, GifAsset::terminal_crash("Alice", 3).bytes);
}

#[test]
fn a_line_mutes_the_player_until_the_cooldown_passes() {
    let mut neon = service();
    assert!(neon.on_bankruptcy(123, 456, "Alice", 100, 2).is_some());
    neon.queue_rolls([0.0; 3]);
    assert!(neon.on_balance_check(123, 456, 100).is_none());
    assert!(
        neon.observed_chances().is_empty(),
        "a muted player never rolls"
    );
    assert!(neon.on_balance_check(124, 456, 100).is_some());
    assert!(neon.on_balance_check(123, 457, 100).is_some());

    let last = neon.last_fired.get_mut(&(123, 456)).expect("last line");
    *last -= neon.config.cooldown_seconds;
    let result = neon
        .on_balance_check(123, 456, 100)
        .expect("the cooldown has passed");
    assert!(text(&result).contains("CREDIT CHECK"));
}

#[test]
fn a_disabled_service_stays_silent() {
    let mut neon = service();
    neon.config.enabled = false;
    neon.queue_rolls([0.0; 4]);
    assert!(neon.on_balance_check(123, 456, 100).is_none());
    assert!(neon.on_bankruptcy(123, 456, "Alice", 300, 5).is_none());
    assert!(
        neon.on_double_or_nothing(123, 456, true, 100, 200)
            .is_none()
    );
    assert!(neon.on_registration(123, 456, "Alice").is_none());
    assert!(neon.observed_chances().is_empty());
}

#[test]
fn leveraged_bets_roll_twice_the_chance() {
    let mut neon = service();
    neon.queue_rolls([1.0, 0.0]);
    assert!(neon.on_bet_placed(999, 456, 50, 1, "radiant").is_none());
    let result = neon
        .on_bet_placed(999, 456, 50, 2, "radiant")
        .expect("forced wager line");
    assert!(text(&result).contains("Position: 50 JC on radiant"));
    assert_eq!(neon.observed_chances(), &[0.10, 0.20]);
}

#[test]
fn betting_settlement_hooks_match_python_thresholds_and_roll_order() {
    let mut debt = service();
    debt.queue_rolls([0.79, 0.29]);
    let result = debt
        .on_leverage_loss(999, 456, 5, -500)
        .expect("leveraged debt trigger");
    assert!(result.gif_file.is_some());
    assert_eq!(debt.observed_chances(), &[0.80, 0.30]);

    let mut zero = service();
    zero.queue_rolls([0.69]);
    let result = zero.on_bet_lost(998, 456, 0).expect("zero-balance trigger");
    assert!(text(&result).contains("BALANCE ZERO"));
    assert_eq!(zero.observed_chances(), &[0.70]);
}

#[test]
fn settlement_lines_ignore_the_cooldown() {
    let mut neon = service();
    assert!(neon.on_bankruptcy(1, 2, "Alice", 200, 1).is_some());
    neon.queue_rolls([0.0]);
    assert!(neon.on_bet_lost(1, 2, -500).is_some());
    assert_eq!(neon.observed_chances(), &[0.90]);
}

#[test]
fn betting_rare_neon_candidates_keep_python_thresholds_and_layers() {
    let mut all_in = service();
    all_in.queue_rolls([0.0]);
    let result = all_in
        .on_all_in_bet(999, 456, 90, 100)
        .expect("forced all-in trigger");
    assert!(text(&result).contains("Portfolio exposure: 90%"));
    assert_eq!(all_in.observed_chances(), &[0.35]);

    let mut last_second = service();
    last_second.queue_rolls([0.0]);
    let result = last_second
        .on_last_second_bet(998, 456, 12)
        .expect("forced last-second trigger");
    assert!(text(&result).contains("Time remaining: 12s"));
    assert_eq!(last_second.observed_chances(), &[0.05]);
}

#[test]
fn one_time_lines_fire_once_per_player_and_guild() {
    let database = fast_migrated_database();
    let mut neon = service_at(database.path());
    assert!(neon.on_degen_milestone(123, 456, 89).is_none());
    let result = neon
        .on_degen_milestone(123, 456, 95)
        .expect("first degen milestone");
    assert_eq!(
        result.gif_file.map(|gif| gif.kind),
        Some("degen_certificate")
    );
    assert!(neon.on_degen_milestone(123, 456, 95).is_none());
    assert!(neon.on_degen_milestone(123, 789, 95).is_some());

    let mut restarted = service_at(database.path());
    assert!(restarted.on_degen_milestone(123, 456, 95).is_none());
    restarted.queue_rolls([0.0; 2]);
    assert!(restarted.on_registration(123, 456, "Alice").is_some());
    assert!(restarted.on_registration(123, 456, "Alice").is_none());
}

#[test]
fn one_time_betting_lines_wait_for_a_winning_roll() {
    let database = fast_migrated_database();
    let mut neon = service_at(database.path());
    neon.queue_rolls([1.0, 0.0, 0.0]);
    assert!(neon.on_first_leverage_bet(997, 456, 1).is_none());
    assert!(neon.on_first_leverage_bet(997, 456, 5).is_none());
    let result = neon
        .on_first_leverage_bet(997, 456, 5)
        .expect("a missed roll does not use up the line");
    assert!(text(&result).contains("First leverage: 5x"));
    assert!(neon.on_first_leverage_bet(997, 456, 5).is_none());

    neon.queue_rolls([0.0; 2]);
    assert!(neon.on_100_bets_milestone(996, 456, 99).is_none());
    let result = neon
        .on_100_bets_milestone(996, 456, 100)
        .expect("forced 100-bet line");
    assert!(text(&result).contains("Total wagers: 100"));
    assert!(neon.on_100_bets_milestone(996, 456, 100).is_none());
}

#[test]
fn a_one_time_line_that_cannot_be_saved_stays_silent() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut neon = service_at(&directory.path().join("missing.db"));
    assert!(neon.on_degen_milestone(123, 456, 95).is_none());
}

#[test]
fn notable_winner_prefers_largest_openskill_display_gain() {
    let history = vec![
        RatingHistorySnapshot {
            discord_id: 1,
            rating_before: Some(1_500.0),
            rating_after: Some(1_520.0),
            openskill_mu_before: Some(40.0),
            openskill_mu_after: Some(40.2),
            expected_team_win_prob: Some(0.55),
        },
        RatingHistorySnapshot {
            discord_id: 2,
            rating_before: Some(1_500.0),
            rating_after: Some(1_505.0),
            openskill_mu_before: Some(40.0),
            openskill_mu_after: Some(41.0),
            expected_team_win_prob: Some(0.55),
        },
    ];
    let (winner, details) = choose_notable_winner(&history, &[1, 2], &CamaOpenSkillSystem::new())
        .expect("notable winner");
    assert_eq!(winner, 2);
    assert_eq!(details.rating_change, Some(50.0));
    assert_eq!(details.rating_change_system, Some("openskill"));
    assert_eq!(details.glicko_rating_change, Some(5.0));
    assert_eq!(details.openskill_rating_change, Some(50));
    assert!(details.is_big_gainer);
}

#[test]
fn notable_winner_prefers_an_underdog_before_rating_gain() {
    let history = vec![
        RatingHistorySnapshot {
            discord_id: 1,
            rating_before: Some(1_500.0),
            rating_after: Some(1_550.0),
            openskill_mu_before: None,
            openskill_mu_after: None,
            expected_team_win_prob: Some(0.44),
        },
        RatingHistorySnapshot {
            discord_id: 2,
            rating_before: Some(1_500.0),
            rating_after: Some(1_600.0),
            openskill_mu_before: None,
            openskill_mu_after: None,
            expected_team_win_prob: Some(0.30),
        },
    ];
    let (winner, details) = choose_notable_winner(&history, &[1, 2], &CamaOpenSkillSystem::new())
        .expect("underdog winner");
    assert_eq!(winner, 2);
    assert!(details.is_underdog);
    assert_eq!(details.expected_win_prob, Some(0.30));
}

#[test]
fn loans_warn_louder_when_they_deepen_debt() {
    let mut neon = service();
    neon.queue_rolls([0.0, 0.0]);
    let ordinary = neon
        .on_loan(777, 456, 50, 60, false)
        .expect("forced ordinary loan");
    let negative = neon
        .on_loan(777, 456, 50, 200, true)
        .expect("a loan taken in debt ignores the cooldown");
    assert_eq!(text(&ordinary), render_loan_taken(50, 60));
    assert_eq!(
        text(&negative),
        render_negative_loan(UNKNOWN_PLAYER, 50, -200)
    );
    assert_eq!(neon.observed_chances(), &[0.50, 0.80]);
}

#[test]
fn test_post_match_debrief_uses_settlement_facts_and_notable_chance() {
    let mut service = service();
    let context = JopatPostMatchContext {
        winner_name: Some("Winner".to_owned()),
        payout: 500,
        ..JopatPostMatchContext::default()
    };
    service.queue_rolls([0.0]);
    let result = service
        .on_post_match_debrief(&context)
        .expect("forced notable debrief");
    assert!(text(&result).contains("500"));
    assert_eq!(service.observed_chances(), &[0.55]);
}

#[test]
fn test_post_match_debrief_uses_base_chance_for_ordinary_match() {
    let mut service = service();
    let context = JopatPostMatchContext {
        winner_name: Some("Winner".to_owned()),
        ..JopatPostMatchContext::default()
    };
    service.queue_rolls([0.99]);
    assert!(service.on_post_match_debrief(&context).is_none());
    assert_eq!(service.observed_chances(), &[0.35]);
}

#[test]
fn test_post_match_debrief_keeps_ansi_text_when_gif_roll_misses() {
    let mut service = service();
    let context = JopatPostMatchContext {
        loser_name: Some("Loser".to_owned()),
        loss: 500,
        leverage: 5,
        ..JopatPostMatchContext::default()
    };
    service.queue_rolls([0.0, 0.99]);
    let result = service
        .on_post_match_debrief(&context)
        .expect("forced extreme debrief");
    assert!(result.gif_file.is_none());
    assert!(text(&result).starts_with("```ansi\n"));
    assert!(text(&result).contains("JOPA-T"));
    assert_eq!(service.observed_chances(), &[0.75, 0.50]);
}

#[test]
fn test_post_match_debrief_composes_authored_gif_after_text_gate() {
    let mut service = service();
    let context = JopatPostMatchContext {
        loser_name: Some("Alice".to_owned()),
        loss: 600,
        leverage: 5,
        ..JopatPostMatchContext::default()
    };
    service.queue_rolls([0.0, 0.0]);
    let result = service
        .on_post_match_debrief(&context)
        .expect("forced themed debrief");
    assert!(text(&result).contains("JOPA-T"));
    let gif = result.gif_file.expect("buyback-denied post-match GIF");
    assert_eq!(gif.kind, "buyback_denied");
    assert!(gif.frame_durations_ms.len() >= 2);
    assert!(gif.bytes.len() > 1_000);
    assert_eq!(service.observed_chances(), &[0.75, 0.50]);
}

#[test]
fn test_rivalry_hook_requires_one_sided_ten_game_record() {
    let mut service = service();
    service.queue_rolls([0.0]);
    let result = service
        .on_rivalry_detected(456, 123, 124, 10, 80.0)
        .expect("forced rivalry hook");
    assert!(text(&result).contains("RIVALRY DETECTED"));
    assert_eq!(service.observed_chances(), &[0.01]);
    assert!(
        service
            .on_rivalry_detected(456, 123, 124, 9, 80.0)
            .is_none()
    );
}

#[test]
fn double_or_nothing_escalates_with_the_amount_lost() {
    let mut neon = service();
    let win = neon
        .on_double_or_nothing(123, 456, true, 100, 200)
        .expect("a win always gets a line");
    assert_eq!(text(&win), render_don_win(UNKNOWN_PLAYER, 200));
    let small = neon
        .on_double_or_nothing(123, 456, false, 20, 0)
        .expect("a loss always gets a line");
    assert_eq!(text(&small), render_don_lose(UNKNOWN_PLAYER, 20));
    assert!(neon.observed_chances().is_empty());

    neon.queue_rolls([0.0, 0.0]);
    let medium = neon
        .on_double_or_nothing(123, 456, false, 80, 0)
        .expect("forced loss box");
    assert_eq!(text(&medium), render_don_loss_box(UNKNOWN_PLAYER, 80));
    assert!(medium.gif_file.is_none());
    let large = neon
        .on_double_or_nothing(123, 456, false, 200, 0)
        .expect("forced loss animation");
    assert!(large.gif_file.is_some());
    assert_eq!(neon.observed_chances(), &[0.80, 0.18]);
}

#[test]
fn a_draft_coinflip_names_both_captains() {
    let mut neon = service();
    neon.queue_rolls([0.0]);
    let result = neon
        .on_draft_coinflip(456, 1001, 1002)
        .expect("forced coinflip");
    assert_eq!(
        text(&result),
        render_coinflip(UNKNOWN_PLAYER, UNKNOWN_PLAYER)
    );
}

#[test]
fn draft_captain_symmetry_uses_python_threshold_and_chance() {
    let mut matching_service = service();
    matching_service.queue_rolls([0.0]);
    let result = matching_service
        .on_captain_symmetry(456, 1001, 1002, -50)
        .expect("forced symmetry");
    assert!(text(&result).contains("Rating delta: 50"));

    let mut over_threshold = service();
    over_threshold.queue_rolls([0.0]);
    assert!(
        over_threshold
            .on_captain_symmetry(456, 1001, 1002, 51)
            .is_none()
    );
}

#[test]
fn draft_bomb_pot_uses_python_chance_and_media_contract() {
    let mut service = service();
    service.queue_rolls([0.0]);
    let result = service.on_bomb_pot(125, 10).expect("forced bomb pot");
    assert!(text(&result).contains("Pool size: 125 JC"));
    assert_eq!(
        result.gif_file.as_ref().map(|gif| gif.kind),
        Some("bomb_pot")
    );
}

#[test]
fn lobby_join_varies_copy_for_the_same_name_and_position() {
    let mut messages = HashSet::new();
    for sample in [0.0, 0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875, 1.0] {
        let mut lobby = service();
        lobby.queue_rolls([0.0, sample]);
        let result = lobby
            .on_lobby_join(500, 456, "QueueUser", 7)
            .expect("forced lobby join trigger");
        let message = text(&result);
        assert!(message.starts_with("```ansi\nQUEUE JOIN\n"));
        assert!(message.contains("Client: QueueUser\nPosition: 7\n"));
        assert!(message.ends_with("\n```"));
        assert_eq!(lobby.observed_chances(), &[0.03]);
        messages.insert(message.to_owned());
    }
    assert!(
        messages.len() >= 8,
        "queue joins should have a range of closing lines"
    );
}

#[test]
fn lobby_join_and_gamba_spectator_use_exact_trigger_chances_and_cooldown() {
    let mut lobby = service();
    lobby.queue_rolls([0.0]);
    let joined = lobby
        .on_lobby_join(500, 456, "QueueUser", 7)
        .expect("forced lobby join trigger");
    assert!(text(&joined).contains("QueueUser"));
    assert!(text(&joined).contains("7"));
    assert_eq!(lobby.observed_chances(), &[0.03]);
    lobby.queue_rolls([0.0]);
    assert!(
        lobby.on_gamba_spectator(500, 456, "QueueUser").is_none(),
        "lobby Neon triggers share the user/guild cooldown"
    );

    let mut spectator = service();
    spectator.queue_rolls([0.0]);
    let watched = spectator
        .on_gamba_spectator(501, 456, "Watcher")
        .expect("forced spectator trigger");
    assert!(text(&watched).contains("Watcher"));
    assert_eq!(spectator.observed_chances(), &[0.05]);
}

#[test]
fn test_terminal_crash_gif_preserves_frame_timing_and_seekability() {
    let gif = GifAsset::terminal_crash("TestUser", 5);
    assert_eq!(gif.frame_durations_ms.len(), 58);
    assert_eq!(&gif.frame_durations_ms[..10], &[120; 10]);
    assert_eq!(gif.frame_durations_ms.iter().sum::<u32>(), 68_100);
    assert_eq!(gif.frame_durations_ms.last(), Some(&60_000));
}

#[test]
fn test_terminal_crash_gif_carries_bankruptcy_inputs_through_all_phases() {
    let alice = GifAsset::terminal_crash("Alice", 5);
    let bob = GifAsset::terminal_crash("Bob", 5);
    let later_filing = GifAsset::terminal_crash("Alice", 6);

    assert_ne!(alice.bytes, bob.bytes);
    assert_ne!(alice.bytes, later_filing.bytes);
    let (frames, durations) = decoded_neon_gif(&alice);
    assert_eq!(frames.len(), 58);
    assert_eq!(durations, alice.frame_durations_ms);
    assert!(frames[0] != frames[9], "cursor phase should animate");
    assert!(frames[30] != frames[49], "breakdown noise should animate");
    assert!(frames[50].iter().all(|pixel| *pixel == COLOR_BLACK));
    assert!(frames[57] != frames[50], "reboot must leave the black hold");
}

fn decoded_neon_gif(asset: &GifAsset) -> (Vec<Vec<u8>>, Vec<u32>) {
    let mut options = DecodeOptions::new();
    options.set_color_output(ColorOutput::Indexed);
    let mut decoder = options
        .read_info(Cursor::new(&asset.bytes))
        .expect("decode native Neon GIF");
    assert_eq!((decoder.width(), decoder.height()), (400, 300));
    assert!(
        decoder
            .global_palette()
            .is_some_and(|palette| palette.starts_with(NEON_GIF_PALETTE))
    );
    let mut frames = Vec::new();
    let mut durations = Vec::new();
    while let Some(frame) = decoder.read_next_frame().expect("read native Neon frame") {
        assert!(
            frame.palette.is_none(),
            "Neon frames share the global palette"
        );
        frames.push(frame.buffer.to_vec());
        durations.push(u32::from(frame.delay) * 10);
    }
    (frames, durations)
}

#[test]
fn native_neon_gifs_are_animated_seekable_and_parameterized() {
    let assets = [
        create_void_welcome_gif("Alice"),
        create_debt_collector_gif("Alice", 500),
        create_freefall_gif("Alice", 200, 0),
        create_degen_certificate_gif("Alice", 95),
        create_don_coin_flip_gif("Alice", 200),
        create_bomb_pot_gif(1_000, 10),
        GifAsset::terminal_crash("Alice", 5),
    ];
    for asset in &assets {
        assert!(asset.bytes.len() < UPLOAD_LIMIT, "{}", asset.kind);
        let (frames, durations) = decoded_neon_gif(asset);
        assert!(
            frames.len() >= 30,
            "{} should have authored animation phases",
            asset.kind
        );
        assert_eq!(frames.len(), asset.frame_durations_ms.len());
        assert_eq!(durations, asset.frame_durations_ms);
        assert!(frames.windows(2).any(|pair| pair[0] != pair[1]));
        assert_eq!(durations.last(), Some(&60_000));
        assert!(
            asset
                .bytes
                .windows(11)
                .any(|window| window == b"NETSCAPE2.0")
        );
    }

    assert_ne!(
        create_void_welcome_gif("Alice").bytes,
        create_void_welcome_gif("Bob").bytes
    );
    assert_ne!(
        create_debt_collector_gif("Alice", 500).bytes,
        create_debt_collector_gif("Alice", 900).bytes
    );
    assert_ne!(
        create_freefall_gif("Alice", 200, 0).bytes,
        create_freefall_gif("Alice", 400, 0).bytes
    );
    assert_ne!(
        create_degen_certificate_gif("Alice", 95).bytes,
        create_degen_certificate_gif("Alice", 99).bytes
    );
    assert_ne!(
        create_don_coin_flip_gif("Alice", 200).bytes,
        create_don_coin_flip_gif("Alice", 300).bytes
    );
    assert_ne!(
        create_bomb_pot_gif(1_000, 10).bytes,
        create_bomb_pot_gif(2_000, 10).bytes
    );
    let streak = create_streak_record_gif("Alice", 12);
    let (frames, durations) = decoded_neon_gif(&streak);
    assert_eq!(frames.len(), 45);
    assert_eq!(durations, streak.frame_durations_ms);
    assert_eq!(durations.last(), Some(&60_000));
    assert_ne!(
        create_streak_record_gif("Alice", 12).bytes,
        create_streak_record_gif("Alice", 13).bytes
    );
}

#[test]
fn games_milestone_uses_exact_python_set_and_gif_promotion() {
    let mut neon = service();
    neon.queue_rolls([0.0]);
    assert_eq!(neon.on_games_milestone(1, 2, 9), None);
    neon.queue_rolls([0.0]);
    let small = neon
        .on_games_milestone(1, 2, 50)
        .expect("50-game milestone");
    assert!(small.gif_file.is_none());

    let mut neon = service();
    neon.queue_rolls([0.0]);
    let large = neon
        .on_games_milestone(1, 2, 100)
        .expect("100-game milestone");
    assert_eq!(
        large.gif_file.as_ref().map(|gif| gif.kind),
        Some("degen_certificate")
    );
}

#[test]
fn win_streak_record_requires_new_record_and_promotes_eight_plus() {
    let mut neon = service();
    neon.queue_rolls([0.0]);
    assert!(neon.on_win_streak_record(1, 2, 5, 5).is_none());
    neon.queue_rolls([0.0]);
    let ordinary = neon
        .on_win_streak_record(1, 2, 7, 5)
        .expect("new seven-win record");
    assert!(ordinary.gif_file.is_none());

    let mut neon = service();
    neon.queue_rolls([0.0]);
    let extreme = neon
        .on_win_streak_record(1, 2, 8, 4)
        .expect("new eight-win record");
    assert_eq!(
        extreme.gif_file.as_ref().map(|gif| gif.kind),
        Some("streak_record")
    );
}

#[test]
fn test_sanitized_model_output_is_fenced_and_bounded() {
    let model_output = format!(
        "first ``` escape @everyone <@123> \u{1b}[2J\u{1b}]8;;https://example.invalid\u{7}\u{009b}31m\u{202e}\n{}",
        (0..8)
            .map(|index| format!("line-{index} {}", "x".repeat(900)))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let result = ansi_block(&sanitize_llm_terminal_text(&model_output, 1_800));
    assert_eq!(result.matches("```").count(), 2);
    assert!(!result.contains("@everyone"));
    assert!(!result.contains("<@123>"));
    assert!(!result.contains("\u{1b}[2J"));
    assert!(!result.contains("example.invalid"));
    assert!(!result.contains('\u{009b}'));
    assert!(!result.contains('\u{202e}'));
    assert!(result.chars().count() <= 2_000);
    assert!(result.lines().count() <= 6);
}

struct FixedNeonNames;

impl NeonPlayerNames for FixedNeonNames {
    fn cached_display_name(&self, guild_id: i64, discord_id: i64) -> Option<String> {
        match (guild_id, discord_id) {
            (456, 987_654_321) => Some("Ledger Larry".to_owned()),
            (456, 987_650_000) => Some("<@987650000>".to_owned()),
            _ => None,
        }
    }
}

fn named_service() -> NeonDegenService {
    NeonDegenService::new(
        NeonConfig::default(),
        NeonEventRepository::new("unused.db"),
        Arc::new(FixedNeonNames),
    )
}

const NAMED_PLAYER: i64 = 987_654_321;
const MENTION_NAMED_PLAYER: i64 = 987_650_000;
const UNNAMED_PLAYER: i64 = 987_651_234;

fn assert_no_id_digits(copy: &str) {
    for id in [NAMED_PLAYER, MENTION_NAMED_PLAYER, UNNAMED_PLAYER] {
        let digits = id.to_string();
        assert!(!copy.contains(&digits[digits.len() - 4..]), "{copy}");
    }
}

#[test]
fn test_neon_copy_names_players_by_resolved_display_name() {
    let mut service = named_service();
    service.queue_rolls([0.0]);
    let copy = text(
        &service
            .on_balance_check(NAMED_PLAYER, 456, 100)
            .expect("forced trigger"),
    )
    .to_owned();
    assert!(copy.contains("Ledger Larry"), "{copy}");
    assert_no_id_digits(&copy);
}

#[test]
fn test_neon_copy_never_falls_back_to_id_digits_or_mentions() {
    let mut unnamed = service();
    unnamed.queue_rolls([0.0]);
    let copy = text(
        &unnamed
            .on_balance_check(UNNAMED_PLAYER, 456, 100)
            .expect("forced trigger"),
    )
    .to_owned();
    assert!(copy.contains("Unknown player"), "{copy}");
    assert_no_id_digits(&copy);

    let mut service = named_service();
    service.queue_rolls([0.0]);
    let rivalry = text(
        &service
            .on_rivalry_detected(456, MENTION_NAMED_PLAYER, UNNAMED_PLAYER, 10, 80.0)
            .expect("forced rivalry hook"),
    )
    .to_owned();
    assert!(!rivalry.contains("<@"), "{rivalry}");
    assert!(rivalry.contains("Unknown player"), "{rivalry}");
    assert_no_id_digits(&rivalry);
}

#[test]
fn test_neon_big_win_gif_is_rendered_for_the_resolved_name() {
    let mut named = named_service();
    named.queue_rolls([0.0]);
    let named_gif = named
        .on_big_win(
            NAMED_PLAYER,
            456,
            BigWinSource::Prediction,
            5_000,
            BigWinFlavor::TopDog,
        )
        .and_then(|result| result.gif_file)
        .expect("forced big win");
    let expected = render_big_win(
        "Ledger Larry",
        5_000,
        BigWinSource::Prediction,
        BigWinFlavor::TopDog,
    )
    .expect("reference GIF");
    assert_eq!(named_gif.bytes, expected.bytes);

    let mut unnamed = service();
    unnamed.queue_rolls([0.0]);
    let unnamed_gif = unnamed
        .on_big_win(
            UNNAMED_PLAYER,
            456,
            BigWinSource::Prediction,
            5_000,
            BigWinFlavor::TopDog,
        )
        .and_then(|result| result.gif_file)
        .expect("forced big win");
    let neutral = render_big_win(
        "Unknown player",
        5_000,
        BigWinSource::Prediction,
        BigWinFlavor::TopDog,
    )
    .expect("reference GIF");
    assert_eq!(unnamed_gif.bytes, neutral.bytes);
}

#[test]
fn rivalry_rejects_out_of_range_winrate_and_ansi_hooks_sanitize_names() {
    let mut neon = service();
    for bad in [-0.1, 100.1, f64::NAN, f64::INFINITY] {
        neon.queue_rolls([0.0]);
        assert!(
            neon.on_rivalry_detected(2, 1, 3, 20, bad).is_none(),
            "bad winrate {bad:?} must be rejected"
        );
    }

    let hostile = "Alice```evil\n\u{1b}[31m";
    let bankrupt = neon
        .on_bankruptcy(1, 2, hostile, 100, 2)
        .expect("bankruptcy output");
    assert_eq!(text(&bankrupt).matches("```").count(), 2);
    assert!(!text(&bankrupt).contains("\u{1b}[31m"));

    let large = "@everyone ".repeat(4_000);
    let protected = protect_mentions(&large);
    assert!(protected.contains("@\u{200b}everyone"));
    assert!(!protected.contains("@everyone"));
}
