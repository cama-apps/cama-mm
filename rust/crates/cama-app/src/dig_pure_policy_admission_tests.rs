//! Authored events, unique gear and boss mechanics working together.

use std::collections::BTreeSet;

use crate::dig_loot::{
    CanonicalEventOutcome, CanonicalEventPolicy, CanonicalEventResolution, CanonicalEventRolls,
    resolve_canonical_event_with_policy, select_canonical_reward,
};

fn policy() -> CanonicalEventPolicy {
    CanonicalEventPolicy {
        luminosity: 100,
        ..CanonicalEventPolicy::default()
    }
}

fn rolls(success_roll: f64) -> CanonicalEventRolls {
    CanonicalEventRolls {
        success_roll,
        ..CanonicalEventRolls::default()
    }
}

fn resolution_outcome(resolution: &CanonicalEventResolution) -> CanonicalEventOutcome {
    CanonicalEventOutcome {
        description: resolution.message.clone(),
        advance: resolution.advance,
        jc: resolution.economy_gross_jc,
        cave_in: resolution.cave_in,
        streak_loss: resolution.streak_loss,
        curse: resolution.curse.clone(),
        gear_reward_pool: resolution.gear_reward_pool.clone(),
        consumable_reward_pool: resolution.consumable_reward_pool.clone(),
        artifact_reward_pool: resolution.artifact_reward_pool.clone(),
    }
}

// test_dig_ring_effects.py::test_surveyors_loop_adds_one_block_to_safe_success
#[test]
fn dig_ring_effects_surveyors_loop_adds_one_block_to_safe_success() {
    let ordinary =
        resolve_canonical_event_with_policy("surveyors_cairn", "safe", rolls(0.0), policy())
            .expect("ordinary survey event resolves");
    let with_loop = resolve_canonical_event_with_policy(
        "surveyors_cairn",
        "safe",
        rolls(0.0),
        CanonicalEventPolicy {
            surveyors_loop: true,
            ..policy()
        },
    )
    .expect("survey event with ring resolves");
    assert!(ordinary.succeeded && with_loop.succeeded);
    assert_eq!(ordinary.advance + 1, with_loop.advance);
}

// test_dig_ring_effects.py::test_surveyors_loop_penalizes_risky_choices_only_while_functional
#[test]
fn dig_ring_effects_surveyors_loop_penalizes_risky_choices_only_while_functional() {
    let active = resolve_canonical_event_with_policy(
        "surveyors_cairn",
        "risky",
        rolls(0.43),
        CanonicalEventPolicy {
            surveyors_loop: true,
            ..policy()
        },
    )
    .expect("active loop resolves");
    let broken =
        resolve_canonical_event_with_policy("surveyors_cairn", "risky", rolls(0.43), policy())
            .expect("broken loop baseline resolves");
    assert!(!active.succeeded);
    assert!(broken.succeeded);
}

// test_dig_ring_effects.py::test_ruinwager_signet_improves_risky_success_chance
#[test]
fn dig_ring_effects_ruinwager_signet_improves_risky_success_chance() {
    let without =
        resolve_canonical_event_with_policy("ruinwager_vault", "risky", rolls(0.40), policy())
            .expect("baseline vault resolves");
    let with_signet = resolve_canonical_event_with_policy(
        "ruinwager_vault",
        "risky",
        rolls(0.40),
        CanonicalEventPolicy {
            ruinwager_edge: true,
            ..policy()
        },
    )
    .expect("signet vault resolves");
    assert!(!without.succeeded);
    assert!(with_signet.succeeded);
}

// test_dig_ring_effects.py::test_ruinwager_signet_makes_failed_jc_losses_one_quarter_harsher
#[test]
fn dig_ring_effects_ruinwager_signet_makes_failed_jc_losses_one_quarter_harsher() {
    let baseline =
        resolve_canonical_event_with_policy("ruinwager_vault", "risky", rolls(0.99), policy())
            .expect("baseline loss resolves");
    let with_signet = resolve_canonical_event_with_policy(
        "ruinwager_vault",
        "risky",
        rolls(0.99),
        CanonicalEventPolicy {
            ruinwager_edge: true,
            ..policy()
        },
    )
    .expect("signet loss resolves");
    assert!(!baseline.succeeded && !with_signet.succeeded);
    assert_eq!(baseline.jc, -18);
    assert_eq!(with_signet.jc, -22);
}

// test_dig_ring_effects.py::test_red_thread_band_rerolls_only_the_first_missed_attack

// test_dig_ring_effects.py::test_red_thread_band_preserves_reroll_during_silenced_round

// test_dig_ring_events.py::test_ring_encounters_are_depth_staggered_genuine_choices

// test_dig_ring_events.py::test_ring_encounter_risky_success_grants_its_unique_ring[surveyors_cairn-surveyors_loop]

