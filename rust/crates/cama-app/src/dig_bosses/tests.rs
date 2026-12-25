use std::collections::BTreeSet;

use super::*;

fn assert_close(left: f64, right: f64) {
    assert!((left - right).abs() < 1.0e-9, "{left} != {right}");
}

fn base_stats() -> CombatStats {
    CombatStats {
        player_hp: 5,
        boss_hp: 4,
        player_hit: 0.6,
        player_damage: 1,
        boss_hit: 0.3,
        boss_damage: 1,
    }
}

fn boss_ids(pool: &[&BossDefinition]) -> BTreeSet<&'static str> {
    pool.iter().map(|boss| boss.boss_id).collect()
}

/// Production duel odds without a pet damage assist.
fn win_probability(input: DuelOddsInput) -> f64 {
    duel_win_probability_with_damage_bonus(input, 0)
}

#[test]
fn test_luminosity_combat_penalty_thresholds() {
    for (luminosity, expected) in [
        (100, (0.0, 0)),
        (76, (0.0, 0)),
        (50, (-0.03, 0)),
        (25, (-0.08, 0)),
        (1, (-0.08, 0)),
        (0, (-0.15, 1)),
    ] {
        assert_eq!(
            luminosity_combat_penalty(luminosity),
            expected,
            "lum={luminosity}"
        );
    }
}

#[test]
fn test_cap_applies_when_overwhelming_advantage() {
    let win = win_probability(DuelOddsInput {
        player_hp: 20,
        boss_hp: 2,
        player_hit: 0.95,
        player_damage: 5,
        boss_hit: 0.05,
        boss_damage: 1,
        critical_chance: 0.0,
        critical_bonus: 0,
    });
    assert!(win <= WIN_CHANCE_CAP + 1.0e-9);
}

#[test]
fn test_low_win_unchanged() {
    let win = win_probability(DuelOddsInput {
        player_hp: 2,
        boss_hp: 20,
        player_hit: 0.10,
        player_damage: 1,
        boss_hit: 0.95,
        boss_damage: 5,
        critical_chance: 0.0,
        critical_bonus: 0,
    });
    assert!(win < 0.5);
}

#[test]
fn test_crit_raises_win_chance() {
    let input = DuelOddsInput {
        player_hp: 5,
        boss_hp: 10,
        player_hit: 0.5,
        player_damage: 1,
        boss_hit: 0.3,
        boss_damage: 1,
        critical_chance: 0.0,
        critical_bonus: 1,
    };
    let baseline = win_probability(input);
    let with_crit = win_probability(DuelOddsInput {
        critical_chance: 1.0,
        ..input
    });
    assert!(with_crit > baseline + 0.10, "{with_crit} <= {baseline}");
}

#[test]
fn survival_halves_bold_win_rate_gain_at_every_point_and_caps_at_twenty() {
    let input = DuelOddsInput {
        player_hp: 3,
        boss_hp: 5,
        player_hit: 0.42006,
        player_damage: 2,
        boss_hit: 0.45,
        boss_damage: 1,
        critical_chance: 0.15,
        critical_bonus: 1,
    };
    let baseline = win_probability(input);
    for points in 0..=25 {
        let full_hit = input.player_hit + cama_domain::dig_stats::survival_roll_bonus(points);
        let full = win_probability(DuelOddsInput {
            player_hit: full_hit,
            ..input
        });
        let hit = calibrate_player_hit_for_survival(input, full_hit, 0);
        let actual = win_probability(DuelOddsInput {
            player_hit: hit,
            ..input
        });
        assert!((actual - baseline - (full - baseline) * 0.5).abs() < 1e-12);
        if points >= 20 {
            assert!((actual - 0.698503).abs() < 0.000001);
        }
    }
}

