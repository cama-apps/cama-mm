use std::collections::BTreeSet;

use cama_domain::bankruptcy::withheld_rate;
use cama_domain::dig_economy::scale_positive_dig_jc;

use super::*;

const NOW: i64 = 2_000_000;

fn assert_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= 1e-12,
        "expected {actual} to be within 1e-12 of {expected}"
    );
}

fn started_tunnel(depth: i64) -> TunnelState {
    TunnelState {
        depth,
        max_depth: depth,
        balance: 100,
        total_digs: 1,
        last_dig_at: Some(1_000_000),
        stats: MinerAllocation::default(),
        defeated_bosses: BTreeSet::new(),
        boss_resting: false,
    }
}

/// A dig with no bonus, tax, buff or economy event.
fn outcome(advance: i64, base_jc: i64) -> DigOutcomeInput {
    DigOutcomeInput {
        advance,
        base_jc,
        cave_in: false,
        cave_in_loss: 0,
        dynamite: false,
        depth_charge: false,
        yield_buff_multiplier_millionths: DIG_YIELD_MULTIPLIER_SCALE,
        overgrowth_bonus: 0,
        economy_reward_multiplier_basis_points: DIG_REWARD_BASIS_POINTS,
        minigame_jc_delta_scale_millionths: DIG_YIELD_MULTIPLIER_SCALE,
        streak_bonus: 0,
        streak_bonus_multiplier_basis_points: DIG_REWARD_BASIS_POINTS,
        milestone_multiplier_basis_points: DIG_REWARD_BASIS_POINTS,
        mana_yield_tax: 0,
        helltide_tax: 0,
        authored_event: false,
        bankruptcy_withheld_rate: 0.0,
    }
}

fn cave_in(loss: i64, salvage: i64) -> DigOutcomeInput {
    DigOutcomeInput {
        cave_in: true,
        cave_in_loss: loss,
        ..outcome(0, salvage)
    }
}

#[test]
fn paid_digs_climb_the_price_ladder_then_level_off() {
    assert!(
        PAID_DIG_COSTS_PER_DAY
            .windows(2)
            .all(|pair| pair[0] < pair[1])
    );
    assert_eq!(
        (0..=8)
            .map(|paid_count| paid_dig_cost(paid_count, 0, 0.0))
            .collect::<Vec<_>>(),
        [3, 5, 10, 20, 40, 60, 80, 100, 100]
    );
}

#[test]
fn stamina_reduces_cooldown_and_paid_cost() {
    assert!(effective_dig_cooldown(5, None, None, None, 0) < FREE_DIG_COOLDOWN_SECONDS);
    assert_eq!(paid_dig_cost(0, 5, 0.0), 2);
    assert_eq!(paid_dig_cost(5, 13, 0.0), 30);
}

#[test]
fn cave_in_multiplier_grows_with_prestige() {
    assert_close(prestige_cave_in_multiplier(0), 0.9);
    assert_close(prestige_cave_in_multiplier(3), 0.99);
    assert_close(prestige_cave_in_multiplier(10), 1.20);
}

#[test]
fn first_dig_opens_the_tunnel_and_pays_the_scaled_reward() {
    let mut tunnel = TunnelState {
        max_depth: 0,
        total_digs: 0,
        last_dig_at: None,
        ..started_tunnel(0)
    };
    assert_eq!(
        apply_first_dig(&mut tunnel, 6, 4, NOW),
        scale_positive_dig_jc(4)
    );
    assert_eq!(
        tunnel,
        TunnelState {
            balance: 100 + scale_positive_dig_jc(4),
            last_dig_at: Some(NOW),
            ..started_tunnel(6)
        }
    );
}

