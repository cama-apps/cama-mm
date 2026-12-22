use std::collections::{BTreeMap, BTreeSet};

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
fn tunnel_findings_are_discoverable_before_prestige_and_keep_the_box_behind_the_lock() {
    let eligible = |depth, id| {
        canonical_eligible_events(depth, 100, 0, &BTreeSet::new())
            .iter()
            .any(|event| event.id == id)
    };
    for (id, min, max) in [("frog_shift", 5, 55), ("drowned_lock", 35, 140)] {
        assert!(!eligible(min - 1, id));
        assert!(eligible(min, id));
        assert!(eligible(max, id));
        assert!(!eligible(max + 1, id));
    }
    assert!(!eligible(55, "lockkeepers_strongbox"));
}

#[test]
fn tunnel_findings_frog_songs_grant_the_advertised_boons() {
    for (choice, effect) in [("boon_0", "advance_bonus"), ("boon_1", "cave_in_reduction")] {
        let buff = resolve_canonical_event("frog_shift", choice, 0.0)
            .unwrap()
            .buff
            .unwrap();
        assert_eq!(buff.duration_digs, 3);
        assert!(buff.effect[effect].as_f64().unwrap() > 0.0);
    }
}

#[test]
fn tunnel_findings_striking_the_pipe_can_replace_or_lose_the_line() {
    let box_result =
        |roll| resolve_canonical_event("lockkeepers_strongbox", "desperate", roll).unwrap();
    assert_eq!(box_result(0.0).gear_reward_pool, ["anchor_boots"]);
    assert!(box_result(0.99).gear_reward_pool.is_empty());
    assert!(box_result(0.99).consumable_reward_pool.is_empty());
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
fn test_ten_consumables() {
    assert_eq!(CONSUMABLES.len(), 13);
    let ids = CONSUMABLES
        .iter()
        .map(|item| item.id)
        .collect::<BTreeSet<_>>();
    assert!(ids.contains("torch"));
    assert!(ids.contains("void_bait"));
    assert!(ids.contains("streak_charm"));
}

#[test]
fn test_artifact_count() {
    assert_eq!(artifact_catalog().len(), 47);
}

#[test]
fn test_fungal_artifacts_exist() {
    assert!(
        artifact_catalog()
            .iter()
            .filter(|artifact| artifact.layer == "Fungal Depths")
            .count()
            >= 4
    );
}

#[test]
fn test_aegis_fragment_exists() {
    let artifact = artifact_catalog()
        .into_iter()
        .find(|artifact| artifact.id == "aegis_fragment")
        .expect("aegis fragment");
    assert!(artifact.is_relic);
}

#[test]
fn test_rarity_weights_constant() {
    assert_eq!(
        BTreeMap::from([
            ("common", 70),
            ("uncommon", 20),
            ("rare", 15),
            ("legendary", 10),
        ]),
        RARITY_WEIGHTS
            .iter()
            .map(|(rarity, weight)| (rarity.as_str(), *weight))
            .collect()
    );
}

#[test]
fn canonical_event_snapshot_is_complete() {
    let canonical = canonical_event_catalog();
    assert_eq!(canonical_event_snapshot_hash(), 0x1381a07605cdc77b);
    assert_eq!(canonical.len(), 206);
    assert_eq!(
        canonical.first().map(|event| event.id.as_str()),
        Some("underground_stream")
    );
    assert_eq!(
        canonical.last().map(|event| event.id.as_str()),
        Some("first_descent_cartography")
    );
}

#[test]
fn canonical_quest_snapshot_preserves_typed_finales() {
    assert_eq!(canonical_quest_snapshot_hash(), 0x6a5271037f7e49f3);
    let quests = canonical_quest_catalog();
    assert_eq!(quests.len(), 3);
    assert_eq!(quests[0].quest_id, "agh_lost_trial");
    assert_eq!(quests[0].step_event_ids.len(), 5);
    assert_eq!(quests[1].quest_id, "necropolis_below");
    assert_eq!(
        quests[2].starter_prereq.system_predicate.as_deref(),
        Some("bet_within_7d")
    );

    assert!(matches!(
        quests[0].finale,
        CanonicalQuestFinale::JcPlusGuildModifier {
            personal_jc: 75,
            ref modifier_id,
            duration_seconds: 1_800,
            ..
        } if modifier_id == "reagent_spill"
    ));
    assert!(matches!(
        quests[1].finale,
        CanonicalQuestFinale::RelicGrant {
            roll_count: 2,
            ref relic_base,
            ..
        } if relic_base == "Cloak of the Necropolis"
    ));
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
fn canonical_event_snapshot_preserves_all_authored_effects() {
    let event = canonical_event("spore_debt").expect("spore debt");
    let curse = event
        .risky_option
        .as_ref()
        .and_then(|choice| choice.failure.as_ref())
        .and_then(|outcome| outcome.curse.as_ref())
        .expect("spore debt curse");
    assert_eq!(curse.id, "spore_debt_curse");
    assert_eq!(curse.duration_digs, 3);
    assert_eq!(curse.effect["cave_in_bonus"], serde_json::json!(0.08));

    let boon = canonical_event("enchanting_table").expect("enchanting table");
    assert_eq!(boon.boon_options.len(), 3);
    assert_eq!(boon.boon_options[0].id, "efficiency");
    assert_eq!(
        boon.boon_options[1].effect["jc_bonus"],
        serde_json::json!(7)
    );

    let marquee = canonical_event("helltide_bell").expect("helltide bell");
    assert_eq!(
        marquee.guild_modifier_on_success,
        Some(serde_json::json!({
            "id": "helltide_active",
            "duration_seconds": 1800,
            "payload": {"tax_per_dig": 5}
        }))
    );

    let quest = canonical_event("agh_s1").expect("quest event");
    assert_eq!(quest.quest_id.as_deref(), Some("agh_lost_trial"));
    assert_eq!(quest.quest_step, Some(1));

    let rewarded = canonical_event("collapsed_armory_cache").expect("reward event");
    let outcome = &rewarded.risky_option.as_ref().expect("risky").success;
    assert_eq!(outcome.gear_reward_pool.len(), 8);
    assert_eq!(outcome.consumable_reward_pool, ["warding_salts"]);

    let mut outcomes = 0;
    let mut curses = 0;
    let mut streak_losses = 0;
    let mut gear_rewards = 0;
    let mut consumable_rewards = 0;
    let mut artifact_rewards = 0;
    for event in canonical_event_catalog() {
        for option in [
            event.safe_option.as_ref(),
            event.risky_option.as_ref(),
            event.desperate_option.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            for outcome in [Some(&option.success), option.failure.as_ref()]
                .into_iter()
                .flatten()
            {
                outcomes += 1;
                curses += usize::from(outcome.curse.is_some());
                streak_losses += usize::from(outcome.streak_loss > 0);
                gear_rewards += usize::from(!outcome.gear_reward_pool.is_empty());
                consumable_rewards += usize::from(!outcome.consumable_reward_pool.is_empty());
                artifact_rewards += usize::from(!outcome.artifact_reward_pool.is_empty());
            }
        }
    }
    assert_eq!(outcomes, 697);
    assert_eq!(curses, 43);
    assert_eq!(streak_losses, 27);
    assert_eq!(gear_rewards, 11);
    assert_eq!(consumable_rewards, 17);
    assert_eq!(artifact_rewards, 4);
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

#[test]
fn test_three_p5_relics_defined() {
    let ids = artifact_catalog()
        .into_iter()
        .filter(|artifact| artifact.is_relic && artifact.min_prestige >= 5 && !artifact.trophy)
        .map(|artifact| artifact.id)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        ids,
        BTreeSet::from(["echo_lantern", "hollow_fang", "patient_stone"])
    );
}

#[test]
fn test_p5_relics_cover_each_axis() {
    let ids = artifact_catalog()
        .into_iter()
        .filter(|artifact| artifact.min_prestige >= 5)
        .map(|artifact| artifact.id)
        .collect::<BTreeSet<_>>();
    assert!(ids.contains("hollow_fang"));
    assert!(ids.contains("echo_lantern"));
    assert!(ids.contains("patient_stone"));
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
fn non_jc_new_encounter_catalog_has_nine_non_jc_events() {
    let ids = BTreeSet::from([
        "abandoned_forge",
        "salted_threshold",
        "frayed_lifeline",
        "quartermaster_s_niche",
        "collapsed_armory_cache",
        "relic_bearing_strata",
        "prospector_s_last_pack",
        "song_below_stone",
        "first_descent_cartography",
    ]);
    for event_id in ids {
        let event = canonical_event(event_id).expect("non-JC event");
        for outcome in [
            event.safe_option.as_ref(),
            event.risky_option.as_ref(),
            event.desperate_option.as_ref(),
        ]
        .into_iter()
        .flatten()
        .flat_map(|option| [Some(&option.success), option.failure.as_ref()])
        .flatten()
        {
            assert!(outcome.jc <= 0, "{event_id}");
        }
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
fn non_jc_lore_curios_are_unique_and_statless() {
    let catalog = artifact_catalog();
    for artifact_id in ["miner_s_lullaby", "map_of_the_first_descent"] {
        let artifact = catalog
            .iter()
            .find(|artifact| artifact.id == artifact_id)
            .expect("lore curio");
        assert_eq!(artifact.rarity, Rarity::Legendary);
        assert!(!artifact.is_relic);
        assert!(!artifact.trophy);
    }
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
fn non_jc_event_outcome_exposes_every_reward_pool() {
    let event = canonical_event("collapsed_armory_cache").expect("reward event");
    let outcome = &event.risky_option.as_ref().expect("risky").success;
    assert_eq!(outcome.gear_reward_pool.len(), 8);
    assert_eq!(outcome.consumable_reward_pool, ["warding_salts"]);
    assert!(outcome.artifact_reward_pool.is_empty());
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

/// The social burn encounters in the live event catalog: each one splashes a
/// success-triggered burn whose authored cost covers the maximum +50% payout
/// jitter, so a fully funded encounter always deflates.
mod social_burn_encounters {
    use super::*;

    struct Expected {
        id: &'static str,
        rarity: Rarity,
        min_depth: i64,
        strategy: &'static str,
        victim_count: usize,
        penalty_jc: i64,
        payout: i64,
    }

    fn assert_encounter(expected: Expected) {
        let event = canonical_event(expected.id).expect("live encounter");
        assert_eq!(event.rarity, expected.rarity);
        assert_eq!(event.min_depth, Some(expected.min_depth));
        assert_eq!(event.max_depth, None);
        assert!(event.social);
        let splash = event.splash.as_ref().expect("encounter splash");
        assert_eq!(splash.trigger, "success");
        assert_eq!(splash.mode, "burn");
        assert_eq!(splash.strategy, expected.strategy);
        assert_eq!(splash.victim_count, expected.victim_count);
        assert_eq!(splash.penalty_jc, expected.penalty_jc);
        let payout = event
            .risky_option
            .as_ref()
            .expect("risky option")
            .success
            .jc;
        assert_eq!(payout, expected.payout);
        assert!(
            splash.victim_count as f64 * splash.penalty_jc as f64 >= payout as f64 * 1.5,
            "{} burn must cover the maximum payout",
            expected.id
        );
    }

    #[test]
    fn hungering_dark() {
        assert_encounter(Expected {
            id: "hungering_dark",
            rarity: Rarity::Uncommon,
            min_depth: 10,
            strategy: "richest_n",
            victim_count: 2,
            penalty_jc: 5,
            payout: 5,
        });
    }

    #[test]
    fn deny_the_seam() {
        assert_encounter(Expected {
            id: "deny_the_seam",
            rarity: Rarity::Uncommon,
            min_depth: 20,
            strategy: "richest_n",
            victim_count: 2,
            penalty_jc: 6,
            payout: 6,
        });
    }

    #[test]
    fn turf_war() {
        assert_encounter(Expected {
            id: "turf_war",
            rarity: Rarity::Uncommon,
            min_depth: 35,
            strategy: "active_diggers",
            victim_count: 3,
            penalty_jc: 6,
            payout: 8,
        });
    }

    #[test]
    fn smoke_ambush() {
        assert_encounter(Expected {
            id: "smoke_ambush",
            rarity: Rarity::Rare,
            min_depth: 60,
            strategy: "active_diggers",
            victim_count: 3,
            penalty_jc: 7,
            payout: 10,
        });
    }

    #[test]
    fn the_tear() {
        assert_encounter(Expected {
            id: "the_tear",
            rarity: Rarity::Rare,
            min_depth: 90,
            strategy: "random_active",
            victim_count: 3,
            penalty_jc: 8,
            payout: 10,
        });
    }

    #[test]
    fn the_deep_hunter() {
        assert_encounter(Expected {
            id: "the_deep_hunter",
            rarity: Rarity::Rare,
            min_depth: 110,
            strategy: "deepest_n",
            victim_count: 2,
            penalty_jc: 12,
            payout: 12,
        });
    }
}

#[test]
fn artifact_catalog_entries_carry_lore_and_effects_for_every_authored_artifact() {
    let entries = artifact_catalog_entries();
    let authored = artifact_catalog();
    assert_eq!(
        entries
            .iter()
            .map(|entry| (entry.id.as_str(), entry.name.as_str(), entry.is_relic))
            .collect::<Vec<_>>(),
        authored
            .iter()
            .map(|artifact| (artifact.id, artifact.name, artifact.is_relic))
            .collect::<Vec<_>>()
    );
    for entry in entries {
        assert!(!entry.lore_text.is_empty(), "{}", entry.id);
        assert_eq!(
            entry
                .effect
                .as_deref()
                .is_some_and(|effect| !effect.is_empty()),
            entry.is_relic,
            "{}",
            entry.id
        );
    }
    assert!(std::ptr::eq(entries, artifact_catalog_entries()));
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
