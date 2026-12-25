use std::collections::{BTreeSet, VecDeque};

use super::*;
use crate::dig_loot::artifact_catalog;

/// Replays the scripted rolls, then repeats one value.
struct ScriptedRelicEntropy {
    values: VecDeque<f64>,
    fallback: f64,
}

impl ScriptedRelicEntropy {
    fn new(values: impl IntoIterator<Item = f64>) -> Self {
        Self {
            values: values.into_iter().collect(),
            fallback: 1.0,
        }
    }

    fn constant(value: f64) -> Self {
        Self {
            values: VecDeque::new(),
            fallback: value,
        }
    }
}

impl RelicEntropy for ScriptedRelicEntropy {
    fn unit(&mut self) -> f64 {
        self.values.pop_front().unwrap_or(self.fallback)
    }
}

fn close(left: f64, right: f64) {
    assert!((left - right).abs() < 1.0e-10, "{left} != {right}");
}

fn relic_ids() -> BTreeSet<&'static str> {
    artifact_catalog()
        .into_iter()
        .filter(|artifact| artifact.is_relic)
        .map(|relic| relic.id)
        .collect()
}

/// These effects look relics up by id, so a renamed catalog row would lose its
/// effect without an error.
#[test]
fn relics_with_coded_effects_are_in_the_catalog() {
    let ids = relic_ids();
    for id in [
        "prism_heart",
        "mana_conduit",
        "bloodstone",
        "gamblers_charm",
        "vendetta_coin",
        "mentors_lantern",
        "stormcaller",
        "slow_drip",
        "root_network",
        "frozen_clock",
        "hollow_eye",
        "mycelium_link",
        "hollow_fang",
        "echo_lantern",
        "patient_stone",
        "midas_splinter",
        "lucky_seam",
        "prospectors_streak",
        "first_light",
        "berserkers_mark",
        "gamblers_edge",
        "deaths_door",
    ] {
        assert!(ids.contains(id), "{id}");
    }
}

#[test]
fn test_slow_drip_tracks_gross_cap_but_credits_scaled_reward() {
    let claim = settle_slow_drip_claim(20, 0, 2.0);
    assert_eq!(claim.gross_jc, 10);
    assert_eq!(claim.credit_jc, 13);
    assert_eq!(claim.claimed_after, 10);

    let capped = settle_slow_drip_claim(400, 95, 2.0);
    assert_eq!(capped.gross_jc, 5);
    assert_eq!(capped.credit_jc, 7);
    assert_eq!(capped.claimed_after, 100);
}

#[test]
fn test_total_artifact_count_matches_expected() {
    assert_eq!(relic_ids().len(), 45);
    assert_eq!(artifact_catalog().len(), 47);
}

#[test]
fn test_post_pinnacle_decay_factor_boundaries() {
    let relics = RelicSet::default();
    let pinnacle = i64::from(PINNACLE_DEPTH);
    for (depth, expected) in [
        (0, 1.0),
        (pinnacle - 1, 1.0),
        (pinnacle, 1.0),
        (pinnacle + 24, 1.0),
        (pinnacle + 25, 0.95),
        (pinnacle + 26, 0.95),
        (pinnacle + 100, 0.80),
        (pinnacle + 200, 0.60),
        (pinnacle + 1_000, 0.0),
    ] {
        close(post_pinnacle_decay_factor(depth, &relics), expected);
    }
}

#[test]
fn test_post_pinnacle_decay_factor_root_network_slows_decay() {
    let depth = i64::from(PINNACLE_DEPTH) + 100;
    let base = post_pinnacle_decay_factor(depth, &RelicSet::default());
    let root = post_pinnacle_decay_factor(depth, &RelicSet::new(["root_network"]));
    let frozen = post_pinnacle_decay_factor(depth, &RelicSet::new(["frozen_clock"]));
    close(base, 0.80);
    close(root, 0.85);
    close(frozen, 0.90);
    assert!(root > base);
    assert!(frozen > root);
}