#[test]
fn a_dig_moves_the_tunnel_and_pays_the_scaled_reward() {
    let mut tunnel = started_tunnel(10);
    let result = apply_dig_outcome(&mut tunnel, outcome(3, 15), NOW);
    assert_eq!((result.advance, result.depth_after), (3, 13));
    assert_eq!(result.gross_jc, 15);
    assert_eq!(result.jc_earned, scale_positive_dig_jc(15));
    assert_eq!(
        tunnel,
        TunnelState {
            balance: 100 + scale_positive_dig_jc(15),
            total_digs: 2,
            last_dig_at: Some(NOW),
            ..started_tunnel(13)
        }
    );
}

#[test]
fn base_payout_is_capped_and_a_yield_buff_lifts_the_cap() {
    let mut input = outcome(1, 100);
    let capped = apply_dig_outcome(&mut started_tunnel(10), input, NOW);
    assert_eq!(capped.gross_jc, BASE_DIG_JC_PAYOUT_CAP);
    assert_eq!(
        capped.jc_earned,
        scale_positive_dig_jc(BASE_DIG_JC_PAYOUT_CAP)
    );

    input.yield_buff_multiplier_millionths = 1_750_000;
    assert_eq!(
        apply_dig_outcome(&mut started_tunnel(10), input, NOW).gross_jc,
        35
    );
    // The caller already multiplied the loot; the buff only moves the cap.
    input.base_jc = 19;
    assert_eq!(
        apply_dig_outcome(&mut started_tunnel(10), input, NOW).gross_jc,
        19
    );
}

#[test]
fn composed_yield_factors_truncate_once() {
    // 7 * 1.50 * 1.75 = 18.375; truncating after each factor would give 17.
    assert_eq!(scale_dig_yield_once(7, &[1_500_000, 1_750_000]), 18);
    assert_eq!(scale_dig_yield_once(7, &[]), 7);
    assert_eq!(scale_dig_yield_once(7, &[-1]), 0);
    assert_eq!(scale_dig_yield_once(-7, &[1_500_000]), 0);
}

#[test]
fn milestones_are_floored_one_by_one_and_paid_once() {
    let mut tunnel = started_tunnel(24);
    tunnel.defeated_bosses = BTreeSet::from([25, 50]);
    let input = DigOutcomeInput {
        authored_event: true,
        milestone_multiplier_basis_points: 15_000,
        ..outcome(30, 0)
    };
    // 3 * 1.5 floors to 4 and 6 * 1.5 to 9.
    let crossed = apply_dig_outcome(&mut tunnel, input, NOW);
    assert_eq!((crossed.milestone_bonus, crossed.gross_jc), (13, 13));

    // Digging back up to a depth reached before pays nothing.
    tunnel.depth = 20;
    assert_eq!(
        apply_dig_outcome(&mut tunnel, input, NOW).milestone_bonus,
        0
    );
}

#[test]
fn streak_multiplier_floors_before_the_minigame_scale_and_is_capped() {
    let mut input = DigOutcomeInput {
        streak_bonus: 3,
        streak_bonus_multiplier_basis_points: 15_000,
        ..outcome(1, 1)
    };
    let result = apply_dig_outcome(&mut started_tunnel(10), input, NOW);
    assert_eq!((result.streak_bonus, result.gross_jc), (4, 5));
    assert_eq!(result.jc_earned, scale_positive_dig_jc(5));

    input.streak_bonus = STREAKS[3].1;
    assert_eq!(
        apply_dig_outcome(&mut started_tunnel(10), input, NOW).streak_bonus,
        DIG_STREAK_JC_PAYOUT_CAP
    );
}

#[test]
fn overgrowth_joins_after_the_positive_scale_and_before_the_economy_event() {
    let input = DigOutcomeInput {
        overgrowth_bonus: 10,
        economy_reward_multiplier_basis_points: 5_000,
        ..outcome(1, 10)
    };
    let result = apply_dig_outcome(&mut started_tunnel(10), input, NOW);
    // 10 scales to 7, Overgrowth makes 17, and half of that rounds up to 9.
    assert_eq!(result.gross_jc, 10);
    assert_eq!(result.economy_adjusted_jc, 9);
    assert_eq!(result.jc_earned, 9);
}