#[test]
fn survival_calibration_hits_the_midpoint_of_the_raw_win_gain() {
    let input = DuelOddsInput {
        player_hp: 5,
        boss_hp: 4,
        player_hit: 0.60,
        player_damage: 1,
        boss_hit: 0.30,
        boss_damage: 1,
        critical_chance: 0.0,
        critical_bonus: 0,
    };
    let full_hit = 0.80;
    let baseline = duel_win_probability_unclamped(input, 0);
    let full = duel_win_probability_unclamped(
        DuelOddsInput {
            player_hit: full_hit,
            ..input
        },
        0,
    );
    let calibrated = calibrate_player_hit_for_survival(input, full_hit, 0);
    let midpoint = duel_win_probability_unclamped(
        DuelOddsInput {
            player_hit: calibrated,
            ..input
        },
        0,
    );
    assert!((midpoint - (baseline + full) * 0.5).abs() < 1.0e-9);
    assert!(calibrated > input.player_hit);
    assert!(calibrated < full_hit);
}

#[test]
fn survival_calibration_uses_raw_probability_below_display_floor() {
    let input = DuelOddsInput {
        player_hp: 5,
        boss_hp: 10,
        player_hit: 0.05,
        player_damage: 1,
        boss_hit: 0.30,
        boss_damage: 1,
        critical_chance: 0.0,
        critical_bonus: 0,
    };
    let full_hit = 0.60;
    let baseline = duel_win_probability_unclamped(input, 0);
    let full = duel_win_probability_unclamped(
        DuelOddsInput {
            player_hit: full_hit,
            ..input
        },
        0,
    );
    let calibrated = calibrate_player_hit_for_survival(input, full_hit, 0);
    let midpoint = duel_win_probability_unclamped(
        DuelOddsInput {
            player_hit: calibrated,
            ..input
        },
        0,
    );
    assert!(win_probability(input) <= WIN_CHANCE_FLOOR + 1.0e-9);
    assert!((midpoint - (baseline + full) * 0.5).abs() < 1.0e-9);
}

#[test]
fn survival_calibration_handles_free_fight_multiplier_and_pet_bonus() {
    let input = DuelOddsInput {
        player_hp: 5,
        boss_hp: 4,
        player_hit: 0.60 * 0.70,
        player_damage: 1,
        boss_hit: 0.30,
        boss_damage: 1,
        critical_chance: 0.0,
        critical_bonus: 0,
    };
    let full_hit = (0.80_f64 * 0.70).min(0.90);
    let baseline = duel_win_probability_unclamped(input, 12);
    let full = duel_win_probability_unclamped(
        DuelOddsInput {
            player_hit: full_hit,
            ..input
        },
        12,
    );
    let calibrated = calibrate_player_hit_for_survival(input, full_hit, 12);
    let midpoint = duel_win_probability_unclamped(
        DuelOddsInput {
            player_hit: calibrated,
            ..input
        },
        12,
    );
    assert!((midpoint - (baseline + full) * 0.5).abs() < 1.0e-9);
    assert!(calibrated > input.player_hit);
    assert!(calibrated < full_hit);
}

#[test]
fn test_archetype_hp_multiplier_applied() {
    assert_eq!(
        scale_boss_stats(base_stats(), "pudge", 24, 0, false).boss_hp,
        6
    );
}

#[test]
fn test_glass_cannon_dmg_offset() {
    assert_eq!(
        scale_boss_stats(base_stats(), "lina", 0, 0, false).boss_damage,
        2
    );
}

#[test]
fn test_depth_scaling_hp() {
    assert_eq!(
        scale_boss_stats(base_stats(), "grothak", PINNACLE_DEPTH, 0, false).boss_hp,
        13
    );
}

#[test]
fn test_depth_scaling_hit_and_dmg() {
    let scaled = scale_boss_stats(base_stats(), "grothak", PINNACLE_DEPTH, 0, false);
    assert_close(scaled.boss_hit, 0.40);
    assert_eq!(scaled.boss_damage, 1);
}

#[test]
fn test_prestige_scaling() {
    let scaled = scale_boss_stats(base_stats(), "grothak", 25, 5, false);
    assert_eq!(scaled.boss_hp, 30);
    assert_close(scaled.boss_hit, 0.51);
    assert_eq!(scaled.boss_damage, 1);
}