#[test]
fn test_relic_yield_helper_echo_lantern_multiplies_jc() {
    let mut entropy = ScriptedRelicEntropy::constant(1.0);
    let multiplier = relic_jc_yield_multiplier(
        &RelicSet::new(["echo_lantern"]),
        YieldContext {
            include_random: false,
            ..YieldContext::default()
        },
        &mut entropy,
    );
    close(multiplier, 1.15);
}

#[test]
fn test_relic_yield_helper_stormcaller_storm() {
    let relics = RelicSet::new(["stormcaller"]);
    let mut entropy = ScriptedRelicEntropy::constant(1.0);
    for (weather, expected) in [("storm", 1.5), ("sunny", 1.10), ("rain", 1.0)] {
        close(
            relic_jc_yield_multiplier(
                &relics,
                YieldContext {
                    weather_code: Some(weather),
                    include_random: false,
                    ..YieldContext::default()
                },
                &mut entropy,
            ),
            expected,
        );
    }
}

#[test]
fn test_relic_storm_negates_hazard_only_during_storm() {
    let relics = RelicSet::new(["stormcaller"]);
    assert!(storm_negates_hazard(&relics, Some("storm")));
    assert!(!storm_negates_hazard(&relics, Some("sunny")));
    assert!(!storm_negates_hazard(&relics, None));
}

#[test]
fn test_relic_yield_helper_bloodstone_random_only_when_enabled() {
    let relics = RelicSet::new(["bloodstone"]);
    let mut deterministic_entropy = ScriptedRelicEntropy::new([0.0]);
    close(
        relic_jc_yield_multiplier(
            &relics,
            YieldContext {
                include_random: false,
                ..YieldContext::default()
            },
            &mut deterministic_entropy,
        ),
        1.0,
    );
    let mut entropy = ScriptedRelicEntropy::new([0.1, 0.9]);
    let first = relic_jc_yield_multiplier(
        &relics,
        YieldContext {
            include_random: true,
            ..YieldContext::default()
        },
        &mut entropy,
    );
    let second = relic_jc_yield_multiplier(
        &relics,
        YieldContext {
            include_random: true,
            ..YieldContext::default()
        },
        &mut entropy,
    );
    close(first, 1.5);
    close(second, 0.75);
}

#[test]
fn test_deaths_door_renamed_off_the_second_wind_mutation() {
    assert!(
        artifact_catalog()
            .iter()
            .all(|artifact| artifact.id != "second_wind")
    );
    assert_eq!(
        artifact_catalog()
            .into_iter()
            .find(|artifact| artifact.id == "deaths_door")
            .expect("Death's Door")
            .name,
        "Death's Door"
    );
}

/// Python's `BossDef.trophy_relic_id`: each signature trophy is carved by
/// exactly one catalog boss, and no other boss carves one.
#[test]
fn test_every_trophy_is_carved_by_exactly_one_catalog_boss() {
    let mut carved = crate::dig_bosses::BOSSES
        .iter()
        .filter_map(|boss| trophy_relic_for_boss(boss.boss_id))
        .collect::<Vec<_>>();
    carved.sort_unstable();
    let mut expected = artifact_catalog()
        .into_iter()
        .filter(|artifact| artifact.trophy)
        .map(|artifact| artifact.id)
        .collect::<Vec<_>>();
    expected.sort_unstable();
    assert_eq!(carved, expected);
    assert_eq!(trophy_relic_for_boss("nameless_depth"), Some("deaths_door"));
    assert_eq!(trophy_relic_for_boss("grothak"), None);
    assert!((TROPHY_CARVE_RATE - 0.25).abs() < f64::EPSILON);
}

#[test]
fn test_midas_splinter_doubles_on_proc() {
    let relics = RelicSet::new(["midas_splinter"]);
    let context = YieldContext {
        include_random: true,
        ..YieldContext::default()
    };
    close(
        relic_jc_yield_multiplier(&relics, context, &mut ScriptedRelicEntropy::constant(0.01)),
        2.0,
    );
    close(
        relic_jc_yield_multiplier(&relics, context, &mut ScriptedRelicEntropy::constant(0.5)),
        1.0,
    );
}