#[test]
fn mana_then_helltide_then_bankruptcy_come_out_of_the_reward() {
    let input = DigOutcomeInput {
        mana_yield_tax: 2,
        helltide_tax: 3,
        bankruptcy_withheld_rate: 0.25,
        ..outcome(1, 20)
    };
    let mut tunnel = started_tunnel(10);
    let result = apply_dig_outcome(&mut tunnel, input, NOW);
    // 20 scales to 13; Mana leaves 11, Helltide 8, and bankruptcy takes 2.
    assert_eq!(result.economy_adjusted_jc, 13);
    assert_eq!(result.mana_yield_tax, 2);
    assert_eq!(result.bankruptcy_penalty, 2);
    assert_eq!(result.jc_earned, 6);
    assert_eq!(tunnel.balance, 106);
}

#[test]
fn taxes_never_turn_a_dig_into_a_debit() {
    let input = DigOutcomeInput {
        mana_yield_tax: 100,
        helltide_tax: 100,
        bankruptcy_withheld_rate: 1.0,
        ..outcome(1, 20)
    };
    let mut tunnel = started_tunnel(10);
    let result = apply_dig_outcome(&mut tunnel, input, NOW);
    assert_eq!(result.mana_yield_tax, 13);
    assert_eq!((result.jc_earned, tunnel.balance), (0, 100));
}

#[test]
fn helltide_takes_a_tenth_more_and_at_least_one_extra_from_four_up() {
    for (tax, taken) in [(-1, 0), (0, 0), (1, 1), (3, 3), (4, 5), (5, 6), (10, 11)] {
        assert_eq!(scale_dig_helltide_tax(tax), taken, "{tax}");
    }
}

#[test]
fn bankruptcy_withholds_a_truncated_share_per_outstanding_game() {
    let withheld = |base_jc, games| {
        let input = DigOutcomeInput {
            bankruptcy_withheld_rate: withheld_rate(0.05, games),
            ..outcome(1, base_jc)
        };
        let result = apply_dig_outcome(&mut started_tunnel(10), input, NOW);
        assert_eq!(
            result.jc_earned + result.bankruptcy_penalty,
            scale_positive_dig_jc(base_jc)
        );
        result.bankruptcy_penalty
    };
    // 20 scales to a profit of 13.
    for (games, expected) in [(0, 0), (1, 0), (3, 1), (6, 3), (20, 13), (40, 13)] {
        assert_eq!(withheld(20, games), expected, "{games} games remaining");
    }
    assert_eq!(withheld(1, 19), 0, "a one-coin reward survives");
}

#[test]
fn minigame_scale_rounds_half_up_and_keeps_one_coin() {
    let mut input = DigOutcomeInput {
        minigame_jc_delta_scale_millionths: 500_000,
        ..outcome(1, 5)
    };
    let halved = apply_dig_outcome(&mut started_tunnel(10), input, NOW);
    assert_eq!(halved.gross_jc, 3);
    assert_eq!(halved.jc_earned, scale_positive_dig_jc(3));

    input.minigame_jc_delta_scale_millionths = 0;
    assert_eq!(
        apply_dig_outcome(&mut started_tunnel(10), input, NOW).gross_jc,
        1
    );
}

#[test]
fn cave_in_loses_depth_and_keeps_only_untaxed_salvage() {
    let mut tunnel = started_tunnel(20);
    let input = DigOutcomeInput {
        economy_reward_multiplier_basis_points: 5_000,
        helltide_tax: 5,
        overgrowth_bonus: 10,
        streak_bonus: 3,
        ..cave_in(5, 10)
    };
    let result = apply_dig_outcome(&mut tunnel, input, NOW);
    assert!(result.cave_in);
    assert_eq!((result.advance, result.boss_encounter), (0, None));
    // The economy event halves the salvage before the positive scale.
    assert_eq!((result.gross_jc, result.economy_adjusted_jc), (10, 5));
    assert_eq!(result.jc_earned, scale_positive_dig_jc(5));
    assert_eq!((tunnel.depth, tunnel.max_depth), (15, 20));

    apply_dig_outcome(&mut tunnel, cave_in(50, 0), NOW);
    assert_eq!(tunnel.depth, 0);
}

