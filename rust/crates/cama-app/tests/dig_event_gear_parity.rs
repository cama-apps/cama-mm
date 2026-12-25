//! Exact public gear-registry, schema, and hydration counterparts.

use cama_domain::dig_gear::{GearLoadout, GearPiece, GearSlot};

const ACTOR: i64 = 101;
const GUILD: i64 = 7;

fn unique_piece(item_id: &str, slot: GearSlot, durability: i32) -> GearPiece {
    GearPiece {
        id: 41,
        discord_id: ACTOR,
        guild_id: GUILD,
        slot,
        tier: 3,
        durability,
        equipped: true,
        acquired_at: 1,
        source: "event:test".to_owned(),
        item_id: Some(item_id.to_owned()),
    }
}

#[test]
fn dig_event_gear_unknown_unique_item_fails_closed_during_hydration() {
    let piece = unique_piece("not_registered", GearSlot::Armor, 14);
    assert_eq!(piece.name(), None);
    assert_eq!(piece.effect_summary(), None);
    let loadout = GearLoadout {
        armor: Some(piece),
        ..GearLoadout::default()
    };
    assert_eq!(loadout.combat_modifiers(), Default::default());
}
