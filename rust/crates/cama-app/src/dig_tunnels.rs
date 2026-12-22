//! Prestige-run policy catalogs.
//!
//! Transport- and storage-independent prestige perks, Reading the Stone
//! hints, ascension, mutation, and corruption policy, and the prestige relic
//! descriptor. The live prestige and abandon flows persist through the Dig
//! runtime services.

use std::collections::BTreeMap;

pub type DiscordId = i64;
pub type GuildId = i64;

pub const MAX_PRESTIGE: i32 = 20;
pub const PRESTIGE_PERK_STACK_CAP: usize = 5;
pub const PRESTIGE_GROSS_JC: i64 = 1_000;

pub const PRESTIGE_PERKS: [&str; 12] = [
    "advance_boost",
    "cave_in_resistance",
    "loot_multiplier",
    "mixed_bonus",
    "deep_sight",
    "veteran_miner",
    "tunnel_mastery",
    "dark_adaptation",
    "the_endless",
    "patient_step",
    "steady_hands",
    "reading_the_stone",
];

/// Limit picks to stacks that have an additional mechanical effect.
#[must_use]
pub fn prestige_perk_stack_cap(perk: &str) -> usize {
    match perk {
        "dark_adaptation" | "reading_the_stone" => 1,
        "deep_sight" | "steady_hands" => 4,
        _ if PRESTIGE_PERKS.contains(&perk) => PRESTIGE_PERK_STACK_CAP,
        _ => 0,
    }
}

const ADVANCE_BOOST_PERK_EFFECTS: &[(&str, f64)] = &[("advance_min_bonus", 1.0)];
const CAVE_IN_RESISTANCE_PERK_EFFECTS: &[(&str, f64)] = &[("cave_in_reduction", 0.05)];
const LOOT_MULTIPLIER_PERK_EFFECTS: &[(&str, f64)] = &[("jc_bonus", 1.0)];
const MIXED_BONUS_PERK_EFFECTS: &[(&str, f64)] = &[
    ("advance_min_bonus", 0.5),
    ("cave_in_reduction", 0.02),
    ("jc_bonus", 0.5),
];
const DEEP_SIGHT_PERK_EFFECTS: &[(&str, f64)] = &[("luminosity_drain_reduction", 0.25)];
const VETERAN_MINER_PERK_EFFECTS: &[(&str, f64)] = &[("risky_success_bonus", 0.05)];
const TUNNEL_MASTERY_PERK_EFFECTS: &[(&str, f64)] = &[("expedition_reward_bonus", 0.50)];
const DARK_ADAPTATION_PERK_EFFECTS: &[(&str, f64)] = &[("dim_cave_in_immunity", 1.0)];
const THE_ENDLESS_PERK_EFFECTS: &[(&str, f64)] = &[("hollow_advance_bonus", 1.0)];
const PATIENT_STEP_PERK_EFFECTS: &[(&str, f64)] = &[("streak_bonus_multiplier", 0.5)];
const STEADY_HANDS_PERK_EFFECTS: &[(&str, f64)] = &[("cave_in_loss_reduction", 0.25)];
const READING_THE_STONE_PERK_EFFECTS: &[(&str, f64)] = &[("event_choice_reveal", 1.0)];

/// Canonical per-pick effects for a prestige perk.
///
/// Unknown persisted IDs deliberately contribute no effects, matching the
/// Python lookup through `PRESTIGE_PERK_VALUES.get(perk, {})`.
#[must_use]
pub fn prestige_perk_effects(perk: &str) -> &'static [(&'static str, f64)] {
    match perk {
        "advance_boost" => ADVANCE_BOOST_PERK_EFFECTS,
        "cave_in_resistance" => CAVE_IN_RESISTANCE_PERK_EFFECTS,
        "loot_multiplier" => LOOT_MULTIPLIER_PERK_EFFECTS,
        "mixed_bonus" => MIXED_BONUS_PERK_EFFECTS,
        "deep_sight" => DEEP_SIGHT_PERK_EFFECTS,
        "veteran_miner" => VETERAN_MINER_PERK_EFFECTS,
        "tunnel_mastery" => TUNNEL_MASTERY_PERK_EFFECTS,
        "dark_adaptation" => DARK_ADAPTATION_PERK_EFFECTS,
        "the_endless" => THE_ENDLESS_PERK_EFFECTS,
        "patient_step" => PATIENT_STEP_PERK_EFFECTS,
        "steady_hands" => STEADY_HANDS_PERK_EFFECTS,
        "reading_the_stone" => READING_THE_STONE_PERK_EFFECTS,
        _ => &[],
    }
}