#[test]
fn an_absorbed_cave_in_still_does_not_advance() {
    let mut tunnel = started_tunnel(20);
    let result = apply_dig_outcome(&mut tunnel, cave_in(0, 0), NOW);
    assert!(result.cave_in);
    assert_eq!((result.advance, tunnel.depth), (0, 20));
}

#[test]
fn advance_is_capped_at_ten_blocks_or_twenty_when_boosted() {
    let plain = MinerAllocation::default();
    let strong = MinerAllocation {
        strength: 2,
        ..plain
    };
    assert_eq!(capped_advance(51, plain, false, false), 10);
    assert_eq!(capped_advance(51, plain, true, false), 20);
    assert_eq!(capped_advance(51, plain, false, true), 20);
    assert_eq!(capped_advance(51, strong, false, false), 20);
    assert_eq!(capped_advance(-1, plain, false, false), 0);

    let mut tunnel = started_tunnel(1);
    let result = apply_dig_outcome(&mut tunnel, outcome(51, 0), NOW);
    assert_eq!((result.advance, result.depth_after), (10, 11));
}

#[test]
fn authored_event_depth_is_not_capped() {
    let mut tunnel = started_tunnel(101);
    tunnel.defeated_bosses = BTreeSet::from([25, 50, 75, 100]);
    let input = DigOutcomeInput {
        authored_event: true,
        ..outcome(18, 0)
    };
    let result = apply_dig_outcome(&mut tunnel, input, NOW);
    assert_eq!((result.advance, result.depth_after), (18, 119));
}

#[test]
fn a_dig_stops_short_of_the_boss_and_a_resting_boss_stays_closed() {
    for (boss_resting, encounter) in [(false, Some(25)), (true, None)] {
        let mut tunnel = TunnelState {
            boss_resting,
            ..started_tunnel(20)
        };
        let result = apply_dig_outcome(&mut tunnel, outcome(9, 0), NOW);
        assert_eq!((result.advance, result.depth_after), (4, 24));
        assert_eq!(result.boss_encounter, encounter);
    }
}

#[test]
fn boss_gate_blocks_at_the_boundary_and_on_arrival() {
    let parked = apply_boss_gate(24, 18, &BTreeSet::new());
    assert_eq!(
        (parked.advance, parked.depth_after, parked.boss_encounter),
        (0, 24, Some(25))
    );
    let arriving = apply_boss_gate(23, 3, &BTreeSet::new());
    assert_eq!(
        (
            arriving.advance,
            arriving.depth_after,
            arriving.boss_encounter
        ),
        (1, 24, Some(25))
    );
    let regular = BOSS_BOUNDARIES
        .into_iter()
        .map(i64::from)
        .collect::<BTreeSet<_>>();
    let pinnacle = i64::from(PINNACLE_DEPTH);
    let arriving = apply_boss_gate(pinnacle - 2, 20, &regular);
    assert_eq!(
        (
            arriving.advance,
            arriving.depth_after,
            arriving.boss_encounter
        ),
        (1, pinnacle - 1, Some(pinnacle))
    );
}

#[test]
fn no_boss_is_left_once_the_pinnacle_falls() {
    let mut defeated = BOSS_BOUNDARIES
        .into_iter()
        .map(i64::from)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        next_undefeated_boss(&defeated),
        Some(i64::from(PINNACLE_DEPTH))
    );
    defeated.insert(i64::from(PINNACLE_DEPTH));
    assert_eq!(next_undefeated_boss(&defeated), None);
}

fn parked_at(depth: i64, raw: &str) -> Option<i64> {
    parked_boss_boundary(depth, &defeated_boundaries_from_json(raw))
}

