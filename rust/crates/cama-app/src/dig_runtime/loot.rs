//! The first rolls of a dig: queued items, the cave-in, the advance and the
//! event gate.

use super::*;
use crate::dig_loot::{
    GRAPPLING_HOOK_USES, HARD_HAT_USES, REINFORCEMENT_SECONDS, VOID_BAIT_DIGS, is_dig_consumable,
};

/// What routes, weather, gear, perks and injuries contribute to the rolls.
#[derive(Clone, Copy, Debug)]
pub(super) struct LootModifiers {
    pub(super) cave_in: CaveInChanceRequest,
    pub(super) advance_min: i64,
    pub(super) advance_max: i64,
    pub(super) advance_bonus: i64,
    pub(super) halve_advance: bool,
}

#[derive(Debug)]
pub(super) struct LootRolls {
    pub(super) advance: i64,
    pub(super) cave_in: bool,
    /// A Hard Hat charge stopped the cave-in roll.
    pub(super) hard_hat_absorbed: bool,
    /// Compared with the event chance once the final depth is known. A cave-in
    /// draws none.
    pub(super) event_roll: Option<f64>,
    pub(super) items_used: Vec<&'static str>,
    pub(super) consumed_item_ids: Vec<i64>,
}

/// Spend the queued dig items and make the first rolls of a dig.
///
/// `staged` keeps its depth and luminosity: the caller settles both once boss
/// gates, pets and drains are known.
pub(super) fn roll_loot(
    staged: &mut DigRuntimeSnapshot,
    modifiers: &LootModifiers,
    now: i64,
    entropy: &mut impl LootEntropy,
) -> LootRolls {
    let tunnel = staged
        .tunnel
        .as_mut()
        .expect("admitted Dig requires a tunnel");
    let mut items_used = Vec::new();
    let mut consumed_item_ids = Vec::new();
    let mut item_blocks = 0;
    staged.inventory.retain(|item| {
        let Some(definition) = consumable(&item.item_type)
            .filter(|definition| item.queued && is_dig_consumable(definition.id))
        else {
            return true;
        };
        items_used.push(definition.id);
        consumed_item_ids.push(item.id);
        item_blocks += definition.bonus_blocks;
        match definition.id {
            "hard_hat" => tunnel.hard_hat_charges += HARD_HAT_USES,
            "reinforcement" => tunnel.reinforced_until = now + REINFORCEMENT_SECONDS,
            "grappling_hook" => tunnel.grappling_hook_charges += GRAPPLING_HOOK_USES,
            "void_bait" => tunnel.void_bait_digs += VOID_BAIT_DIGS,
            "sonar_pulse" => tunnel.sonar_skip_pending = true,
            // Dynamite and depth charges only add blocks. The caller already
            // counted a lantern in the cave-in chance and a torch in the light.
            _ => {}
        }
        false
    });

    let hard_hat_absorbed = tunnel.hard_hat_charges > 0;
    let cave_in = if hard_hat_absorbed {
        // The hat replaces the roll, so nothing is drawn.
        tunnel.hard_hat_charges -= 1;
        false
    } else {
        entropy.unit() < modifiers.cave_in.resolve()
    };

    let minimum = modifiers.advance_min.max(0);
    let rolled = entropy.advance(minimum, modifiers.advance_max.max(minimum));
    let rolled = if modifiers.halve_advance {
        rolled / 2
    } else {
        rolled
    };
    let advance = if cave_in {
        0
    } else {
        (rolled.max(1) + modifiers.advance_bonus).max(1) + item_blocks
    };

    let event_roll = (!cave_in).then(|| {
        tunnel.void_bait_digs = (tunnel.void_bait_digs - 1).max(0);
        entropy.unit()
    });

    LootRolls {
        advance,
        cave_in,
        hard_hat_absorbed,
        event_roll,
        items_used,
        consumed_item_ids,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dig_loot::ScriptedLootEntropy;

    const NOW: i64 = 1_003_601;

    fn staged(queued: &[&str]) -> DigRuntimeSnapshot {
        DigRuntimeSnapshot {
            registered: true,
            balance: 0,
            tunnel: Some(DigRuntimeTunnel::new(1, 1, "Test Tunnel")),
            inventory: (1_i64..)
                .zip(queued)
                .map(|(id, item_type)| DigRuntimeInventoryItem {
                    id,
                    item_type: (*item_type).to_owned(),
                    queued: true,
                })
                .collect(),
            artifacts: Vec::new(),
            gear: Vec::new(),
            weather: Vec::new(),
        }
    }

    /// A 10% cave-in chance and one to four blocks.
    fn modifiers() -> LootModifiers {
        LootModifiers {
            cave_in: CaveInChanceRequest {
                base_layer: 0.10,
                ..CaveInChanceRequest::default()
            },
            advance_min: 1,
            advance_max: 4,
            advance_bonus: 0,
            halve_advance: false,
        }
    }

    fn tunnel(snapshot: &DigRuntimeSnapshot) -> &DigRuntimeTunnel {
        snapshot.tunnel.as_ref().expect("staged tunnel")
    }

    #[test]
    fn blasting_blocks_are_added_after_an_injury_halves_the_roll() {
        for (item, blocks) in [("dynamite", 5), ("depth_charge", 10)] {
            for (halve_advance, expected) in [(false, 4 + blocks), (true, 2 + blocks)] {
                let mut snapshot = staged(&[item]);
                let rolls = roll_loot(
                    &mut snapshot,
                    &LootModifiers {
                        halve_advance,
                        ..modifiers()
                    },
                    NOW,
                    &mut ScriptedLootEntropy::new([0.99, 0.99], [4]),
                );
                assert_eq!(rolls.advance, expected, "{item}");
                assert_eq!(rolls.items_used, [item]);
                assert_eq!(rolls.consumed_item_ids, [1]);
                assert!(snapshot.inventory.is_empty());
            }
        }
    }

    #[test]
    fn a_hard_hat_charge_replaces_the_cave_in_draw() {
        let mut snapshot = staged(&["hard_hat"]);
        let rolls = roll_loot(
            &mut snapshot,
            &modifiers(),
            NOW,
            &mut ScriptedLootEntropy::new([0.42], [1]),
        );
        assert!(rolls.hard_hat_absorbed && !rolls.cave_in);
        assert_eq!(tunnel(&snapshot).hard_hat_charges, HARD_HAT_USES - 1);
        assert_eq!(
            rolls.event_roll,
            Some(0.42),
            "the first draw is the event gate"
        );
    }

    #[test]
    fn a_cave_in_stops_the_dig_before_the_event_gate() {
        let mut snapshot = staged(&["void_bait"]);
        let rolls = roll_loot(
            &mut snapshot,
            &modifiers(),
            NOW,
            &mut ScriptedLootEntropy::new([0.05, 0.42], [4]),
        );
        assert!(rolls.cave_in);
        assert_eq!(rolls.advance, 0);
        assert_eq!(rolls.event_roll, None);
        assert_eq!(tunnel(&snapshot).void_bait_digs, VOID_BAIT_DIGS);
    }

    #[test]
    fn queued_supplies_prime_the_tunnel_and_the_rest_stays_packed() {
        let mut snapshot = staged(&[
            "reinforcement",
            "grappling_hook",
            "void_bait",
            "sonar_pulse",
            "rescue_line",
            "streak_charm",
        ]);
        snapshot.inventory.push(DigRuntimeInventoryItem {
            id: 7,
            item_type: "dynamite".to_owned(),
            queued: false,
        });
        let rolls = roll_loot(
            &mut snapshot,
            &modifiers(),
            NOW,
            &mut ScriptedLootEntropy::new([0.99, 0.99], [1]),
        );
        assert_eq!(rolls.consumed_item_ids, [1, 2, 3, 4]);
        assert_eq!(
            snapshot
                .inventory
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            [5, 6, 7]
        );
        let tunnel = tunnel(&snapshot);
        assert_eq!(tunnel.reinforced_until, NOW + REINFORCEMENT_SECONDS);
        assert_eq!(tunnel.grappling_hook_charges, GRAPPLING_HOOK_USES);
        assert_eq!(tunnel.void_bait_digs, VOID_BAIT_DIGS - 1);
        assert!(tunnel.sonar_skip_pending);
    }
}
