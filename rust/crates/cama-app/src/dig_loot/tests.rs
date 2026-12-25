use std::collections::BTreeSet;

use super::*;

#[test]
fn survival_improves_risky_and_desperate_rolls_and_stops_at_twenty_points() {
    for (event_id, choice, base_chance) in [
        ("underground_stream", "risky", 0.62),
        ("creeper_ambush", "desperate", 0.40),
    ] {
        let resolve = |survival, roll| {
            resolve_canonical_event_with_policy(
                event_id,
                choice,
                CanonicalEventRolls {
                    success_roll: roll,
                    ..Default::default()
                },
                CanonicalEventPolicy {
                    survival,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        for points in 1..=20 {
            let roll = base_chance + points as f64 * 0.01 - 0.005;
            assert!(!resolve(points - 1, roll).succeeded);
            assert!(resolve(points, roll).succeeded);
        }
        assert!(!resolve(20, base_chance + 0.205).succeeded);
        assert_eq!(resolve(20, 0.9), resolve(i64::MAX, 0.9));
        assert_eq!(resolve(0, 0.5), resolve(-1, 0.5));
        // Survival changes the selected branch, not the value of its reward.
        assert_eq!(resolve(0, 0.0).jc, resolve(20, 0.0).jc);
    }
}

#[test]
fn survival_preserves_guaranteed_safe_choices_and_cruel_echoes() {
    let safe = |survival, cruel_safe_failure| {
        resolve_canonical_event_with_policy(
            "underground_stream",
            "safe",
            CanonicalEventRolls {
                success_roll: 0.99,
                cruel_echo_roll: Some(0.01),
                ..Default::default()
            },
            CanonicalEventPolicy {
                survival,
                cruel_safe_failure,
                ..Default::default()
            },
        )
        .unwrap()
    };
    assert_eq!(safe(0, 0.0), safe(20, 0.0));
    assert!(safe(20, 0.0).succeeded);
    assert!(!safe(20, 0.1).succeeded);
    assert_eq!(safe(0, 0.1), safe(20, 0.1));
}

#[test]
fn tunnel_findings_lock_answers_ignore_luck_light_and_perks() {
    let lock = canonical_event("drowned_lock").unwrap();
    assert_eq!(
        lock.risky_option.as_ref().unwrap().label,
        "High · low · middle"
    );
    for clue in &lock.descriptions {
        let (_, after_high) = clue.split_once("chin").expect("highest mark");
        let (_, after_low) = after_high.split_once("boot").expect("lowest mark");
        assert!(after_low.contains("belt"), "the last mark is in the middle");
    }
    for luminosity in [0, 100] {
        let policy = CanonicalEventPolicy {
            luminosity,
            cruel_safe_failure: 1.0,
            survival: 20,
            risky_success_bonus: 0.25,
            ..Default::default()
        };
        for roll in [0.0, 1.0] {
            for (choice, solved) in [("safe", false), ("risky", true), ("desperate", false)] {
                let result = resolve_canonical_event_with_policy(
                    "drowned_lock",
                    choice,
                    CanonicalEventRolls {
                        success_roll: roll,
                        cruel_echo_roll: Some(0.0),
                        ..Default::default()
                    },
                    policy,
                )
                .unwrap();
                assert_eq!(result.choice, choice);
                assert_eq!(result.succeeded, solved);
                assert!(!result.cruel_echoes);
            }
        }
    }
}

#[test]
fn authored_event_chains_are_finite_and_bounded() {
    for event in canonical_event_catalog() {
        let mut seen = BTreeSet::new();
        let mut next = Some(event);
        while let Some(current) = next {
            assert!(
                seen.insert(current.id.as_str()),
                "cycle starting at {}",
                event.id
            );
            assert!(seen.len() <= 3, "authored chains must fit three events");
            next = current
                .next_event_id
                .as_deref()
                .map(|id| canonical_event(id).expect("authored follow-up exists"));
        }
    }
}

#[test]
fn veteran_miner_improves_risky_odds_without_multiplying_coins() {
    for choice in ["risky", "desperate"] {
        let event = canonical_event_catalog()
            .iter()
            .find(|event| {
                let option = if choice == "risky" {
                    &event.risky_option
                } else {
                    &event.desperate_option
                };
                option.as_ref().is_some_and(|option| {
                    option.success_chance > 0.1
                        && option.success_chance < 0.8
                        && option.failure.is_some()
                })
            })
            .expect("authored risky choice");
        let option = if choice == "risky" {
            event.risky_option.as_ref()
        } else {
            event.desperate_option.as_ref()
        }
        .unwrap();
        let rolls = CanonicalEventRolls {
            success_roll: option.success_chance + 0.025,
            ..Default::default()
        };
        let plain = resolve_canonical_event_with_policy(
            &event.id,
            choice,
            rolls,
            CanonicalEventPolicy::default(),
        )
        .unwrap();
        let veteran = resolve_canonical_event_with_policy(
            &event.id,
            choice,
            rolls,
            CanonicalEventPolicy {
                risky_success_bonus: 0.05,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!plain.succeeded);
        assert!(veteran.succeeded, "{choice} receives the chance bonus");
        let winning_rolls = CanonicalEventRolls {
            success_roll: 0.0,
            ..Default::default()
        };
        let plain_win = resolve_canonical_event_with_policy(
            &event.id,
            choice,
            winning_rolls,
            CanonicalEventPolicy::default(),
        )
        .unwrap();
        assert_eq!(
            veteran.jc, plain_win.jc,
            "chance perk does not scale payout"
        );
    }
}

fn roll_event(depth: i64, entropy: &mut SeededLootEntropy) -> &'static CanonicalEventDef {
    roll_canonical_event(
        CanonicalEventRollContext {
            depth,
            luminosity: 100,
            prestige_level: 0,
            eligible_quest_ids: &BTreeSet::new(),
            void_bait_active: false,
            rare_event_multiplier: 0.0,
            legendary_event_multiplier: 0.0,
        },
        entropy.unit(),
    )
    .expect("eligible event")
}

#[test]
fn rolled_events_fit_the_depth_layer_and_prestige() {
    let mut entropy = SeededLootEntropy::new(42);
    for _ in 0..500 {
        let event = roll_event(5, &mut entropy);
        assert!(event.min_depth.is_none_or(|minimum| minimum <= 5));
        assert!(event.max_depth.is_none_or(|maximum| maximum >= 5));
        assert!(event.layer.as_deref().is_none_or(|layer| layer == "Dirt"));
        assert_eq!(roll_event(200, &mut entropy).min_prestige, 0);
    }
}

#[test]
fn rolled_events_follow_their_weights() {
    let weight = |event: &&CanonicalEventDef| canonical_event_weight(event, 100, 0.0, 0.0, false);
    let eligible = canonical_eligible_events(30, 100, 0, &BTreeSet::new());
    let total = eligible.iter().map(weight).sum::<f64>();
    let rare = eligible
        .iter()
        .filter(|event| event.rarity == Rarity::Rare)
        .map(weight)
        .sum::<f64>();
    let expected = rare / total;
    let mut entropy = SeededLootEntropy::new(20_260_412);
    let rare_hits = (0..5_000)
        .filter(|_| roll_event(30, &mut entropy).rarity == Rarity::Rare)
        .count();
    let share = rare_hits as f64 / 5_000.0;
    assert!((share - expected).abs() < 0.02, "{share} vs {expected}");
}

#[test]
fn quest_events_are_eligible_only_when_named() {
    let starter_is_eligible = |quests: &BTreeSet<String>| {
        canonical_eligible_events(25, 100, 0, quests)
            .iter()
            .any(|event| event.id == "agh_s1")
    };
    assert!(!starter_is_eligible(&BTreeSet::new()));
    assert!(starter_is_eligible(&BTreeSet::from(["agh_s1".to_owned()])));
}

#[test]
fn every_event_has_a_safe_option_or_boons() {
    for event in canonical_event_catalog() {
        let has_a_way_out = if event.complexity == EventComplexity::Boon {
            !event.boon_options.is_empty()
        } else {
            event.safe_option.is_some()
        };
        assert!(has_a_way_out, "{}", event.id);
    }
}

#[test]
fn quest_finales_resolve_to_typed_rewards() {
    let agh = resolve_canonical_quest_finale(&canonical_quest_catalog()[0].finale, &[])
        .expect("Aghanim finale");
    assert_eq!(
        agh,
        CanonicalQuestFinaleOutcome::JcPlusGuildModifier {
            personal_jc: 75,
            modifier_id: "reagent_spill".to_owned(),
            duration_seconds: 1_800,
            modifier_payload: serde_json::json!({"jc_event_bonus_pct": 25}),
        }
    );

    let necro = resolve_canonical_quest_finale(&canonical_quest_catalog()[1].finale, &[0.0, 0.99])
        .expect("Necropolis finale");
    assert_eq!(
        necro,
        CanonicalQuestFinaleOutcome::RelicGrant {
            relic_name: "Cloak of the Necropolis of Long Silence".to_owned(),
            artifact_id:
                "pinnacle:Cloak of the Necropolis:Long Silence:boss_hp_minus_10:streak_immunity"
                    .to_owned(),
            relic_stat_ids: vec!["boss_hp_minus_10".to_owned(), "streak_immunity".to_owned()],
        }
    );
}

#[test]
fn canonical_event_resolution_returns_typed_success_failure_and_boon() {
    let success = resolve_canonical_event("gas_pocket", "risky", 0.0).expect("success");
    assert!(success.succeeded);
    assert_eq!(success.advance, 2);
    assert_eq!(success.jc, 10);
    assert_eq!(success.message, "The gas was harmless! And behind it—gems!");

    let failure = resolve_canonical_event("gas_pocket", "risky", 0.99).expect("failure");
    assert!(!failure.succeeded);
    assert!(failure.cave_in);
    assert_eq!(failure.message, "The gas ignites! BOOM!");

    let boon = resolve_canonical_event("enchanting_table", "boon_1", 0.0).expect("boon");
    assert_eq!(
        boon.buff.as_ref().map(|buff| buff.id.as_str()),
        Some("fortune")
    );
    assert_eq!(boon.message, "You chose Fortune!");
    assert!(resolve_canonical_event("gas_pocket", "boon_99", 0.0).is_err());
}

#[test]
fn canonical_policy_ports_darkness_cruel_echoes_scaling_and_curse_persistence() {
    let dark = resolve_canonical_event_with_policy(
        "gas_pocket",
        "safe",
        CanonicalEventRolls {
            success_roll: 0.99,
            ..CanonicalEventRolls::default()
        },
        CanonicalEventPolicy {
            luminosity: 0,
            ..CanonicalEventPolicy::default()
        },
    )
    .expect("pitch-black forced risky");
    assert_eq!(dark.choice, "risky");
    assert!(!dark.succeeded);
    assert!(dark.cave_in);

    let cruel = resolve_canonical_event_with_policy(
        "underground_stream",
        "safe",
        CanonicalEventRolls {
            // Python draws this before the ordinary safe success roll.
            success_roll: 0.99,
            cruel_echo_roll: Some(0.05),
            ..CanonicalEventRolls::default()
        },
        CanonicalEventPolicy {
            cruel_safe_failure: 0.10,
            ..CanonicalEventPolicy::default()
        },
    )
    .expect("cruel echoes");
    assert_eq!(cruel.advance, -1);
    assert_eq!(cruel.jc, -1);
    assert_eq!(
        cruel.message,
        "Cruel Echoes! Even safety betrays you. Lost 1 block and 1 JC."
    );

    let curse = resolve_canonical_event_with_policy(
        "spore_debt",
        "risky",
        CanonicalEventRolls {
            success_roll: 0.99,
            ..CanonicalEventRolls::default()
        },
        CanonicalEventPolicy::default(),
    )
    .expect("curse failure");
    let persisted = curse.persisted_curse.expect("persisted curse");
    assert_eq!(persisted.duration_digs, 5);
    assert_eq!(persisted.effect["cave_in_bonus"], serde_json::json!(0.12));

    let payout = resolve_canonical_event_with_policy(
        "gas_pocket",
        "risky",
        CanonicalEventRolls {
            success_roll: 0.0,
            ..CanonicalEventRolls::default()
        },
        CanonicalEventPolicy::default(),
    )
    .expect("positive economy scaling");
    assert_eq!(payout.jc, 7);
}

#[test]
fn canonical_policy_uses_python_rng_plan_and_bankers_rounding() {
    let policy = CanonicalEventPolicy {
        cruel_safe_failure: 0.10,
        ..CanonicalEventPolicy::default()
    };
    assert!(canonical_event_needs_cruel_echo_roll(
        "underground_stream",
        "safe",
        policy
    ));
    assert!(canonical_event_needs_cruel_echo_roll(
        "gas_pocket",
        "safe",
        policy
    ));
    assert!(!canonical_event_needs_cruel_echo_roll(
        "underground_stream",
        "risky",
        policy
    ));
    assert!(!canonical_event_needs_cruel_echo_roll(
        "underground_stream",
        "safe",
        CanonicalEventPolicy {
            luminosity: 0,
            ..policy
        }
    ));

    // Python's round ties to the nearest even integer for both signs.
    assert_eq!(round_i64(1.5), 2);
    assert_eq!(round_i64(2.5), 2);
    assert_eq!(round_i64(-1.5), -2);
    assert_eq!(round_i64(-2.5), -2);
    assert_eq!(round_i64(1.6), 2);
    assert_eq!(round_i64(-1.6), -2);
}

fn non_jc_reward_outcome(
    gear: &[&str],
    consumables: &[&str],
    artifacts: &[&str],
) -> CanonicalEventOutcome {
    CanonicalEventOutcome {
        description: "Found".to_owned(),
        advance: 0,
        jc: 0,
        cave_in: false,
        streak_loss: 0,
        curse: None,
        gear_reward_pool: gear.iter().map(ToString::to_string).collect(),
        consumable_reward_pool: consumables.iter().map(ToString::to_string).collect(),
        artifact_reward_pool: artifacts.iter().map(ToString::to_string).collect(),
    }
}

#[test]
fn non_jc_reward_pool_validation_rejects_unknown_ids() {
    let mut event = canonical_event_catalog()[0].clone();
    event
        .safe_option
        .as_mut()
        .expect("safe option")
        .success
        .consumable_reward_pool = vec!["missing_supply".to_owned()];
    let error = validate_canonical_event_reward_pools(&[event]).expect_err("invalid pool");
    assert!(error.contains("missing_supply"));
}

#[test]
fn non_jc_owned_unique_reward_falls_back_to_unowned_artifact() {
    let outcome = non_jc_reward_outcome(&["glassbreaker_pick"], &[], &["miner_s_lullaby"]);
    let selection = select_canonical_reward(
        &outcome,
        &BTreeSet::from(["glassbreaker_pick".to_owned()]),
        &BTreeSet::new(),
        0,
        MAX_INVENTORY_SLOTS,
        0.0,
    )
    .expect("reward selection");
    assert_eq!(
        selection.reward,
        Some(CanonicalReward::Artifact("miner_s_lullaby".to_owned()))
    );
}

#[test]
fn non_jc_full_inventory_falls_back_from_consumable_to_artifact() {
    let outcome = non_jc_reward_outcome(&[], &["rescue_line"], &["miner_s_lullaby"]);
    let selection = select_canonical_reward(
        &outcome,
        &BTreeSet::new(),
        &BTreeSet::new(),
        MAX_INVENTORY_SLOTS,
        MAX_INVENTORY_SLOTS,
        0.0,
    )
    .expect("reward selection");
    assert!(selection.eligible_consumables.is_empty());
    assert_eq!(
        selection.reward,
        Some(CanonicalReward::Artifact("miner_s_lullaby".to_owned()))
    );
}

#[test]
fn non_jc_plain_event_has_no_reward_candidates() {
    let outcome = non_jc_reward_outcome(&[], &[], &[]);
    let selection = select_canonical_reward(
        &outcome,
        &BTreeSet::new(),
        &BTreeSet::new(),
        0,
        MAX_INVENTORY_SLOTS,
        0.0,
    )
    .expect("plain outcome");
    assert!(selection.reward.is_none());
}

#[test]
fn non_jc_artifact_pool_selects_one_unowned_artifact() {
    let outcome = non_jc_reward_outcome(&[], &[], &["miner_s_lullaby", "map_of_the_first_descent"]);
    let selection = select_canonical_reward(
        &outcome,
        &BTreeSet::new(),
        &BTreeSet::new(),
        0,
        MAX_INVENTORY_SLOTS,
        0.0,
    )
    .expect("artifact pool");
    assert_eq!(selection.eligible_artifacts.len(), 2);
    assert!(matches!(
        selection.reward,
        Some(CanonicalReward::Artifact(_))
    ));
}

#[test]
fn artifact_display_label_never_shows_a_raw_id() {
    assert_eq!(artifact_display_label("mole_claws", true), "Mole Claws");
    assert_eq!(
        artifact_display_label("miner_s_lullaby", false),
        "The Miner's Lullaby"
    );
    // A legacy pool suffix is re-derived from the rolled stats.
    assert_eq!(
        artifact_display_label("pinnacle:Crown:Echoes:hp_plus_1:boss_payout_5", false),
        "Crown of Scales and Tribute"
    );
    assert_eq!(
        artifact_display_label("pinnacle:Crown:Echoes:hp_plus_1:boss_payout_5", true),
        "Crown of Scales and Tribute (Tougher skin, Bosses pay better)"
    );
    // A bespoke quest suffix is kept.
    assert_eq!(
        artifact_display_label(
            "pinnacle:Cloak of the Necropolis:Long Silence:streak_immunity:boss_hp_minus_10",
            false
        ),
        "Cloak of the Necropolis of Long Silence"
    );
    assert_eq!(
        artifact_display_label("retired_trinket", true),
        "Retired Trinket"
    );
    assert_eq!(artifact_display_label("", true), "Unknown artifact");
}