#[test]
fn test_non_boundary_depth_falls_back_to_lower_tier() {
    assert_eq!(
        scale_boss_stats(base_stats(), "grothak", 130, 0, false).boss_hp,
        7
    );
    assert_eq!(
        scale_boss_stats(base_stats(), "grothak", 250, 0, false).boss_hp,
        10
    );
}

#[test]
fn test_echo_applies_25pct_hp_discount() {
    let regular = scale_boss_stats(base_stats(), "grothak", PINNACLE_DEPTH, 0, false);
    let echo = scale_boss_stats(base_stats(), "grothak", PINNACLE_DEPTH, 0, true);
    assert_eq!(
        echo.boss_hp,
        (f64::from(regular.boss_hp) * 0.75).round() as i32
    );
}

#[test]
fn test_drop_creates_artifact_with_two_stats() {
    let relic = roll_pinnacle_relic(0, "forgotten_king", 0, 1).expect("relic");
    assert!(relic.name.starts_with("Crown of "));
    assert_eq!(relic.stats.len(), 2);
    assert_eq!(relic.stat_ids.len(), 2);
    assert_ne!(relic.stat_ids[0], relic.stat_ids[1]);
    assert!(relic.artifact_id.starts_with("pinnacle:"));
}

#[test]
fn test_drop_name_derives_suffix_from_stats() {
    for (index, pinnacle_id) in PINNACLE_POOL_IDS.into_iter().enumerate() {
        let relic = roll_pinnacle_relic(0, pinnacle_id, index, index + 1).expect("relic");
        let base = pinnacle_relic_base_name(pinnacle_id).expect("base");
        let suffix = relic
            .name
            .strip_prefix(&format!("{base} of "))
            .expect("suffix");
        assert_eq!(suffix, pinnacle_suffix_from_stats(&relic.stat_ids));
        assert!(!suffix.is_empty());
    }
}

#[test]
fn test_every_gated_boss_remains_available_after_unlock() {
    for tier in BOSS_BOUNDARIES {
        for boss in full_boss_pool_for_tier(tier)
            .into_iter()
            .filter(|boss| boss.prestige_required > 0)
        {
            for prestige in boss.prestige_required..9 {
                assert!(boss_ids(&boss_pool_for_tier(tier, prestige)).contains(boss.boss_id));
            }
        }
    }
}

#[test]
fn test_no_boss_borrows_another_bosses_phase() {
    for boss in BOSSES {
        if default_regular_phase(boss.depth, 2).is_some() {
            assert!(
                regular_phase(boss.boss_id, 2).is_some(),
                "{} phase two",
                boss.boss_id
            );
        }
        if default_regular_phase(boss.depth, 3).is_some() {
            assert!(
                regular_phase(boss.boss_id, 3).is_some(),
                "{} phase three",
                boss.boss_id
            );
        }
    }
}

#[test]
fn test_phase_names_are_unique_across_bosses() {
    for phases in [&PHASE_TWO[..], &PHASE_THREE[..]] {
        let names: BTreeSet<&str> = phases.iter().map(|phase| phase.name).collect();
        assert_eq!(names.len(), phases.len());
    }
}

#[test]
fn test_phase_defs_match_their_boss_and_keep_the_tier_penalty() {
    for phases in [&PHASE_TWO[..], &PHASE_THREE[..]] {
        let mut penalties: BTreeMap<i32, BTreeSet<i32>> = BTreeMap::new();
        for phase in phases {
            let boss = boss_by_id(phase.boss_id).expect("phase owner");
            assert_eq!(phase.depth, boss.depth);
            assert!(!phase.name.is_empty());
            assert!(!phase.title.is_empty());
            assert_eq!(phase.dialogue.len(), 3);
            assert!(phase.win_odds_penalty < 0.0);
            penalties
                .entry(phase.depth)
                .or_default()
                .insert((phase.win_odds_penalty * 100.0).round() as i32);
        }
        assert!(penalties.values().all(|values| values.len() <= 2));
    }
}