#[test]
fn test_lucky_seam_jackpot_on_proc() {
    let relics = RelicSet::new(["lucky_seam"]);
    let context = YieldContext {
        include_random: true,
        ..YieldContext::default()
    };
    close(
        relic_jc_yield_multiplier(&relics, context, &mut ScriptedRelicEntropy::constant(0.001)),
        10.0,
    );
    close(
        relic_jc_yield_multiplier(&relics, context, &mut ScriptedRelicEntropy::constant(0.5)),
        1.0,
    );
}

#[test]
fn test_first_light_doubles_first_dig_of_day() {
    let relics = RelicSet::new(["first_light"]);
    let mut entropy = ScriptedRelicEntropy::constant(1.0);
    close(
        relic_jc_yield_multiplier(
            &relics,
            YieldContext {
                is_first_dig_today: true,
                include_random: false,
                ..YieldContext::default()
            },
            &mut entropy,
        ),
        2.0,
    );
    close(
        relic_jc_yield_multiplier(
            &relics,
            YieldContext {
                is_first_dig_today: false,
                include_random: false,
                ..YieldContext::default()
            },
            &mut entropy,
        ),
        1.0,
    );
}

#[test]
fn test_is_first_dig_of_day() {
    let now = 1_700_000_000;
    assert!(is_first_dig_of_day(None, now));
    assert!(!is_first_dig_of_day(Some(now), now));
    assert!(is_first_dig_of_day(Some(now - 3 * 86_400), now));
}

// tests/test_dig_new_relic_effects.py::test_lantern_stub_restores_five_on_first_daily_dig
#[test]
fn test_lantern_stub_restores_five_on_first_daily_dig() {
    let relics = RelicSet::new(["lantern_stub"]);
    let first = apply_lantern_stub_restore(
        &relics,
        LanternStubRestoreInput {
            luminosity_after: 60,
            last_dig_at: None,
            lantern_stub_date: None,
            today: "2026-07-13",
        },
    );
    assert_eq!(
        first,
        LanternStubRestore {
            luminosity_after: 65,
            restored: 5,
            lantern_stub_date: Some("2026-07-13".to_owned()),
        }
    );

    // A failed-dig retry may still have no last_dig_at, so the returned date
    // stamp must independently close the same-day gate.
    assert_eq!(
        apply_lantern_stub_restore(
            &relics,
            LanternStubRestoreInput {
                luminosity_after: first.luminosity_after,
                last_dig_at: None,
                lantern_stub_date: first.lantern_stub_date.as_deref(),
                today: "2026-07-13",
            },
        ),
        LanternStubRestore {
            luminosity_after: 65,
            restored: 0,
            lantern_stub_date: None,
        }
    );
}

// tests/test_dig_new_relic_effects.py::test_bone_abacus_strengthens_stamina_discount_and_taxes_paid_yield
#[test]
fn test_bone_abacus_strengthens_stamina_discount_and_taxes_paid_yield() {
    let relics = RelicSet::new(["bone_abacus"]);
    assert_eq!(relic_aware_paid_cost(100, 5, &relics), 75);
    let multiplier = relic_jc_yield_multiplier(
        &relics,
        YieldContext {
            is_paid_dig: true,
            include_random: false,
            ..YieldContext::default()
        },
        &mut ScriptedRelicEntropy::constant(1.0),
    );
    close(multiplier, 0.90);
}

// tests/test_dig_new_relic_effects.py::test_shifting_idol_rolls_a_fresh_attempt_bonus
#[test]
fn test_shifting_idol_rolls_a_fresh_attempt_bonus() {
    let relics = RelicSet::new(["shifting_idol"]);
    let mut entropy = ScriptedRelicEntropy::new([0.0, 0.99]);
    let first = apply_shifting_idol_stats(&relics, 5, 0.60, 0.10, &mut entropy);
    let second = apply_shifting_idol_stats(&relics, 5, 0.60, 0.10, &mut entropy);

    assert_eq!(
        first,
        ShiftingIdolStats {
            player_hp: 6,
            player_hit: 0.60,
            crit_chance: 0.10,
            bonus: Some(ShiftingIdolBonus::Hp),
        }
    );
    assert_eq!(second.player_hp, 5);
    close(second.player_hit, 0.60);
    close(second.crit_chance, 0.15);
    assert_eq!(second.bonus, Some(ShiftingIdolBonus::Crit));
}