// test_dig_ring_events.py::test_ring_encounter_risky_success_grants_its_unique_ring[ruinwager_vault-ruinwager_signet]

// test_dig_ring_events.py::test_ring_encounter_risky_success_grants_its_unique_ring[red_thread_shrine-red_thread_band]

// test_dig_ring_events.py::test_repeat_ring_encounter_keeps_outcome_without_duplicate_gear
#[test]
fn dig_ring_events_repeat_keeps_outcome_without_duplicate_gear() {
    let resolution =
        resolve_canonical_event_with_policy("surveyors_cairn", "risky", rolls(0.0), policy())
            .expect("repeat encounter resolves");
    let owned = BTreeSet::from(["surveyors_loop".to_owned()]);
    let selected = select_canonical_reward(
        &resolution_outcome(&resolution),
        &owned,
        &BTreeSet::new(),
        0,
        8,
        0.0,
    )
    .expect("repeat reward selection succeeds");
    assert!(resolution.succeeded);
    assert!(resolution.advance > 0);
    assert_eq!(selected.reward, None);
    assert!(selected.duplicate_gear_reward);
    assert!(selected.eligible_gear.is_empty());
}

// test_dig_unique_gear_effects.py::test_broken_unique_gear_does_not_seed_its_combat_effect

// test_dig_unique_gear_effects.py::test_nullweave_blocks_first_status_and_anchor_blocks_first_player_skip

// test_dig_unique_gear_effects.py::test_briarplate_reflects_first_landed_boss_hit

// test_dig_unique_gear_effects.py::test_springheel_boots_counter_first_dodge

// test_dig_unique_gear_effects.py::test_blood_locket_heals_on_first_crit_without_overhealing

// test_dig_new_relic_effects.py::test_chipped_compass_adds_one_block_to_safe_success
#[test]
fn dig_new_relic_effects_chipped_compass_adds_one_block_to_safe_success() {
    let ordinary =
        resolve_canonical_event_with_policy("surveyors_cairn", "safe", rolls(0.0), policy())
            .expect("ordinary event resolves");
    let with_compass = resolve_canonical_event_with_policy(
        "surveyors_cairn",
        "safe",
        rolls(0.0),
        CanonicalEventPolicy {
            chipped_compass: true,
            ..policy()
        },
    )
    .expect("compass event resolves");
    assert!(ordinary.succeeded && with_compass.succeeded);
    assert_eq!(ordinary.advance + 1, with_compass.advance);
}

// test_dig_new_relic_effects.py::test_black_wax_seal_boosts_cursed_risky_success_and_spends_duration
#[test]
fn dig_new_relic_effects_black_wax_seal_boosts_cursed_risky_success_and_spends_duration() {
    let resolution = resolve_canonical_event_with_policy(
        "ruinwager_vault",
        "risky",
        rolls(0.42),
        CanonicalEventPolicy {
            active_temp_curse: true,
            active_curse_remaining: Some(3),
            black_wax_seal: true,
            ..policy()
        },
    )
    .expect("black-wax event resolves");
    assert!(resolution.succeeded);
    assert!(resolution.black_wax_seal_spent);
    assert_eq!(resolution.active_curse_remaining_after, Some(2));
}

// test_dig_new_relic_effects.py::test_burning_ledger_increases_event_gains_and_strengthened_losses
#[test]
fn dig_new_relic_effects_burning_ledger_increases_event_gains_and_strengthened_losses() {
    let gain = |burning_ledger| {
        resolve_canonical_event_with_policy(
            "arcanist_library",
            "risky",
            rolls(0.0),
            CanonicalEventPolicy {
                burning_ledger,
                ..policy()
            },
        )
        .expect("ledger gain resolves")
    };
    let loss = |burning_ledger| {
        resolve_canonical_event_with_policy(
            "ruinwager_vault",
            "risky",
            rolls(0.99),
            CanonicalEventPolicy {
                burning_ledger,
                ..policy()
            },
        )
        .expect("ledger loss resolves")
    };
    let ordinary_gain = gain(false);
    let ledger_gain = gain(true);
    let ordinary_loss = loss(false);
    let ledger_loss = loss(true);
    assert_eq!(ordinary_gain.jc, 73);
    assert_eq!(ledger_gain.jc, 84);
    assert_eq!(ordinary_loss.jc, -18);
    assert_eq!(ledger_loss.jc, -22);
}

// The Lantern Stub and Bone Abacus source nodes now have their unique active
// contracts in `dig_relic_rework::tests`; keep this unadmitted audit file from
// defining duplicate test identities before TSV admission.

// test_dig_new_relic_effects.py::test_paper_crane_blocks_first_boss_status

// test_dig_new_relic_effects.py::test_bottled_quake_adds_damage_to_first_landed_hit