#[test]
fn parked_boss_boundary_uses_only_canonical_boundaries() {
    assert_eq!(parked_at(24, r#"{"25":"active"}"#), Some(25));
    assert_eq!(
        parked_at(24, r#"{"25":{"status":"phase1_defeated"}}"#),
        Some(25)
    );
    assert_eq!(
        parked_at(12, r#"{"13":"active"}"#),
        None,
        "noncanonical boundaries must not be treated as boss encounters"
    );
    assert_eq!(
        parked_at(23, "{}"),
        None,
        "one block short of the park depth"
    );
    assert_eq!(parked_at(24, r#"{"25":"defeated"}"#), None);
    assert_eq!(parked_at(49, r#"{"25":"defeated"}"#), Some(50));
    assert_eq!(
        parked_at(250, r#"{"25":"defeated","50":"defeated"}"#),
        Some(75)
    );
}

#[test]
fn parked_boss_boundary_treats_everything_but_defeated_as_unfinished() {
    // The dig gate parks a player on every boundary whose status is not
    // "defeated", so each of these shapes must open the encounter.
    assert_eq!(
        parked_at(24, "{}"),
        Some(25),
        "a fresh tunnel has no entries"
    );
    assert_eq!(
        parked_at(24, r#"{"25":{"boss_id":"grothak"}}"#),
        Some(25),
        "an entry without a status field"
    );
    assert_eq!(
        parked_at(24, r#"{"25":"pending"}"#),
        Some(25),
        "a noncanonical status"
    );
    for invalid in ["", "null", "[]", "not json", r#"{"25":7}"#] {
        assert_eq!(
            parked_at(24, invalid),
            Some(25),
            "unreadable progress {invalid:?} reads as empty, like the gate"
        );
    }

    let regular_cleared = |pinnacle: &str| {
        format!(
            r#"{{"25":"defeated","50":"defeated","75":"defeated","100":"defeated","150":"defeated","200":"defeated","275":"defeated"{pinnacle}}}"#
        )
    };
    assert_eq!(parked_at(349, &regular_cleared("")), Some(350));
    assert_eq!(parked_at(500, &regular_cleared("")), Some(350));
    assert_eq!(
        parked_at(349, &regular_cleared(r#","350":"pending""#)),
        Some(350)
    );
    assert_eq!(
        parked_at(349, &regular_cleared(r#","350":{"boss_id":"x"}"#)),
        Some(350)
    );
    assert_eq!(
        parked_at(349, &regular_cleared(r#","350":"defeated""#)),
        None
    );
    assert_eq!(parked_at(348, &regular_cleared("")), None);
}

#[test]
fn defeated_boundaries_accept_flat_and_nested_shapes() {
    let defeated = defeated_boundaries_from_json(
        r#"{"25":"defeated","50":{"status":"defeated"},"75":"active","100":{"status":"phase1_defeated"},"350":"defeated","13":"defeated"}"#,
    );
    assert_eq!(defeated, BTreeSet::from([13, 25, 50, 350]));
    assert_eq!(next_undefeated_boss(&defeated), Some(75));
}

const RESTLESS: &str = r#"[{"id":"restless"}]"#;

#[test]
fn stamina_halves_the_cooldown_after_mutations() {
    assert_eq!(effective_dig_cooldown(0, None, None, None, 0), 3_600);
    assert_eq!(effective_dig_cooldown(13, None, None, None, 0), 1_800);
    assert_eq!(
        effective_dig_cooldown(13, Some(RESTLESS), None, None, 0),
        3_600
    );
}

#[test]
fn test_dig_cooldown_blocks_free_dig() {
    assert_eq!(cooldown_remaining(Some(1_000_000), 1_001_800, 3_600), 1_800);
}

#[test]
fn dig_bankruptcy_cooldown_injury_override_is_not_halved() {
    let injury = r#"{"type":"slower_cooldown"}"#;
    assert_eq!(
        effective_dig_cooldown(0, Some(RESTLESS), Some(injury), None, 0),
        6 * 3_600
    );
}

#[test]
fn dig_bankruptcy_cooldown_malformed_injury_state_does_not_crash() {
    assert_eq!(
        effective_dig_cooldown(0, None, Some("{not valid json"), None, 0),
        3_600
    );
}

#[test]
fn test_cooldown_curse_applies_after_stamina_and_caps_at_twenty_five_percent() {
    let over_cap = r#"{"digs_remaining":2,"effect":{"cooldown_penalty":0.30}}"#;
    assert_eq!(
        effective_dig_cooldown(0, None, None, Some(over_cap), 0),
        4_500
    );
}

#[test]
fn test_cooldown_curse_reads_legacy_effects_key_and_ignores_expired_curses() {
    let legacy = r#"{"digs_remaining":2,"effects":{"cooldown_penalty":0.20}}"#;
    let expired = r#"{"digs_remaining":0,"effect":{"cooldown_penalty":0.20}}"#;
    assert_eq!(
        effective_dig_cooldown(0, None, None, Some(legacy), 0),
        4_320
    );
    assert_eq!(
        effective_dig_cooldown(0, None, None, Some(expired), 0),
        3_600
    );
}

#[test]
fn test_mana_reduction_runs_after_the_curse_and_floors_at_zero() {
    let curse = r#"{"digs_remaining":1,"effect":{"cooldown_penalty":0.25}}"#;
    assert_eq!(
        effective_dig_cooldown(0, None, None, Some(curse), 30),
        4_470
    );
    assert_eq!(effective_dig_cooldown(0, None, None, None, i64::MAX), 0);
}

#[test]
fn test_forest_cooldown_is_ready_at_3570_seconds() {
    let duration = effective_dig_cooldown(0, None, None, None, 30);
    assert_eq!(duration, 3_570);
    assert_eq!(cooldown_remaining(Some(1_000_000), 1_003_569, duration), 1);
    assert_eq!(cooldown_remaining(Some(1_000_000), 1_003_570, duration), 0);
}

#[test]
fn backstories_lose_mentions_and_extra_whitespace() {
    assert_eq!(
        sanitize_backstory("Former  cartographer\n@everyone who fears ceilings.", 200),
        "Former cartographer (at)everyone who fears ceilings."
    );
    assert_eq!(sanitize_backstory("Keeps receipts", 5), "Keeps");
}

#[test]
fn streak_bonus_steps_at_each_threshold() {
    for (days, bonus) in [(2, 0), (3, 1), (7, 3), (14, 6), (30, 10), (300, 10)] {
        assert_eq!(streak_bonus(days), bonus, "{days} days");
    }
}

#[test]
fn layers_cover_every_depth_without_gaps() {
    for pair in LAYERS.windows(2) {
        assert_eq!(pair[0].max_depth, Some(pair[1].min_depth - 1));
    }
    assert_eq!(LAYERS[7].max_depth, None);
    for (depth, name) in [
        (0, "Dirt"),
        (25, "Dirt"),
        (26, "Stone"),
        (150, "Abyss"),
        (160, "Fungal Depths"),
        (250, "Frozen Core"),
        (300, "The Hollow"),
    ] {
        assert_eq!(layer_at(depth).name, name, "{depth}");
    }
}

#[test]
fn test_luminosity_level_thresholds() {
    assert_eq!(luminosity_level(100), LuminosityLevel::Bright);
    assert_eq!(luminosity_level(76), LuminosityLevel::Bright);
    assert_eq!(luminosity_level(75), LuminosityLevel::Dim);
    assert_eq!(luminosity_level(26), LuminosityLevel::Dim);
    assert_eq!(luminosity_level(25), LuminosityLevel::Dark);
    assert_eq!(luminosity_level(1), LuminosityLevel::Dark);
    assert_eq!(luminosity_level(0), LuminosityLevel::PitchBlack);
}
