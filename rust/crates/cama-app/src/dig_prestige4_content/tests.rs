use std::collections::{BTreeSet, VecDeque};

use super::*;
use crate::dig_bosses::boss_pool_for_tier;
use crate::dig_loot::{
    CanonicalEventPolicy, CanonicalEventRolls, canonical_event, resolve_canonical_event_with_policy,
};

#[derive(Debug, Default)]
struct ScriptedEntropy {
    units: VecDeque<f64>,
    selection: usize,
}

impl ScriptedEntropy {
    fn new(units: impl IntoIterator<Item = f64>) -> Self {
        Self {
            units: units.into_iter().collect(),
            selection: 0,
        }
    }
}

impl Prestige4Entropy for ScriptedEntropy {
    fn unit(&mut self) -> f64 {
        self.units.pop_front().unwrap_or(0.0)
    }

    fn choose_index(&mut self, upper_bound: usize) -> usize {
        if upper_bound == 0 {
            return 0;
        }
        let index = self.selection % upper_bound;
        self.selection += 1;
        index
    }
}

#[derive(Debug)]
struct UnitChoosingEntropy {
    units: VecDeque<f64>,
}

impl UnitChoosingEntropy {
    fn new(units: impl IntoIterator<Item = f64>) -> Self {
        Self {
            units: units.into_iter().collect(),
        }
    }
}

impl Prestige4Entropy for UnitChoosingEntropy {
    fn unit(&mut self) -> f64 {
        self.units.pop_front().unwrap_or(0.99)
    }

    fn choose_index(&mut self, upper_bound: usize) -> usize {
        if upper_bound == 0 {
            return 0;
        }
        ((self.unit().clamp(0.0, 1.0 - f64::EPSILON) * upper_bound as f64) as usize)
            .min(upper_bound - 1)
    }
}

#[test]
fn test_new_bosses_gated_to_prestige_4() {
    for (boss_id, depth) in [
        ("blightcoil", 150),
        ("rimebound_king", 200),
        ("spineback", 275),
    ] {
        let offered = |prestige| {
            boss_pool_for_tier(depth, prestige)
                .iter()
                .any(|boss| boss.boss_id == boss_id)
        };
        assert!(offered(4));
        assert!(!offered(3));
    }
}

#[test]
fn test_artifact_skip_does_not_consume_entropy() {
    let mut entropy = ScriptedEntropy::new([0.123]);
    let result = roll_artifact_stage(
        ArtifactRollPlan {
            depth: 10,
            rate_modifier: 1.0,
            skip_artifact: true,
        },
        &BTreeSet::new(),
        &mut entropy,
    );
    assert_eq!(result, None);
    assert!((entropy.unit() - 0.123).abs() < f64::EPSILON);
}

#[test]
fn test_artifact_rate_modifier_is_multiplicative() {
    let modifier = artifact_rate_modifier(true, 2.0, 0.75, 2.0, 0.25, 0.5);
    assert!((modifier - 2.0625).abs() < f64::EPSILON);
    assert_eq!(artifact_rate_modifier(false, 1.0, 1.0, 1.0, 0.0, 1.0), 1.0);
}

#[test]
fn test_artifact_rarity_and_layer_fallback_match_python_roll() {
    assert_eq!(rarity_for_roll(0.59), Rarity::Common);
    assert_eq!(rarity_for_roll(0.60), Rarity::Uncommon);
    assert_eq!(rarity_for_roll(0.90), Rarity::Rare);
    assert_eq!(rarity_for_roll(0.99), Rarity::Legendary);

    let owned = BTreeSet::new();
    let dirt_common = ordinary_relic_candidates(10, Rarity::Common, &owned);
    assert!(!dirt_common.is_empty());
    assert!(dirt_common.iter().all(|artifact| artifact.layer == "Dirt"));
    assert!(
        dirt_common
            .iter()
            .any(|artifact| artifact.id == "midas_splinter")
    );

    let legendary_fallback = ordinary_relic_candidates(10, Rarity::Legendary, &owned);
    assert!(!legendary_fallback.is_empty());
    assert!(
        legendary_fallback
            .iter()
            .all(|artifact| is_ordinary_relic(*artifact) && artifact.rarity == Rarity::Legendary)
    );
    assert!(
        legendary_fallback
            .iter()
            .any(|artifact| artifact.layer != "Dirt")
    );

    let mut entropy = UnitChoosingEntropy::new([0.0, 0.0, 0.999_999]);
    let stage = roll_artifact_stage(
        ArtifactRollPlan {
            depth: 10,
            rate_modifier: 1.0,
            skip_artifact: false,
        },
        &owned,
        &mut entropy,
    )
    .expect("deterministic common artifact");
    assert_eq!(
        stage.definition,
        *dirt_common.last().expect("dirt candidate")
    );
    assert_eq!(stage.current_run_artifacts_delta, 1);

    let owned_dirt = dirt_common
        .iter()
        .map(|artifact| artifact.id.to_owned())
        .collect::<BTreeSet<_>>();
    let fallback_after_owned = ordinary_relic_candidates(10, Rarity::Common, &owned_dirt);
    assert!(
        fallback_after_owned
            .iter()
            .any(|artifact| artifact.layer != "Dirt")
    );
}

#[test]
fn test_diviners_knot_boosts_risky_success() {
    let base = canonical_event("underground_stream")
        .and_then(|event| event.risky_option.as_ref())
        .expect("risky option")
        .success_chance;
    let rolls = CanonicalEventRolls {
        success_roll: base + 0.05,
        ..CanonicalEventRolls::default()
    };
    let resolve = |diviners_knot| {
        resolve_canonical_event_with_policy(
            "underground_stream",
            "risky",
            rolls,
            CanonicalEventPolicy {
                diviners_knot,
                ..CanonicalEventPolicy::default()
            },
        )
        .expect("risky resolution")
        .succeeded
    };
    assert!(!resolve(false));
    assert!(resolve(true));
}