/// Sum perk stacks additively within their useful caps, including legacy saves.
#[must_use]
pub fn aggregate_prestige_perk_effects(perks: &[String]) -> BTreeMap<&'static str, f64> {
    let mut effects = BTreeMap::new();
    let mut counts = BTreeMap::new();
    for perk in perks {
        let count = counts.entry(perk.as_str()).or_insert(0);
        if *count >= prestige_perk_stack_cap(perk) {
            continue;
        }
        *count += 1;
        for &(key, value) in prestige_perk_effects(perk) {
            *effects.entry(key).or_insert(0.0) += value;
        }
    }
    effects
}

/// Project a non-negative fractional flat perk bonus with Python's
/// `int(value + 0.5)` rule.
#[must_use]
pub fn round_prestige_perk_bonus_half_up(value: f64) -> i64 {
    (value.max(0.0) + 0.5) as i64
}

#[cfg(test)]
pub const PRESTIGE_CROWNS: [&str; 21] = [
    "", "⛏️", "💎", "👑", "💠", "⭐", "🔱", "♾️", "🔥", "🌌", "🖤", "🖤", "🖤", "🖤", "🖤", "🖤",
    "🖤", "🖤", "🖤", "🖤", "🖤",
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EffectValue {
    Number(f64),
    Bool(bool),
}

impl EffectValue {
    #[must_use]
    pub const fn number(self) -> Option<f64> {
        match self {
            Self::Number(value) => Some(value),
            Self::Bool(_) => None,
        }
    }

    #[must_use]
    pub const fn boolean(self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(value),
            Self::Number(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectSpec {
    pub key: &'static str,
    pub value: EffectValue,
}

const fn number(key: &'static str, value: f64) -> EffectSpec {
    EffectSpec {
        key,
        value: EffectValue::Number(value),
    }
}

const fn boolean(key: &'static str, value: bool) -> EffectSpec {
    EffectSpec {
        key,
        value: EffectValue::Bool(value),
    }
}

const ASCENSION_1: &[EffectSpec] = &[number("jc_multiplier", 0.18)];
const ASCENSION_2: &[EffectSpec] = &[
    number("cave_in_bonus", 0.03),
    number("event_chance_multiplier", 0.20),
    number("jc_layer_penalty", 0.03),
];
const ASCENSION_3: &[EffectSpec] = &[
    number("luminosity_drain_multiplier", 0.25),
    number("rare_event_multiplier", 0.50),
    number("jc_layer_penalty", 0.02),
];
const ASCENSION_4: &[EffectSpec] = &[
    number("boss_payout_multiplier", 0.50),
    number("jc_layer_penalty", 0.05),
];
const ASCENSION_5: &[EffectSpec] = &[
    number("decay_multiplier", 0.50),
    number("milestone_multiplier", 0.50),
    number("jc_layer_penalty", 0.07),
];
const ASCENSION_6: &[EffectSpec] = &[
    boolean("corruption", true),
    number("artifact_multiplier", 2.0),
    number("jc_layer_penalty", 0.05),
];
const ASCENSION_7: &[EffectSpec] = &[
    boolean("event_chain", true),
    number("chain_jc_multiplier", 1.5),
];
const ASCENSION_8: &[EffectSpec] = &[boolean("mutations", true)];
const ASCENSION_9: &[EffectSpec] = &[
    number("cruel_safe_fail", 0.10),
    number("legendary_event_multiplier", 3.0),
];
const ASCENSION_10: &[EffectSpec] = &[
    number("paid_dig_cost_multiplier", 0.50),
    number("score_multiplier", 2.0),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AscensionModifier {
    pub level: i32,
    pub name: &'static str,
    pub effects: &'static [EffectSpec],
}

pub const ASCENSION_MODIFIERS: [AscensionModifier; 10] = [
    AscensionModifier {
        level: 1,
        name: "Dense Stone",
        effects: ASCENSION_1,
    },
    AscensionModifier {
        level: 2,
        name: "Unstable Ground",
        effects: ASCENSION_2,
    },
    AscensionModifier {
        level: 3,
        name: "Hungry Darkness",
        effects: ASCENSION_3,
    },
    AscensionModifier {
        level: 4,
        name: "Boss Rage",
        effects: ASCENSION_4,
    },
    AscensionModifier {
        level: 5,
        name: "Erosion",
        effects: ASCENSION_5,
    },
    AscensionModifier {
        level: 6,
        name: "Corruption",
        effects: ASCENSION_6,
    },
    AscensionModifier {
        level: 7,
        name: "Event Chains",
        effects: ASCENSION_7,
    },
    AscensionModifier {
        level: 8,
        name: "Mutations",
        effects: ASCENSION_8,
    },
    AscensionModifier {
        level: 9,
        name: "Cruel Echoes",
        effects: ASCENSION_9,
    },
    AscensionModifier {
        level: 10,
        name: "The Endless",
        effects: ASCENSION_10,
    },
];

#[must_use]
pub fn ascension_effects(prestige_level: i32) -> BTreeMap<&'static str, EffectValue> {
    let mut combined = BTreeMap::new();
    for modifier in ASCENSION_MODIFIERS
        .iter()
        .filter(|modifier| modifier.level <= prestige_level)
    {
        combine_effects(&mut combined, modifier.effects);
    }
    combined
}

fn combine_effects(combined: &mut BTreeMap<&'static str, EffectValue>, effects: &[EffectSpec]) {
    for effect in effects {
        match effect.value {
            EffectValue::Bool(value) => {
                combined.insert(effect.key, EffectValue::Bool(value));
            }
            EffectValue::Number(value) => {
                let current = combined
                    .get(effect.key)
                    .and_then(|effect| effect.number())
                    .unwrap_or(0.0);
                combined.insert(effect.key, EffectValue::Number(current + value));
            }
        }
    }
}

const CAVE_IN_LOOT: &[EffectSpec] = &[
    number("cave_in_loot_chance", 0.30),
    number("cave_in_loot_min", 1.0),
    number("cave_in_loot_max", 3.0),
];
const DARK_SIGHT: &[EffectSpec] = &[boolean("ignore_luminosity_cave_in", true)];
const THICK_SKIN: &[EffectSpec] = &[boolean("daily_cave_in_shield", true)];
const TREASURE_SENSE: &[EffectSpec] = &[number("artifact_chance_bonus", 0.25)];
const EVENT_MAGNET: &[EffectSpec] = &[number("event_chance_bonus", 0.30)];
const SECOND_WIND: &[EffectSpec] = &[number("post_cave_in_advance", 3.0)];
const BRITTLE_WALLS: &[EffectSpec] = &[number("cave_in_loss_bonus", 2.0)];
const HEAVY_AIR: &[EffectSpec] = &[number("advance_max_penalty", 1.0)];
const JINXED: &[EffectSpec] = &[number("zero_jc_chance", 0.05)];
const PARANOIA: &[EffectSpec] = &[number("sabotage_damage_bonus", 0.25)];
const RESTLESS: &[EffectSpec] = &[number("cooldown_bonus_seconds", 3_600.0)];
const FRAGILE: &[EffectSpec] = &[number("injury_duration_bonus", 1.0)];

#[derive(Clone, Copy, Debug)]
pub struct MutationDefinition {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub positive: bool,
    pub effects: &'static [EffectSpec],
}

impl PartialEq for MutationDefinition {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for MutationDefinition {}

pub const MUTATIONS: [MutationDefinition; 12] = [
    MutationDefinition {
        id: "cave_in_loot",
        name: "Lucky Rubble",
        description: "Cave-ins have 30% chance to drop 1-3 JC",
        positive: true,
        effects: CAVE_IN_LOOT,
    },
    MutationDefinition {
        id: "dark_sight",
        name: "Dark Sight",
        description: "No luminosity penalty to cave-in chance",
        positive: true,
        effects: DARK_SIGHT,
    },
    MutationDefinition {
        id: "thick_skin",
        name: "Thick Skin",
        description: "First cave-in each day is prevented",
        positive: true,
        effects: THICK_SKIN,
    },
    MutationDefinition {
        id: "treasure_sense",
        name: "Treasure Sense",
        description: "+25% artifact find chance",
        positive: true,
        effects: TREASURE_SENSE,
    },
    MutationDefinition {
        id: "event_magnet",
        name: "Event Magnet",
        description: "+30% event encounter rate",
        positive: true,
        effects: EVENT_MAGNET,
    },
    MutationDefinition {
        id: "second_wind",
        name: "Second Wind",
        description: "After cave-in, next dig gets +3 advance",
        positive: true,
        effects: SECOND_WIND,
    },
    MutationDefinition {
        id: "brittle_walls",
        name: "Brittle Walls",
        description: "Cave-in block loss +2",
        positive: false,
        effects: BRITTLE_WALLS,
    },
    MutationDefinition {
        id: "heavy_air",
        name: "Heavy Air",
        description: "Advance max -1",
        positive: false,
        effects: HEAVY_AIR,
    },
    MutationDefinition {
        id: "jinxed",
        name: "Jinxed",
        description: "5% chance any dig yields 0 JC",
        positive: false,
        effects: JINXED,
    },
    MutationDefinition {
        id: "paranoia",
        name: "Paranoia",
        description: "Sabotage damage +25%",
        positive: false,
        effects: PARANOIA,
    },
    MutationDefinition {
        id: "restless",
        name: "Restless",
        description: "Free dig cooldown +1 hour",
        positive: false,
        effects: RESTLESS,
    },
    MutationDefinition {
        id: "fragile",
        name: "Fragile",
        description: "Injuries last 1 extra dig",
        positive: false,
        effects: FRAGILE,
    },
];

#[must_use]
pub fn mutation_by_id(id: &str) -> Option<MutationDefinition> {
    MUTATIONS.iter().find(|mutation| mutation.id == id).copied()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MutationRoll {
    pub forced: MutationDefinition,
    pub choices: Vec<MutationDefinition>,
}

#[must_use]
pub fn prestige_mutation_seed(
    discord_id: DiscordId,
    guild_id: GuildId,
    target_level: i32,
) -> String {
    format!("prestige-mutations:{guild_id}:{discord_id}:{target_level}")
}

pub trait EntropyPort {
    fn next_u64(&mut self) -> u64;

    fn unit_interval(&mut self) -> f64 {
        const SCALE: f64 = (1_u64 << 53) as f64;
        (self.next_u64() >> 11) as f64 / SCALE
    }

    fn index(&mut self, upper_exclusive: usize) -> usize {
        assert!(upper_exclusive > 0, "entropy index bound must be positive");
        self.next_u64() as usize % upper_exclusive
    }
}

#[must_use]
pub fn mutation_effects(mutations: &[MutationDefinition]) -> BTreeMap<&'static str, EffectValue> {
    let mut combined = BTreeMap::new();
    for mutation in mutations {
        combine_effects(&mut combined, mutation.effects);
    }
    combined
}

/// Compatibility parser for the existing SQLite JSON column.
///
/// The live adapter will use a full JSON codec. This bounded helper extracts
/// catalog-backed `id` strings only, rejects non-array input, and never creates
/// unknown mutations.
#[must_use]
pub fn mutations_from_json(raw: Option<&str>) -> Vec<MutationDefinition> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Vec::new();
    };
    if !(raw.starts_with('[') && raw.ends_with(']')) {
        return Vec::new();
    }
    raw.split("\"id\"")
        .skip(1)
        .filter_map(|suffix| {
            let value = suffix.split_once(':')?.1.trim_start();
            let value = value.strip_prefix('"')?;
            let id = value.split_once('"')?.0;
            mutation_by_id(id)
        })
        .collect()
}

const CORRUPT_JC: &[EffectSpec] = &[number("jc_penalty", 1.0)];
const CORRUPT_CAVE_IN: &[EffectSpec] = &[number("cave_in_bonus", 0.03)];
const CORRUPT_ADVANCE: &[EffectSpec] = &[number("advance_penalty", 1.0)];
const CORRUPT_LUMINOSITY: &[EffectSpec] = &[number("luminosity_drain", 5.0)];
const CORRUPT_NO_ARTIFACT: &[EffectSpec] = &[boolean("skip_artifact", true)];
const CORRUPT_RISKY: &[EffectSpec] = &[number("risky_penalty", 0.05)];
const CORRUPT_DOUBLE_HALF: &[EffectSpec] = &[boolean("double_half_jc", true)];
const CORRUPT_OMINOUS: &[EffectSpec] = &[boolean("ominous_name", true)];
const CORRUPT_FIXED: &[EffectSpec] = &[number("fixed_jc", 1.0)];
const CORRUPT_ECHO: &[EffectSpec] = &[boolean("min_advance_roll", true)];

#[derive(Clone, Copy, Debug)]
pub struct CorruptionDefinition {
    pub id: &'static str,
    pub description: &'static str,
    pub effects: &'static [EffectSpec],
}

impl PartialEq for CorruptionDefinition {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for CorruptionDefinition {}

const CORRUPTION_BAD: [CorruptionDefinition; 6] = [
    CorruptionDefinition {
        id: "corrupt_jc",
        description: "-1 JC this dig",
        effects: CORRUPT_JC,
    },
    CorruptionDefinition {
        id: "corrupt_cave_in",
        description: "+3% cave-in this dig",
        effects: CORRUPT_CAVE_IN,
    },
    CorruptionDefinition {
        id: "corrupt_advance",
        description: "-1 advance this dig",
        effects: CORRUPT_ADVANCE,
    },
    CorruptionDefinition {
        id: "corrupt_luminosity",
        description: "-5 extra luminosity drain",
        effects: CORRUPT_LUMINOSITY,
    },
    CorruptionDefinition {
        id: "corrupt_no_artifact",
        description: "No artifact roll this dig",
        effects: CORRUPT_NO_ARTIFACT,
    },
    CorruptionDefinition {
        id: "corrupt_risky",
        description: "Risky event success -5%",
        effects: CORRUPT_RISKY,
    },
];

const CORRUPTION_WEIRD: [CorruptionDefinition; 4] = [
    CorruptionDefinition {
        id: "corrupt_double_half",
        description: "JC doubled then halved (net loss on odd)",
        effects: CORRUPT_DOUBLE_HALF,
    },
    CorruptionDefinition {
        id: "corrupt_ominous_name",
        description: "Tunnel name temporarily changes to something ominous",
        effects: CORRUPT_OMINOUS,
    },
    CorruptionDefinition {
        id: "corrupt_fixed_jc",
        description: "You find exactly 1 JC. Always 1. No more, no less.",
        effects: CORRUPT_FIXED,
    },
    CorruptionDefinition {
        id: "corrupt_echo",
        description: "Your pickaxe swings echo twice. Advance is rolled twice, take the lower.",
        effects: CORRUPT_ECHO,
    },
];

#[must_use]
pub fn roll_corruption(
    prestige_level: i32,
    entropy: &mut impl EntropyPort,
) -> Option<CorruptionDefinition> {
    if prestige_level < 6 {
        return None;
    }
    let pool: &[CorruptionDefinition] = if entropy.unit_interval() < 0.80 {
        &CORRUPTION_BAD
    } else {
        &CORRUPTION_WEIRD
    };
    Some(pool[entropy.index(pool.len())])
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelicRarity {
    Rare,
    Legendary,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RelicGrant {
    pub id: &'static str,
    pub name: &'static str,
    pub rarity: RelicRarity,
}

#[cfg(test)]
#[path = "dig_tunnels/tests.rs"]
mod tests;
