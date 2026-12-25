//! Dig consumables, cave-in odds, artifacts and the authored event and quest catalogue.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use cama_domain::dig_gear::unique_gear;
use cama_domain::economy_scaling::{scale_deflationary_minigame_jc_delta, scale_minigame_jc_delta};
use serde::{Deserialize, Serialize};

use crate::dig_service::layer_at;
use crate::dig_tunnels::EntropyPort;

pub const MAX_INVENTORY_SLOTS: usize = 8;
pub const HARD_HAT_USES: i64 = 3;
pub const GRAPPLING_HOOK_USES: i64 = 5;
pub const REINFORCEMENT_SECONDS: i64 = 48 * 3_600;
pub const VOID_BAIT_DIGS: i64 = 3;
pub const RARITY_WEIGHTS: [(Rarity, u64); 4] = [
    (Rarity::Common, 70),
    (Rarity::Uncommon, 20),
    (Rarity::Rare, 15),
    (Rarity::Legendary, 10),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConsumableDef {
    pub id: &'static str,
    pub name: &'static str,
    pub cost: i64,
    pub bonus_blocks: i64,
}

pub const CONSUMABLES: [ConsumableDef; 13] = [
    ConsumableDef {
        id: "dynamite",
        name: "Dynamite",
        cost: 5,
        bonus_blocks: 5,
    },
    ConsumableDef {
        id: "hard_hat",
        name: "Hard Hat",
        cost: 8,
        bonus_blocks: 0,
    },
    ConsumableDef {
        id: "lantern",
        name: "Lantern",
        cost: 4,
        bonus_blocks: 0,
    },
    ConsumableDef {
        id: "reinforcement",
        name: "Reinforcement",
        cost: 6,
        bonus_blocks: 0,
    },
    ConsumableDef {
        id: "torch",
        name: "Torch",
        cost: 6,
        bonus_blocks: 0,
    },
    ConsumableDef {
        id: "grappling_hook",
        name: "Grappling Hook",
        cost: 10,
        bonus_blocks: 0,
    },
    ConsumableDef {
        id: "sonar_pulse",
        name: "Sonar Pulse",
        cost: 8,
        bonus_blocks: 0,
    },
    ConsumableDef {
        id: "depth_charge",
        name: "Depth Charge",
        cost: 15,
        bonus_blocks: 10,
    },
    ConsumableDef {
        id: "void_bait",
        name: "Void Bait",
        cost: 20,
        bonus_blocks: 0,
    },
    ConsumableDef {
        id: "streak_charm",
        name: "Streak Charm",
        cost: 15,
        bonus_blocks: 0,
    },
    ConsumableDef {
        id: "tempered_whetstone",
        name: "Tempered Whetstone",
        cost: 60,
        bonus_blocks: 0,
    },
    ConsumableDef {
        id: "warding_salts",
        name: "Warding Salts",
        cost: 50,
        bonus_blocks: 0,
    },
    ConsumableDef {
        id: "rescue_line",
        name: "Rescue Line",
        cost: 40,
        bonus_blocks: 0,
    },
];

#[must_use]
pub fn consumable(item_id: &str) -> Option<&'static ConsumableDef> {
    CONSUMABLES.iter().find(|item| item.id == item_id)
}

/// Whether a dig spends this item once queued. Boss prep waits for a fight and
/// a streak charm for a missed day.
#[must_use]
pub fn is_dig_consumable(item_id: &str) -> bool {
    matches!(
        item_id,
        "dynamite"
            | "hard_hat"
            | "lantern"
            | "torch"
            | "grappling_hook"
            | "depth_charge"
            | "reinforcement"
            | "sonar_pulse"
            | "void_bait"
    )
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Rarity {
    Common,
    Uncommon,
    Rare,
    Legendary,
}

impl Rarity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Common => "common",
            Self::Uncommon => "uncommon",
            Self::Rare => "rare",
            Self::Legendary => "legendary",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "uncommon" => Self::Uncommon,
            "rare" => Self::Rare,
            "legendary" => Self::Legendary,
            _ => Self::Common,
        }
    }

    #[must_use]
    pub fn weight(self) -> u64 {
        RARITY_WEIGHTS
            .iter()
            .find_map(|(rarity, weight)| (*rarity == self).then_some(*weight))
            .expect("every rarity has a weight")
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum EventComplexity {
    Simple,
    Choice,
    Complex,
    Boon,
    /// Choices are answers. A correct answer unlocks the authored follow-up.
    Puzzle,
}

impl EventComplexity {
    fn parse(value: &str) -> Self {
        match value {
            "simple" => Self::Simple,
            "complex" => Self::Complex,
            "boon" => Self::Boon,
            "puzzle" => Self::Puzzle,
            _ => Self::Choice,
        }
    }
}

/// One authored event, parsed from the checked-in catalogue.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct CanonicalEventDef {
    pub id: String,
    pub name: String,
    #[serde(rename = "description")]
    pub descriptions: Vec<String>,
    pub min_depth: Option<i64>,
    pub max_depth: Option<i64>,
    pub layer: Option<String>,
    #[serde(deserialize_with = "deserialize_rarity")]
    pub rarity: Rarity,
    #[serde(deserialize_with = "deserialize_event_complexity")]
    pub complexity: EventComplexity,
    pub safe_option: Option<CanonicalEventChoice>,
    pub risky_option: Option<CanonicalEventChoice>,
    pub desperate_option: Option<CanonicalEventChoice>,
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    pub steps: Vec<CanonicalEventStep>,
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    pub boon_options: Vec<CanonicalTempBuff>,
    pub buff_on_success: Option<CanonicalTempBuff>,
    pub requires_dark: bool,
    pub social: bool,
    pub ascii_art: Option<String>,
    pub splash: Option<CanonicalSplash>,
    pub guild_modifier_on_success: Option<serde_json::Value>,
    pub min_prestige: i64,
    pub next_event_id: Option<String>,
    pub chain_only: bool,
    pub quest_id: Option<String>,
    pub quest_step: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CanonicalEventStep {
    #[serde(rename = "description")]
    pub descriptions: Vec<String>,
    #[serde(default)]
    pub choices: Vec<CanonicalEventChoice>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CanonicalEventChoice {
    pub label: String,
    pub success: CanonicalEventOutcome,
    pub failure: Option<CanonicalEventOutcome>,
    pub success_chance: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CanonicalEventOutcome {
    pub description: String,
    pub advance: i64,
    pub jc: i64,
    pub cave_in: bool,
    pub streak_loss: i64,
    pub curse: Option<CanonicalTempCurse>,
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    pub gear_reward_pool: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    pub consumable_reward_pool: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    pub artifact_reward_pool: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CanonicalTempBuff {
    pub id: String,
    pub name: String,
    pub duration_digs: i64,
    pub effect: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CanonicalTempCurse {
    pub id: String,
    pub name: String,
    pub duration_digs: i64,
    pub effect: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CanonicalSplash {
    pub strategy: String,
    pub victim_count: usize,
    pub penalty_jc: i64,
    pub trigger: String,
    pub mode: String,
}

/// A reward selected from an authored outcome after ownership and capacity
/// filters have been applied.  The event catalog intentionally stores pools,
/// not a pre-selected item: Python makes this choice at resolution time.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum CanonicalReward {
    Gear(String),
    Consumable(String),
    Artifact(String),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CanonicalRewardSelection {
    pub reward: Option<CanonicalReward>,
    pub duplicate_gear_reward: bool,
    pub eligible_gear: Vec<String>,
    pub eligible_consumables: Vec<String>,
    pub eligible_artifacts: Vec<String>,
}

/// Conditional draws made after Python selects an authored event outcome.
/// The runtime consumes these in order without duplicating choice policy.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct CanonicalEventRandomPlan {
    pub jc_jitter: bool,
    pub advance_jitter: bool,
}

/// Presentation data for all four authored event UI modes.  Keeping the
/// complete description/step/boon payload here lets the application render a
/// simple, choice, complex, or boon event without a Python callback.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CanonicalEventPresentation {
    pub event_id: String,
    pub event_name: String,
    pub complexity: EventComplexity,
    pub descriptions: Vec<String>,
    pub steps: Vec<CanonicalEventStep>,
    pub boon_options: Vec<CanonicalTempBuff>,
    pub ascii_art: Option<String>,
    pub social: bool,
}

/// A deterministic, application-level event result.  Repository adapters
/// can apply the deltas in one transaction, while Discord adapters can render
/// the exact authored message and reward payload without reparsing Python.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CanonicalEventResolution {
    pub event_id: String,
    pub event_name: String,
    pub choice: String,
    pub complexity: EventComplexity,
    pub descriptions: Vec<String>,
    pub steps: Vec<CanonicalEventStep>,
    pub boon_options: Vec<CanonicalTempBuff>,
    pub ascii_art: Option<String>,
    pub social: bool,
    pub succeeded: bool,
    pub message: String,
    pub advance: i64,
    pub jc: i64,
    pub cave_in: bool,
    pub streak_loss: i64,
    pub streak_days_after: Option<i64>,
    pub curse: Option<CanonicalTempCurse>,
    /// Strengthened/extended curse payload written to the tunnel.  `curse`
    /// remains the authored payload used for the player-facing message.
    pub persisted_curse: Option<CanonicalTempCurse>,
    pub buff: Option<CanonicalTempBuff>,
    pub black_wax_seal_spent: bool,
    pub active_curse_remaining_after: Option<i64>,
    pub curse_cleared: bool,
    pub gear_reward_pool: Vec<String>,
    pub consumable_reward_pool: Vec<String>,
    pub artifact_reward_pool: Vec<String>,
    pub splash: Option<CanonicalSplash>,
    pub guild_modifier_on_success: Option<serde_json::Value>,
    pub quest_id: Option<String>,
    pub quest_step: Option<i64>,
    pub next_event_id: Option<String>,
    /// The actual follow-up selected by the generic chain policy.  The
    /// authored `next_event_id` remains exposed separately for UI/audit.
    pub chained_event_id: Option<String>,
    pub reward: Option<CanonicalReward>,
    pub duplicate_gear_reward: bool,
    pub splash_payout_ratio: Option<f64>,
    pub economy_gross_jc: i64,
    pub cruel_echoes: bool,
    pub boss_encounter: bool,
    pub random_plan: CanonicalEventRandomPlan,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct CanonicalQuestWire {
    quest_id: String,
    name: String,
    starter_prereq: CanonicalQuestPrerequisite,
    step_event_ids: Vec<String>,
    finale_kind: String,
    finale_payload: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct CanonicalQuestPrerequisite {
    pub min_depth: i64,
    pub min_prestige: i64,
    pub system_predicate: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CanonicalQuestFinale {
    JcPlusGuildModifier {
        personal_jc: i64,
        modifier_id: String,
        duration_seconds: i64,
        modifier_payload: serde_json::Value,
    },
    RelicGrant {
        relic_base: String,
        relic_suffix: String,
        stat_pool: Vec<String>,
        roll_count: usize,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct CanonicalQuestDef {
    pub quest_id: String,
    pub name: String,
    pub starter_prereq: CanonicalQuestPrerequisite,
    pub step_event_ids: Vec<String>,
    pub finale: CanonicalQuestFinale,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CanonicalQuestProgress {
    Noop,
    Activated {
        quest_id: String,
        next_step: i64,
    },
    Advanced {
        quest_id: String,
        next_step: i64,
    },
    Completed {
        quest_id: String,
        finale: CanonicalQuestFinale,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum CanonicalQuestFinaleOutcome {
    JcPlusGuildModifier {
        personal_jc: i64,
        modifier_id: String,
        duration_seconds: i64,
        modifier_payload: serde_json::Value,
    },
    RelicGrant {
        relic_name: String,
        artifact_id: String,
        relic_stat_ids: Vec<String>,
    },
}

#[cfg(test)]
/// Stable FNV-1a checksum used by the parity harness to ensure the checked-in
/// generated snapshot is regenerated whenever the Python catalog changes.
#[must_use]
pub fn canonical_event_snapshot_hash() -> u64 {
    CANONICAL_EVENT_JSON
        .bytes()
        .fold(0xcbf29ce484222325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        })
}

/// Resolve one authored event choice without touching persistence.  The
/// caller supplies the already-drawn success roll; all repository updates can
/// then be committed together with the returned deltas.
pub fn resolve_canonical_event(
    event_id: &str,
    choice: &str,
    success_roll: f64,
) -> Result<CanonicalEventResolution, String> {
    let event = canonical_event(event_id).ok_or_else(|| "Unknown event.".to_owned())?;
    if !success_roll.is_finite() || !(0.0..=1.0).contains(&success_roll) {
        return Err("Invalid event roll.".to_owned());
    }

    if let Some(index) = choice.strip_prefix("boon_") {
        let index = index
            .parse::<usize>()
            .map_err(|_| "Invalid boon selection.".to_owned())?;
        let Some(buff) = event.boon_options.get(index) else {
            return Err("Invalid boon selection.".to_owned());
        };
        return Ok(CanonicalEventResolution {
            event_id: event.id.clone(),
            event_name: event.name.clone(),
            choice: choice.to_owned(),
            complexity: event.complexity,
            descriptions: event.descriptions.clone(),
            steps: event.steps.clone(),
            boon_options: event.boon_options.clone(),
            ascii_art: event.ascii_art.clone(),
            social: event.social,
            succeeded: true,
            message: format!("You chose {}!", buff.name),
            advance: 0,
            jc: 0,
            cave_in: false,
            streak_loss: 0,
            streak_days_after: None,
            curse: None,
            persisted_curse: None,
            buff: Some(buff.clone()),
            black_wax_seal_spent: false,
            active_curse_remaining_after: None,
            curse_cleared: false,
            gear_reward_pool: Vec::new(),
            consumable_reward_pool: Vec::new(),
            artifact_reward_pool: Vec::new(),
            splash: None,
            guild_modifier_on_success: None,
            quest_id: None,
            quest_step: None,
            next_event_id: None,
            chained_event_id: None,
            reward: None,
            duplicate_gear_reward: false,
            splash_payout_ratio: None,
            economy_gross_jc: 0,
            cruel_echoes: false,
            boss_encounter: false,
            random_plan: CanonicalEventRandomPlan::default(),
        });
    }

    let option = match choice {
        "safe" => event.safe_option.as_ref(),
        "risky" => event.risky_option.as_ref(),
        "desperate" => event.desperate_option.as_ref(),
        _ => None,
    }
    .ok_or_else(|| format!("Invalid choice: {choice}"))?;
    let succeeded = if event.complexity == EventComplexity::Puzzle {
        option.success_chance == 1.0
    } else {
        success_roll < option.success_chance
    };
    let outcome = if succeeded {
        &option.success
    } else {
        option.failure.as_ref().unwrap_or(&option.success)
    };
    Ok(CanonicalEventResolution {
        event_id: event.id.clone(),
        event_name: event.name.clone(),
        choice: choice.to_owned(),
        complexity: event.complexity,
        descriptions: event.descriptions.clone(),
        steps: event.steps.clone(),
        boon_options: event.boon_options.clone(),
        ascii_art: event.ascii_art.clone(),
        social: event.social,
        succeeded,
        message: outcome.description.clone(),
        advance: outcome.advance,
        jc: outcome.jc,
        cave_in: outcome.cave_in,
        streak_loss: outcome.streak_loss,
        curse: outcome.curse.clone(),
        persisted_curse: None,
        buff: (succeeded && matches!(choice, "risky" | "desperate"))
            .then(|| event.buff_on_success.clone())
            .flatten(),
        black_wax_seal_spent: false,
        active_curse_remaining_after: None,
        curse_cleared: false,
        gear_reward_pool: outcome.gear_reward_pool.clone(),
        consumable_reward_pool: outcome.consumable_reward_pool.clone(),
        artifact_reward_pool: outcome.artifact_reward_pool.clone(),
        splash: event.splash.clone(),
        guild_modifier_on_success: (succeeded && matches!(choice, "risky" | "desperate"))
            .then(|| event.guild_modifier_on_success.clone())
            .flatten(),
        quest_id: event.quest_id.clone(),
        quest_step: event.quest_step,
        next_event_id: event.next_event_id.clone(),
        chained_event_id: None,
        reward: None,
        duplicate_gear_reward: false,
        splash_payout_ratio: None,
        economy_gross_jc: outcome.jc,
        cruel_echoes: false,
        streak_days_after: None,
        boss_encounter: false,
        random_plan: CanonicalEventRandomPlan {
            jc_jitter: outcome.jc != 0,
            advance_jitter: outcome.advance != 0,
        },
    })
}

pub const CANONICAL_EVENT_NEGATIVE_JC_MULTIPLIER: f64 = 1.30;
pub const CANONICAL_EVENT_CURSE_STRENGTH_MULTIPLIER: f64 = 1.50;
pub const CANONICAL_EVENT_CURSE_DURATION_BONUS_DIGS: i64 = 2;
pub const CANONICAL_EVENT_DEFLATION_MULTIPLIER: f64 = 1.375;
pub const CANONICAL_EVENT_DEPTH_SETBACK_MULTIPLIER: f64 = 1.25;
pub const CANONICAL_EVENT_POSITIVE_JC_MULTIPLIER: f64 = 0.65;
pub const CANONICAL_EVENT_CHAIN_CHANCE: f64 = 0.15;
pub const CANONICAL_EVENT_HARMFUL_WEIGHT_MULTIPLIER: f64 = 1.25;
pub const CANONICAL_LUMINOSITY_BRIGHT: i64 = 76;
pub const CANONICAL_LUMINOSITY_DIM: i64 = 26;
pub const CANONICAL_LUMINOSITY_DARK: i64 = 1;
pub const CANONICAL_LUMINOSITY_DIM_HARMFUL_WEIGHT: f64 = 1.10;
pub const CANONICAL_LUMINOSITY_DARK_HARMFUL_WEIGHT: f64 = 1.25;
pub const CANONICAL_LUMINOSITY_PITCH_HARMFUL_WEIGHT: f64 = 1.50;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanonicalEventRolls {
    pub success_roll: f64,
    /// The separate `random.random()` draw Python uses for a safe option
    /// without a failure branch under Cruel Echoes.  This is `None` for all
    /// other choices, so callers do not consume an RNG draw unnecessarily.
    pub cruel_echo_roll: Option<f64>,
    pub jc_jitter_multiplier: f64,
    pub advance_jitter: i64,
    /// Draw used for the P7+ chain chance.  It is only consumed when the
    /// caller has enabled chaining and the prestige gate is met.
    pub chain_roll: Option<f64>,
    /// Draw used to choose among equally eligible chained events.
    pub chain_selection_roll: Option<f64>,
    /// Draw used to choose one item from an outcome reward pool.
    pub reward_roll: Option<f64>,
}

impl Default for CanonicalEventRolls {
    fn default() -> Self {
        Self {
            success_roll: 0.0,
            cruel_echo_roll: None,
            jc_jitter_multiplier: 1.0,
            advance_jitter: 0,
            chain_roll: None,
            chain_selection_roll: None,
            reward_roll: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanonicalEventPolicy {
    pub luminosity: i64,
    pub current_streak: i64,
    pub current_depth: i64,
    pub prestige_level: i64,
    pub next_boss_boundary: Option<i64>,
    pub active_curse_remaining: Option<i64>,
    pub chained: bool,
    pub diviners_knot: bool,
    pub surveyors_loop: bool,
    pub ruinwager_edge: bool,
    pub black_wax_seal: bool,
    pub active_temp_curse: bool,
    pub cruel_safe_failure: f64,
    pub burning_ledger: bool,
    pub chain_jc_multiplier: f64,
    pub expedition_reward_bonus: f64,
    pub risky_success_bonus: f64,
    /// Allocated Survival points, applied to every event choice's success roll.
    pub survival: i64,
    pub chipped_compass: bool,
    pub event_chain_enabled: bool,
    pub minigame_jc_delta_scale: f64,
    /// Optional daily-economy adjustment supplied by the application layer.
    /// The canonical default is one, while a real adapter can replace this
    /// pure multiplier with its guild policy before committing the result.
    pub economy_reward_multiplier: f64,
}

impl Default for CanonicalEventPolicy {
    fn default() -> Self {
        Self {
            luminosity: 100,
            current_streak: 0,
            current_depth: 0,
            prestige_level: 0,
            next_boss_boundary: None,
            active_curse_remaining: None,
            chained: false,
            diviners_knot: false,
            surveyors_loop: false,
            ruinwager_edge: false,
            black_wax_seal: false,
            active_temp_curse: false,
            cruel_safe_failure: 0.0,
            burning_ledger: false,
            chain_jc_multiplier: 1.0,
            expedition_reward_bonus: 0.0,
            risky_success_bonus: 0.0,
            survival: 0,
            chipped_compass: false,
            event_chain_enabled: false,
            minigame_jc_delta_scale: 1.0,
            economy_reward_multiplier: 1.0,
        }
    }
}

/// Resolve the generic event mechanics layered around every authored event.
/// This is deliberately pure: random rolls and the current tunnel/perk state
/// are inputs, while SQLite/economy/splash/quest ports consume the returned
/// typed payload in one settlement transaction.
pub fn resolve_canonical_event_with_policy(
    event_id: &str,
    requested_choice: &str,
    rolls: CanonicalEventRolls,
    policy: CanonicalEventPolicy,
) -> Result<CanonicalEventResolution, String> {
    let event = canonical_event(event_id).ok_or_else(|| "Unknown event.".to_owned())?;
    if !rolls.success_roll.is_finite()
        || !(0.0..=1.0).contains(&rolls.success_roll)
        || !rolls.jc_jitter_multiplier.is_finite()
        || rolls.jc_jitter_multiplier < 0.0
        || rolls
            .cruel_echo_roll
            .is_some_and(|roll| !roll.is_finite() || !(0.0..=1.0).contains(&roll))
        || rolls
            .chain_roll
            .is_some_and(|roll| !roll.is_finite() || !(0.0..=1.0).contains(&roll))
        || rolls
            .chain_selection_roll
            .is_some_and(|roll| !roll.is_finite() || !(0.0..=1.0).contains(&roll))
        || rolls
            .reward_roll
            .is_some_and(|roll| !roll.is_finite() || !(0.0..=1.0).contains(&roll))
        || !policy.minigame_jc_delta_scale.is_finite()
        || policy.minigame_jc_delta_scale < 0.0
        || !policy.economy_reward_multiplier.is_finite()
        || policy.economy_reward_multiplier < 0.0
    {
        return Err("Invalid event roll.".to_owned());
    }
    if requested_choice.starts_with("boon_") {
        return resolve_canonical_event(event_id, requested_choice, rolls.success_roll);
    }
    if event.complexity == EventComplexity::Puzzle {
        let mut resolution =
            resolve_canonical_event(event_id, requested_choice, rolls.success_roll)?;
        let (capped, boss_encounter) = cap_event_advance_at_boss_boundary(
            policy.next_boss_boundary,
            policy.current_depth.max(0),
            resolution.advance,
        );
        let hard_cap_remaining =
            (i64::from(crate::dig_bosses::PRESTIGE_HARD_CAP) - policy.current_depth.max(0)).max(0);
        resolution.advance = if capped > 0 {
            capped.min(hard_cap_remaining)
        } else {
            capped
        };
        resolution.boss_encounter = boss_encounter;
        return Ok(resolution);
    }

    let choice =
        if requested_choice == "safe" && policy.luminosity <= 0 && event.risky_option.is_some() {
            "risky"
        } else {
            requested_choice
        };
    let option = match choice {
        "safe" => event.safe_option.as_ref(),
        "risky" => event.risky_option.as_ref(),
        "desperate" => event.desperate_option.as_ref(),
        _ => None,
    }
    .ok_or_else(|| format!("Invalid choice: {requested_choice}"))?;

    let mut success_chance = option.success_chance;
    if choice == "risky" && policy.diviners_knot {
        success_chance = (success_chance + 0.10).min(1.0);
    }
    if matches!(choice, "risky" | "desperate") {
        success_chance = (success_chance + policy.risky_success_bonus.clamp(0.0, 0.25)).min(1.0);
        if policy.surveyors_loop {
            success_chance = (success_chance - 0.05).max(0.05);
        }
        if policy.ruinwager_edge {
            success_chance = (success_chance + 0.05).min(1.0);
        }
        if choice == "risky" && policy.active_temp_curse && policy.black_wax_seal {
            success_chance = (success_chance + 0.05).min(1.0);
        }
        success_chance = (success_chance - luminosity_risky_penalty(policy.luminosity)).max(0.05);
    }
    success_chance =
        (success_chance + cama_domain::dig_stats::survival_roll_bonus(policy.survival)).min(1.0);
    if choice == "safe" && option.failure.is_some() && policy.cruel_safe_failure > 0.0 {
        success_chance = success_chance.min(1.0 - policy.cruel_safe_failure);
    }

    let cruel_echoes = choice == "safe"
        && option.failure.is_none()
        && policy.cruel_safe_failure > 0.0
        && rolls
            .cruel_echo_roll
            .is_some_and(|roll| roll < policy.cruel_safe_failure);
    let succeeded = !cruel_echoes && rolls.success_roll < success_chance;
    let synthetic_cruel_outcome = CanonicalEventOutcome {
        description: "Cruel Echoes! Even safety betrays you. Lost 1 block and 1 JC.".to_owned(),
        advance: -1,
        jc: -1,
        cave_in: false,
        streak_loss: 0,
        curse: None,
        gear_reward_pool: Vec::new(),
        consumable_reward_pool: Vec::new(),
        artifact_reward_pool: Vec::new(),
    };
    let outcome = if cruel_echoes {
        &synthetic_cruel_outcome
    } else if succeeded {
        &option.success
    } else {
        option.failure.as_ref().unwrap_or(&option.success)
    };

    let mut advance = jitter_event_advance(outcome.advance, rolls.advance_jitter);
    if succeeded && choice == "safe" && policy.surveyors_loop {
        advance += 1;
    }
    if succeeded && choice == "safe" && policy.chipped_compass {
        advance += 1;
    }
    let (mut advance, boss_encounter) = cap_event_advance_at_boss_boundary(
        policy.next_boss_boundary,
        policy.current_depth.max(0),
        advance,
    );
    if advance > 0 {
        let hard_cap_remaining =
            (i64::from(crate::dig_bosses::PRESTIGE_HARD_CAP) - policy.current_depth.max(0)).max(0);
        advance = advance.min(hard_cap_remaining);
    }

    let mut jc = outcome.jc;
    if jc < 0 {
        jc = round_i64(jc as f64 * CANONICAL_EVENT_NEGATIVE_JC_MULTIPLIER);
    }
    if jc > 0 {
        jc = round_i64(jc as f64 * rolls.jc_jitter_multiplier);
    } else if jc < 0 {
        // Losses jitter downward only, so an event never costs more than its
        // scaled authored price.
        jc = round_i64(jc as f64 * rolls.jc_jitter_multiplier.min(1.0));
    }
    if jc < 0 && !succeeded && matches!(choice, "risky" | "desperate") && policy.ruinwager_edge {
        jc = -((jc.unsigned_abs() as f64 * 1.25).ceil() as i64);
    }
    if policy.burning_ledger {
        jc = if jc > 0 {
            round_i64(jc as f64 * 1.15)
        } else if jc < 0 {
            round_i64(jc as f64 * 1.25)
        } else {
            jc
        };
    }
    if policy.chained && jc > 0 && policy.chain_jc_multiplier > 1.0 {
        jc = (jc as f64 * policy.chain_jc_multiplier) as i64;
    }
    if policy.chained && jc > 0 && policy.expedition_reward_bonus > 0.0 {
        jc = (jc as f64 * (1.0 + policy.expedition_reward_bonus)) as i64;
    }
    let mut economy_gross_jc = jc;
    jc = if jc > 0 {
        // Python first applies the central generated-JC scale, then today's
        // optional economy adjustment, and finally the Dig positive-yield
        // multiplier.  Keep each stage explicit so adapters can replace the
        // middle policy without accidentally scaling a loss or transfer.
        let structurally_scaled =
            scale_minigame_jc_delta(jc as f64, policy.minigame_jc_delta_scale);
        let economy_adjusted =
            round_i64(structurally_scaled as f64 * policy.economy_reward_multiplier);
        (economy_adjusted as f64 * CANONICAL_EVENT_POSITIVE_JC_MULTIPLIER + 0.5)
            .floor()
            .max(1.0) as i64
    } else if jc < 0 {
        scale_deflationary_minigame_jc_delta(jc as f64, policy.minigame_jc_delta_scale)
    } else {
        0
    };
    // Cruel Echoes is a synthetic branch in Python's resolver and bypasses
    // the ordinary event jitter/penalty scalars.
    if cruel_echoes {
        advance = -1;
        jc = -1;
        economy_gross_jc = -1;
    }

    // Chain selection is a follow-up application action.  The pure resolver
    // exposes the authored `next_event_id`; the runtime may fill a selected
    // chained id once its quest/eligibility repository context is available.
    let chained_event_id = None;

    let (streak_loss, streak_days_after) = if outcome.streak_loss > 0 {
        let current = policy.current_streak.max(0);
        let setback = outcome.streak_loss.saturating_add(current / 20);
        let after = current.saturating_sub(setback).max(0);
        (current - after, Some(after))
    } else {
        (0, None)
    };

    let persisted_curse = outcome.curse.as_ref().map(|curse| {
        let mut persisted = curse.clone();
        persisted.duration_digs += CANONICAL_EVENT_CURSE_DURATION_BONUS_DIGS;
        persisted.effect = strengthen_curse_effect(&curse.effect);
        persisted
    });
    let black_wax_seal_spent =
        succeeded && choice == "risky" && policy.active_temp_curse && policy.black_wax_seal;
    let active_curse_remaining_after = black_wax_seal_spent
        .then(|| {
            policy
                .active_curse_remaining
                .map(|remaining| remaining.saturating_sub(1))
        })
        .flatten();
    let curse_cleared = active_curse_remaining_after == Some(0);
    let splash = event.splash.as_ref().filter(|splash| {
        matches!(choice, "risky" | "desperate")
            && match splash.trigger.as_str() {
                "success" => succeeded,
                "failure" => !succeeded,
                "always" => true,
                _ => false,
            }
    });
    Ok(CanonicalEventResolution {
        event_id: event.id.clone(),
        event_name: event.name.clone(),
        choice: choice.to_owned(),
        complexity: event.complexity,
        descriptions: event.descriptions.clone(),
        steps: event.steps.clone(),
        boon_options: event.boon_options.clone(),
        ascii_art: event.ascii_art.clone(),
        social: event.social,
        succeeded,
        message: if cruel_echoes {
            synthetic_cruel_outcome.description.clone()
        } else {
            outcome.description.clone()
        },
        advance,
        jc,
        cave_in: outcome.cave_in,
        streak_loss,
        streak_days_after,
        curse: outcome.curse.clone(),
        persisted_curse,
        buff: (succeeded && matches!(choice, "risky" | "desperate"))
            .then(|| event.buff_on_success.clone())
            .flatten(),
        black_wax_seal_spent,
        active_curse_remaining_after,
        curse_cleared,
        gear_reward_pool: outcome.gear_reward_pool.clone(),
        consumable_reward_pool: outcome.consumable_reward_pool.clone(),
        artifact_reward_pool: outcome.artifact_reward_pool.clone(),
        splash: splash.cloned(),
        guild_modifier_on_success: (succeeded && matches!(choice, "risky" | "desperate"))
            .then(|| event.guild_modifier_on_success.clone())
            .flatten(),
        quest_id: event.quest_id.clone(),
        quest_step: event.quest_step,
        next_event_id: event.next_event_id.clone(),
        chained_event_id,
        reward: None,
        duplicate_gear_reward: false,
        splash_payout_ratio: None,
        economy_gross_jc,
        cruel_echoes,
        boss_encounter,
        random_plan: CanonicalEventRandomPlan {
            jc_jitter: !cruel_echoes && outcome.jc != 0,
            advance_jitter: !cruel_echoes && outcome.advance != 0,
        },
    })
}

/// Whether the caller must draw the extra Cruel Echoes roll before drawing
/// the ordinary success roll.  Python only calls `random.random()` for this
/// branch when the requested safe option has no failure payload.
#[must_use]
pub fn canonical_event_needs_cruel_echo_roll(
    event_id: &str,
    requested_choice: &str,
    policy: CanonicalEventPolicy,
) -> bool {
    if policy.cruel_safe_failure <= 0.0 || requested_choice != "safe" || policy.luminosity <= 0 {
        return false;
    }
    canonical_event(event_id)
        .filter(|event| event.complexity != EventComplexity::Puzzle)
        .and_then(|event| event.safe_option.as_ref())
        .is_some_and(|option| option.failure.is_none())
}

/// Python's `round()` uses ties-to-even.  Rust's `f64::round()` is
/// ties-away-from-zero, which diverges on authored values such as `2.5` and
/// `-1.5`; keep this helper local so every event scalar uses the Python rule.
fn round_i64(value: f64) -> i64 {
    debug_assert!(value.is_finite());
    let lower = value.floor();
    let fraction = value - lower;
    if fraction < 0.5 {
        lower as i64
    } else if fraction > 0.5 {
        (lower + 1.0) as i64
    } else {
        let lower_i = lower as i64;
        if lower_i % 2 == 0 {
            lower_i
        } else {
            (lower + 1.0) as i64
        }
    }
}

fn jitter_event_advance(authored: i64, jitter: i64) -> i64 {
    if authored == 0 {
        return 0;
    }
    let jittered = authored.saturating_add(jitter);
    if authored > 0 {
        jittered.max(1)
    } else {
        let signed = jittered.min(-1);
        -((signed.unsigned_abs() as f64 * CANONICAL_EVENT_DEPTH_SETBACK_MULTIPLIER).ceil() as i64)
    }
}

fn strengthen_event_penalty(amount: i64) -> i64 {
    if amount == 0 {
        return 0;
    }
    let magnitude =
        (amount.unsigned_abs() as f64 * CANONICAL_EVENT_DEFLATION_MULTIPLIER).ceil() as i64;
    if amount > 0 { magnitude } else { -magnitude }
}

fn luminosity_risky_penalty(luminosity: i64) -> f64 {
    if luminosity >= 76 {
        0.0
    } else if luminosity >= 26 {
        0.05
    } else {
        // Pitch black already forces the risky branch; it costs no more
        // accuracy than ordinary darkness.
        0.15
    }
}

fn strengthen_curse_effect(effect: &serde_json::Value) -> serde_json::Value {
    let Some(object) = effect.as_object() else {
        return effect.clone();
    };
    let mut scaled = serde_json::Map::new();
    for (key, value) in object {
        let Some(number) = value.as_f64() else {
            scaled.insert(key.clone(), value.clone());
            continue;
        };
        let number = number * CANONICAL_EVENT_CURSE_STRENGTH_MULTIPLIER;
        if matches!(key.as_str(), "cave_in_bonus" | "cooldown_penalty") {
            scaled.insert(key.clone(), serde_json::json!(number));
        } else {
            scaled.insert(key.clone(), serde_json::json!(round_i64(number)));
        }
    }
    serde_json::Value::Object(scaled)
}

fn event_has_negative_outcome(event: &CanonicalEventDef) -> bool {
    [
        event.safe_option.as_ref(),
        event.risky_option.as_ref(),
        event.desperate_option.as_ref(),
    ]
    .into_iter()
    .flatten()
    .flat_map(|option| [Some(&option.success), option.failure.as_ref()])
    .flatten()
    .any(|outcome| {
        outcome.jc < 0
            || outcome.advance < 0
            || outcome.cave_in
            || outcome.streak_loss > 0
            || outcome.curse.is_some()
    })
}

/// Apply Python's boss-boundary rule to a positive depth advance.  A dig may
/// land on the block immediately before the next boss, but it must not cross
/// that boundary; the runtime can use the returned flag to render the boss
/// encounter UI and defer the actual boss resolution.
fn cap_event_advance_at_boss_boundary(
    next_boss_boundary: Option<i64>,
    current_depth: i64,
    advance: i64,
) -> (i64, bool) {
    let Some(boundary) = next_boss_boundary else {
        return (advance, false);
    };
    if boundary < 0 || advance <= 0 || current_depth.saturating_add(advance) < boundary {
        return (advance, false);
    }
    (
        boundary
            .saturating_sub(1)
            .saturating_sub(current_depth)
            .max(0),
        true,
    )
}

fn deserialize_rarity<'de, D>(deserializer: D) -> Result<Rarity, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    Ok(Rarity::parse(&value))
}

fn deserialize_event_complexity<'de, D>(deserializer: D) -> Result<EventComplexity, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    Ok(EventComplexity::parse(&value))
}

fn deserialize_null_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

const CANONICAL_EVENT_JSON: &str = include_str!("dig_event_catalog.json");

/// Parse the generated canonical snapshot once per process. The snapshot is
/// produced from `services/dig_data/event_definitions.py` during the port and
/// is checked against the Python catalog by the parity tests.
#[must_use]
pub fn canonical_event_catalog() -> &'static [CanonicalEventDef] {
    static CATALOG: OnceLock<Vec<CanonicalEventDef>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let catalog: Vec<CanonicalEventDef> = serde_json::from_str(CANONICAL_EVENT_JSON)
            .unwrap_or_else(|error| panic!("invalid generated Dig event catalog: {error}"));
        validate_canonical_event_reward_pools(&catalog)
            .unwrap_or_else(|error| panic!("invalid generated Dig event reward pool: {error}"));
        catalog
    })
}

#[must_use]
pub fn canonical_event(event_id: &str) -> Option<&'static CanonicalEventDef> {
    canonical_event_catalog()
        .iter()
        .find(|event| event.id == event_id)
}

const CANONICAL_QUEST_JSON: &str = include_str!("dig_quest_catalog.json");

#[cfg(test)]
/// Stable checksum for the generated quest/finale snapshot.
#[must_use]
pub fn canonical_quest_snapshot_hash() -> u64 {
    CANONICAL_QUEST_JSON
        .bytes()
        .fold(0xcbf29ce484222325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        })
}

#[must_use]
pub fn canonical_quest_catalog() -> &'static [CanonicalQuestDef] {
    static QUESTS: OnceLock<Vec<CanonicalQuestDef>> = OnceLock::new();
    QUESTS.get_or_init(|| {
        let wires = serde_json::from_str::<Vec<CanonicalQuestWire>>(CANONICAL_QUEST_JSON)
            .unwrap_or_else(|error| panic!("invalid generated Dig quest catalog: {error}"));
        wires.into_iter().map(canonical_quest_from_wire).collect()
    })
}

fn canonical_quest_from_wire(wire: CanonicalQuestWire) -> CanonicalQuestDef {
    let payload = wire
        .finale_payload
        .as_object()
        .unwrap_or_else(|| panic!("quest {} finale payload must be an object", wire.quest_id));
    let finale = match wire.finale_kind.as_str() {
        "jc_plus_guild_modifier" => CanonicalQuestFinale::JcPlusGuildModifier {
            personal_jc: json_i64(payload, "personal_jc", &wire.quest_id),
            modifier_id: json_string(payload, "modifier_id", &wire.quest_id),
            duration_seconds: json_i64(payload, "duration_seconds", &wire.quest_id),
            modifier_payload: payload
                .get("modifier_payload")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({})),
        },
        "relic_grant" => CanonicalQuestFinale::RelicGrant {
            relic_base: json_string(payload, "relic_base", &wire.quest_id),
            relic_suffix: json_string(payload, "relic_suffix", &wire.quest_id),
            stat_pool: json_strings(payload, "stat_pool", &wire.quest_id),
            roll_count: json_i64(payload, "roll_count", &wire.quest_id)
                .try_into()
                .unwrap_or_else(|_| panic!("quest {} roll_count is negative", wire.quest_id)),
        },
        kind => panic!("quest {} has unknown finale kind {kind}", wire.quest_id),
    };
    CanonicalQuestDef {
        quest_id: wire.quest_id,
        name: wire.name,
        starter_prereq: wire.starter_prereq,
        step_event_ids: wire.step_event_ids,
        finale,
    }
}

fn json_i64(
    payload: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    quest_id: &str,
) -> i64 {
    payload
        .get(key)
        .and_then(serde_json::Value::as_i64)
        .unwrap_or_else(|| panic!("quest {quest_id} finale is missing integer {key}"))
}

fn json_string(
    payload: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    quest_id: &str,
) -> String {
    payload
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| panic!("quest {quest_id} finale is missing string {key}"))
}

fn json_strings(
    payload: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    quest_id: &str,
) -> Vec<String> {
    payload
        .get(key)
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .map(|value| {
                    value.as_str().map(ToOwned::to_owned).unwrap_or_else(|| {
                        panic!("quest {quest_id} finale {key} must contain strings")
                    })
                })
                .collect()
        })
        .unwrap_or_else(|| panic!("quest {quest_id} finale is missing string array {key}"))
}

/// Resolve a typed finale descriptor without persistence or ambient RNG.
/// Relic finales use one injected unit roll per `random.sample` selection and
/// preserve Python's exact encoded artifact-id/name shape.
pub fn resolve_canonical_quest_finale(
    finale: &CanonicalQuestFinale,
    selection_rolls: &[f64],
) -> Result<CanonicalQuestFinaleOutcome, String> {
    match finale {
        CanonicalQuestFinale::JcPlusGuildModifier {
            personal_jc,
            modifier_id,
            duration_seconds,
            modifier_payload,
        } => Ok(CanonicalQuestFinaleOutcome::JcPlusGuildModifier {
            personal_jc: *personal_jc,
            modifier_id: modifier_id.clone(),
            duration_seconds: *duration_seconds,
            modifier_payload: modifier_payload.clone(),
        }),
        CanonicalQuestFinale::RelicGrant {
            relic_base,
            relic_suffix,
            stat_pool,
            roll_count,
        } => {
            if stat_pool.len() < *roll_count || selection_rolls.len() < *roll_count {
                return Err("Quest finale stat pool or rolls are insufficient.".to_owned());
            }
            let mut remaining = stat_pool.clone();
            let mut chosen = Vec::with_capacity(*roll_count);
            for roll in selection_rolls.iter().take(*roll_count) {
                if !roll.is_finite() || !(0.0..=1.0).contains(roll) {
                    return Err("Invalid quest finale roll.".to_owned());
                }
                let index = (roll.min(1.0 - f64::EPSILON) * remaining.len() as f64) as usize;
                chosen.push(remaining.remove(index.min(remaining.len() - 1)));
            }
            Ok(CanonicalQuestFinaleOutcome::RelicGrant {
                relic_name: format!("{relic_base} of {relic_suffix}"),
                artifact_id: format!("pinnacle:{relic_base}:{relic_suffix}:{}", chosen.join(":")),
                relic_stat_ids: chosen,
            })
        }
    }
}

/// Project an authored event into the application-facing UI model.  The
/// caller chooses a description variant with `canonical_event_description`;
/// no display text is re-authored in the Rust port.
pub fn canonical_event_presentation(event_id: &str) -> Result<CanonicalEventPresentation, String> {
    let event = canonical_event(event_id).ok_or_else(|| "Unknown event.".to_owned())?;
    Ok(CanonicalEventPresentation {
        event_id: event.id.clone(),
        event_name: event.name.clone(),
        complexity: event.complexity,
        descriptions: event.descriptions.clone(),
        steps: event.steps.clone(),
        boon_options: event.boon_options.clone(),
        ascii_art: event.ascii_art.clone(),
        social: event.social,
    })
}

/// Events a dig can meet. Quest stages appear only when `eligible_quest_ids`
/// names them.
pub fn canonical_eligible_events(
    depth: i64,
    luminosity: i64,
    prestige_level: i64,
    eligible_quest_ids: &BTreeSet<String>,
) -> Vec<&'static CanonicalEventDef> {
    let layer_name = layer_at(depth).name;
    canonical_event_catalog()
        .iter()
        .filter(|event| depth >= event.min_depth.unwrap_or(0))
        .filter(|event| event.max_depth.is_none_or(|maximum| depth <= maximum))
        .filter(|event| {
            event
                .layer
                .as_deref()
                .is_none_or(|layer| layer == layer_name)
        })
        .filter(|event| !event.requires_dark || luminosity <= 0)
        .filter(|event| prestige_level >= event.min_prestige)
        .filter(|event| !event.chain_only)
        .filter(|event| event.quest_id.is_none() || eligible_quest_ids.contains(&event.id))
        .collect()
}

fn canonical_luminosity_harmful_weight(luminosity: i64) -> f64 {
    let band = if luminosity >= CANONICAL_LUMINOSITY_BRIGHT {
        1.0
    } else if luminosity >= CANONICAL_LUMINOSITY_DIM {
        CANONICAL_LUMINOSITY_DIM_HARMFUL_WEIGHT
    } else if luminosity >= CANONICAL_LUMINOSITY_DARK {
        CANONICAL_LUMINOSITY_DARK_HARMFUL_WEIGHT
    } else {
        CANONICAL_LUMINOSITY_PITCH_HARMFUL_WEIGHT
    };
    CANONICAL_EVENT_HARMFUL_WEIGHT_MULTIPLIER * band
}

/// Match Python's rarity/luminosity weighting for one eligible event.
#[must_use]
pub fn canonical_event_weight(
    event: &CanonicalEventDef,
    luminosity: i64,
    rare_event_multiplier: f64,
    legendary_event_multiplier: f64,
    void_bait_active: bool,
) -> f64 {
    let rarity_multiplier = match event.rarity {
        Rarity::Rare => (1.0 + rare_event_multiplier) * if void_bait_active { 1.25 } else { 1.0 },
        Rarity::Legendary => {
            (1.0 + legendary_event_multiplier) * if void_bait_active { 1.5 } else { 1.0 }
        }
        _ => 1.0,
    };
    let mut weight = event.rarity.weight() as f64 * rarity_multiplier;
    if event_has_negative_outcome(event) {
        weight *= canonical_luminosity_harmful_weight(luminosity);
    }
    // Python duplicates darkness events in the eligible list at pitch black,
    // preserving ordinary events while making darkness events more likely.
    if luminosity <= 0 && event.requires_dark {
        weight *= 2.0;
    }
    weight
}

/// What decides which event a dig meets.
#[derive(Clone, Copy, Debug)]
pub struct CanonicalEventRollContext<'a> {
    pub depth: i64,
    pub luminosity: i64,
    pub prestige_level: i64,
    pub eligible_quest_ids: &'a BTreeSet<String>,
    pub void_bait_active: bool,
    pub rare_event_multiplier: f64,
    pub legendary_event_multiplier: f64,
}

/// Pick the event that a weighted draw in `0.0..1.0` lands on.
#[must_use]
pub fn roll_canonical_event(
    context: CanonicalEventRollContext<'_>,
    selection_roll: f64,
) -> Option<&'static CanonicalEventDef> {
    let eligible = canonical_eligible_events(
        context.depth,
        context.luminosity,
        context.prestige_level,
        context.eligible_quest_ids,
    );
    let weighted = eligible
        .into_iter()
        .map(|event| {
            (
                event,
                canonical_event_weight(
                    event,
                    context.luminosity,
                    context.rare_event_multiplier,
                    context.legendary_event_multiplier,
                    context.void_bait_active,
                ),
            )
        })
        .filter(|(_, weight)| *weight > 0.0)
        .collect::<Vec<_>>();
    let total = weighted.iter().map(|(_, weight)| *weight).sum::<f64>();
    if total <= 0.0 {
        return None;
    }
    let fallback = weighted.last().map(|(event, _)| *event);
    let mut threshold = selection_roll.clamp(0.0, 1.0 - f64::EPSILON) * total;
    for (event, weight) in weighted {
        if threshold < weight {
            return Some(event);
        }
        threshold -= weight;
    }
    fallback
}

const CANONICAL_EVENT_UNIQUE_GEAR_IDS: &[&str] = &[
    "glassbreaker_pick",
    "surveyors_loop",
    "red_thread_band",
    "needle_pick",
    "briarplate",
    "nullweave_mantle",
    "anchor_boots",
    "loaded_die",
    "springheel_boots",
    "blood_locket",
    "ruinwager_signet",
];

fn canonical_unique_gear_exists(item_id: &str) -> bool {
    unique_gear(item_id).is_some() || CANONICAL_EVENT_UNIQUE_GEAR_IDS.contains(&item_id)
}

/// Reject authored reward identifiers that cannot be persisted or rendered.
/// The generated catalog calls this during its first process-wide load, which
/// matches Python's import-time validation rather than silently dropping a
/// typo during resolution.
pub fn validate_canonical_event_reward_pools(events: &[CanonicalEventDef]) -> Result<(), String> {
    let artifacts = artifact_catalog()
        .into_iter()
        .map(|artifact| artifact.id)
        .collect::<BTreeSet<_>>();
    for event in events {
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
            for item_id in &outcome.gear_reward_pool {
                if !canonical_unique_gear_exists(item_id) {
                    return Err(format!("{}: unknown gear reward {item_id}", event.id));
                }
            }
            for item_id in &outcome.consumable_reward_pool {
                if consumable(item_id).is_none() {
                    return Err(format!("{}: unknown consumable reward {item_id}", event.id));
                }
            }
            for item_id in &outcome.artifact_reward_pool {
                if !artifacts.contains(item_id.as_str()) {
                    return Err(format!("{}: unknown artifact reward {item_id}", event.id));
                }
            }
        }
    }
    Ok(())
}

/// Apply Python's ownership/capacity filtering and choose one reward from an
/// authored pool.  The candidate order is gear, consumable, artifact, which
/// matches the Python list concatenation before `random.choice`.
pub fn select_canonical_reward(
    outcome: &CanonicalEventOutcome,
    owned_gear: &BTreeSet<String>,
    owned_artifacts: &BTreeSet<String>,
    inventory_len: usize,
    inventory_capacity: usize,
    reward_roll: f64,
) -> Result<CanonicalRewardSelection, String> {
    if !reward_roll.is_finite() || !(0.0..=1.0).contains(&reward_roll) {
        return Err("Invalid reward roll.".to_owned());
    }
    let eligible_gear = outcome
        .gear_reward_pool
        .iter()
        .filter(|item_id| canonical_unique_gear_exists(item_id) && !owned_gear.contains(*item_id))
        .cloned()
        .collect::<Vec<_>>();
    let has_room = inventory_len < inventory_capacity;
    let eligible_consumables = outcome
        .consumable_reward_pool
        .iter()
        .filter(|item_id| has_room && consumable(item_id).is_some())
        .cloned()
        .collect::<Vec<_>>();
    let eligible_artifacts = outcome
        .artifact_reward_pool
        .iter()
        .filter(|item_id| {
            artifact_catalog()
                .iter()
                .any(|artifact| artifact.id == *item_id)
                && !owned_artifacts.contains(*item_id)
        })
        .cloned()
        .collect::<Vec<_>>();

    let mut candidates = Vec::with_capacity(
        eligible_gear.len() + eligible_consumables.len() + eligible_artifacts.len(),
    );
    candidates.extend(eligible_gear.iter().cloned().map(CanonicalReward::Gear));
    candidates.extend(
        eligible_consumables
            .iter()
            .cloned()
            .map(CanonicalReward::Consumable),
    );
    candidates.extend(
        eligible_artifacts
            .iter()
            .cloned()
            .map(CanonicalReward::Artifact),
    );
    let reward = if candidates.is_empty() {
        None
    } else {
        let index = ((reward_roll.min(1.0 - f64::EPSILON) * candidates.len() as f64) as usize)
            .min(candidates.len() - 1);
        Some(candidates[index].clone())
    };
    let duplicate_gear_reward = !outcome.gear_reward_pool.is_empty()
        && eligible_gear.is_empty()
        && outcome.consumable_reward_pool.is_empty()
        && outcome.artifact_reward_pool.is_empty()
        && outcome
            .gear_reward_pool
            .iter()
            .any(|item_id| owned_gear.contains(item_id));
    Ok(CanonicalRewardSelection {
        reward,
        duplicate_gear_reward,
        eligible_gear,
        eligible_consumables,
        eligible_artifacts,
    })
}

/// Complete input for canonical event resolution and non-JC reward selection.
#[derive(Clone, Copy, Debug)]
pub struct CanonicalEventResolutionRequest<'a> {
    pub event_id: &'a str,
    pub requested_choice: &'a str,
    pub rolls: CanonicalEventRolls,
    pub policy: CanonicalEventPolicy,
    pub owned_gear: &'a BTreeSet<String>,
    pub owned_artifacts: &'a BTreeSet<String>,
    pub inventory_len: usize,
    pub inventory_capacity: usize,
}

/// Resolve an event and attach the ownership-filtered reward selected by the
/// application RNG.  The base resolver stays pure and context-light; this
/// wrapper is the typed seam for inventory/gear/artifact state.
pub fn resolve_canonical_event_with_policy_and_rewards(
    request: CanonicalEventResolutionRequest<'_>,
) -> Result<CanonicalEventResolution, String> {
    let mut resolution = resolve_canonical_event_with_policy(
        request.event_id,
        request.requested_choice,
        request.rolls,
        request.policy,
    )?;
    if let Some(reward_roll) = request.rolls.reward_roll {
        let outcome = CanonicalEventOutcome {
            description: resolution.message.clone(),
            advance: resolution.advance,
            jc: resolution.economy_gross_jc,
            cave_in: resolution.cave_in,
            streak_loss: resolution.streak_loss,
            curse: resolution.curse.clone(),
            gear_reward_pool: resolution.gear_reward_pool.clone(),
            consumable_reward_pool: resolution.consumable_reward_pool.clone(),
            artifact_reward_pool: resolution.artifact_reward_pool.clone(),
        };
        let selected = select_canonical_reward(
            &outcome,
            request.owned_gear,
            request.owned_artifacts,
            request.inventory_len,
            request.inventory_capacity,
            reward_roll,
        )?;
        resolution.reward = selected.reward;
        resolution.duplicate_gear_reward = selected.duplicate_gear_reward;
    }
    Ok(resolution)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanonicalSplashSettlement {
    pub payout_ratio: f64,
    pub jc_after: i64,
}

/// Scale a positive burn-event payout by the amount actually destroyed in the
/// splash transaction.  This mirrors the Python nominal-burn ratio and uses
/// Python's ties-to-even rounding for the resulting JC.
#[must_use]
pub fn scale_canonical_splash_payout(
    jc: i64,
    splash: &CanonicalSplash,
    total_burned: i64,
    minigame_jc_delta_scale: f64,
) -> CanonicalSplashSettlement {
    if jc <= 0 || splash.mode != "burn" {
        return CanonicalSplashSettlement {
            payout_ratio: 1.0,
            jc_after: jc,
        };
    }
    let nominal_burn =
        (splash.victim_count as i64).saturating_mul(scale_deflationary_minigame_jc_delta(
            strengthen_event_penalty(splash.penalty_jc) as f64,
            minigame_jc_delta_scale,
        ));
    let payout_ratio = if nominal_burn > 0 {
        (total_burned.max(0) as f64 / nominal_burn as f64).min(1.0)
    } else {
        0.0
    };
    CanonicalSplashSettlement {
        payout_ratio,
        jc_after: round_i64(jc as f64 * payout_ratio),
    }
}

/// Python's chain resolver: deterministic `next_event_id` first, then a
/// prestige-gated chance to select an event of the same or higher rarity.
#[must_use]
pub fn canonical_chain_event(
    trigger_event_id: &str,
    depth: i64,
    prestige_level: i64,
    chain_roll: Option<f64>,
    selection_roll: Option<f64>,
) -> Option<&'static CanonicalEventDef> {
    let trigger = canonical_event(trigger_event_id)?;
    if let Some(next_id) = &trigger.next_event_id
        && let Some(next) = canonical_event(next_id)
        && prestige_level >= next.min_prestige
    {
        return Some(next);
    }
    if prestige_level < 7 {
        return None;
    }
    let chain_roll = chain_roll?;
    if !chain_roll.is_finite()
        || !(0.0..=1.0).contains(&chain_roll)
        || chain_roll >= CANONICAL_EVENT_CHAIN_CHANCE
    {
        return None;
    }
    let selection_roll = selection_roll?;
    if !selection_roll.is_finite() || !(0.0..=1.0).contains(&selection_roll) {
        return None;
    }
    let minimum_rarity = rarity_rank(trigger.rarity);
    let candidates = canonical_event_catalog()
        .iter()
        .filter(|event| depth >= event.min_depth.unwrap_or(0))
        .filter(|event| event.max_depth.is_none_or(|maximum| depth <= maximum))
        .filter(|event| rarity_rank(event.rarity) >= minimum_rarity)
        .filter(|event| prestige_level >= event.min_prestige)
        .filter(|event| !event.chain_only && event.quest_id.is_none())
        .collect::<Vec<_>>();
    let total = candidates
        .iter()
        .map(|event| event.rarity.weight())
        .sum::<u64>();
    if total == 0 {
        return None;
    }
    let mut threshold = (selection_roll.min(1.0 - f64::EPSILON) * total as f64) as u64;
    for event in candidates {
        let weight = event.rarity.weight();
        if threshold < weight {
            return Some(event);
        }
        threshold -= weight;
    }
    None
}

fn rarity_rank(rarity: Rarity) -> u8 {
    match rarity {
        Rarity::Common => 0,
        Rarity::Uncommon => 1,
        Rarity::Rare => 2,
        Rarity::Legendary => 3,
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArtifactDef {
    pub id: &'static str,
    pub name: &'static str,
    pub layer: &'static str,
    pub rarity: Rarity,
    pub is_relic: bool,
    pub min_prestige: i64,
    pub trophy: bool,
}

const ARTIFACT_ROWS: &str = r#"mole_claws|Mole Claws|Dirt|Uncommon|1|0|0
crystal_compass|Crystal Compass|Crystal|Common|1|0|0
magma_heart|Magma Heart|Magma|Uncommon|1|0|0
obsidian_shield|Obsidian Shield|Magma|Common|1|0|0
root_network|Root Network|Stone|Uncommon|1|0|0
echo_stone|Echo Stone|Crystal|Rare|1|0|0
spore_cloak|Spore Cloak|Fungal Depths|Rare|1|0|0
frozen_clock|Frozen Clock|Frozen Core|Rare|1|0|0
hollow_eye|Hollow Eye|The Hollow|Legendary|1|0|0
mycelium_link|Mycelium Link|Fungal Depths|Common|1|0|0
hollow_fang|Hollow Fang|The Hollow|Legendary|1|5|0
echo_lantern|Echo Lantern|The Hollow|Rare|1|5|0
patient_stone|Patient Stone|The Hollow|Rare|1|5|0
prism_heart|Prism Heart|Crystal|Legendary|1|0|0
mana_conduit|Mana Conduit|Crystal|Uncommon|1|0|0
bloodstone|Bloodstone|Magma|Legendary|1|0|0
gamblers_charm|Gambler's Charm|Magma|Rare|1|0|0
vendetta_coin|Vendetta Coin|The Hollow|Legendary|1|0|0
mentors_lantern|Mentor's Lantern|Dirt|Uncommon|1|0|0
stormcaller|Stormcaller|Stone|Rare|1|0|0
slow_drip|Slow Drip|Dirt|Rare|1|0|0
weeping_fang|Weeping Fang|Fungal Depths|Uncommon|1|4|1
runebitten_shard|Runebitten Shard|Frozen Core|Legendary|1|4|1
aching_spine|Aching Spine|The Hollow|Legendary|1|4|1
listening_shard|Listening Shard|Fungal Depths|Rare|1|3|1
hateborn_ember|Hateborn Ember|Frozen Core|Rare|1|3|1
deepveined_coal|Deepveined Coal|The Hollow|Legendary|1|4|0
diviners_knot|Diviner's Knot|Frozen Core|Rare|1|4|0
pathfinders_spur|Pathfinder's Spur|Fungal Depths|Rare|1|4|0
aegis_fragment|Aegis Fragment|The Hollow|Legendary|1|0|0
midas_splinter|Midas Splinter|Dirt|Common|1|0|0
lucky_seam|Lucky Seam|Stone|Common|1|0|0
prospectors_streak|Prospector's Streak|Stone|Uncommon|1|0|0
chipped_compass|Chipped Compass|Dirt|Common|1|0|0
lantern_stub|Lantern Stub|Dirt|Common|1|0|0
paper_crane|Paper Crane|Crystal|Uncommon|1|0|0
bone_abacus|Bone Abacus|Stone|Uncommon|1|0|0
bottled_quake|Bottled Quake|Magma|Rare|1|0|0
black_wax_seal|Black Wax Seal|The Hollow|Rare|1|0|0
burning_ledger|Burning Ledger|The Hollow|Legendary|1|0|0
shifting_idol|Shifting Idol|Crystal|Legendary|1|0|0
first_light|First Light|Dirt|Rare|1|2|0
berserkers_mark|Berserker's Mark|Magma|Rare|1|3|0
gamblers_edge|Gambler's Edge|The Hollow|Rare|1|4|0
deaths_door|Death's Door|The Hollow|Legendary|1|5|1
miner_s_lullaby|The Miner's Lullaby|The Hollow|Legendary|0|0|0
map_of_the_first_descent|Map of the First Descent|Frozen Core|Legendary|0|0|0"#;

#[must_use]
pub fn artifact_catalog() -> Vec<ArtifactDef> {
    ARTIFACT_ROWS
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let columns = line.split('|').collect::<Vec<_>>();
            assert_eq!(columns.len(), 7, "invalid authored artifact row: {line}");
            ArtifactDef {
                id: columns[0],
                name: columns[1],
                layer: columns[2],
                rarity: Rarity::parse(&columns[3].to_ascii_lowercase()),
                is_relic: columns[4] == "1",
                min_prestige: columns[5].parse().expect("valid artifact prestige"),
                trophy: columns[6] == "1",
            }
        })
        .collect()
}

/// One artifact's authored presentation: its name, lore, and effect text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ArtifactCatalogEntry {
    pub id: String,
    pub name: String,
    pub layer: String,
    pub rarity: String,
    pub lore_text: String,
    pub is_relic: bool,
    /// `None` for a curio, which has no equip effect.
    pub effect: Option<String>,
    pub min_prestige: i64,
}

/// Every discoverable artifact with its lore and effect, in authored order.
/// The embedded snapshot is parsed once per process.
#[must_use]
pub fn artifact_catalog_entries() -> &'static [ArtifactCatalogEntry] {
    static CATALOG: OnceLock<Vec<ArtifactCatalogEntry>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("dig_artifact_catalog.json"))
            .unwrap_or_else(|error| panic!("invalid embedded Dig artifact catalog: {error}"))
    })
}

/// Readable name for a stored artifact id.
///
/// A catalog artifact uses its authored name. A pinnacle relic id
/// (`pinnacle:<base>:<suffix>:<stat>...`) reads as `<base> of <suffix>`, with a
/// legacy random-pool suffix re-derived from its stats, and with the stat
/// labels in parentheses when `with_stats` is set. Any other id is shown as
/// capitalized words rather than the raw id.
#[must_use]
pub fn artifact_display_label(artifact_id: &str, with_stats: bool) -> String {
    if let Some(entry) = artifact_catalog_entries()
        .iter()
        .find(|entry| entry.id == artifact_id)
    {
        return entry.name.clone();
    }
    if let Some(parts) = artifact_id
        .strip_prefix("pinnacle:")
        .map(|rest| rest.split(':').collect::<Vec<_>>())
        .filter(|parts| parts.len() >= 2)
    {
        use crate::dig_bosses::{PINNACLE_RELIC_STATS, pinnacle_suffix_from_stats};
        use cama_domain::dig_gear::PINNACLE_RELIC_SUFFIX_POOL;
        let stats = parts[2..]
            .iter()
            .filter_map(|id| PINNACLE_RELIC_STATS.iter().find(|stat| stat.id == *id))
            .collect::<Vec<_>>();
        let mut suffix = parts[1].to_owned();
        if !stats.is_empty()
            && (suffix.is_empty() || PINNACLE_RELIC_SUFFIX_POOL.contains(&parts[1]))
        {
            suffix =
                pinnacle_suffix_from_stats(&stats.iter().map(|stat| stat.id).collect::<Vec<_>>());
        }
        let mut label = if suffix.is_empty() {
            parts[0].to_owned()
        } else {
            format!("{} of {suffix}", parts[0])
        };
        if with_stats && !stats.is_empty() {
            let labels = stats.iter().map(|stat| stat.label).collect::<Vec<_>>();
            label.push_str(&format!(" ({})", labels.join(", ")));
        }
        return label;
    }
    let words = artifact_id
        .split(['_', ':'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        })
        .collect::<Vec<_>>();
    if words.is_empty() {
        "Unknown artifact".to_owned()
    } else {
        words.join(" ")
    }
}

pub trait LootEntropy {
    fn unit(&mut self) -> f64;
    fn advance(&mut self, minimum: i64, maximum: i64) -> i64;

    fn choose_index(&mut self, upper_bound: usize) -> usize {
        if upper_bound == 0 {
            return 0;
        }
        ((self.unit().clamp(0.0, 1.0 - f64::EPSILON) * upper_bound as f64) as usize)
            .min(upper_bound - 1)
    }
}

/// Dice that land on the given values, then on the plainest result.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug, Default)]
pub struct ScriptedLootEntropy {
    units: std::collections::VecDeque<f64>,
    advances: std::collections::VecDeque<i64>,
}

#[cfg(any(test, feature = "test-support"))]
impl ScriptedLootEntropy {
    #[must_use]
    pub fn new(
        units: impl IntoIterator<Item = f64>,
        advances: impl IntoIterator<Item = i64>,
    ) -> Self {
        Self {
            units: units.into_iter().collect(),
            advances: advances.into_iter().collect(),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl LootEntropy for ScriptedLootEntropy {
    fn unit(&mut self) -> f64 {
        self.units.pop_front().unwrap_or(0.99)
    }

    fn advance(&mut self, minimum: i64, maximum: i64) -> i64 {
        self.advances
            .pop_front()
            .unwrap_or(minimum)
            .clamp(minimum, maximum)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SeededLootEntropy {
    state: u64,
}

impl SeededLootEntropy {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.state;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }
}

impl EntropyPort for SeededLootEntropy {
    fn next_u64(&mut self) -> u64 {
        SeededLootEntropy::next_u64(self)
    }
}

impl LootEntropy for SeededLootEntropy {
    fn unit(&mut self) -> f64 {
        let numerator = self.next_u64() >> 11;
        numerator as f64 / (1_u64 << 53) as f64
    }

    fn advance(&mut self, minimum: i64, maximum: i64) -> i64 {
        let width = (maximum - minimum + 1).max(1) as u64;
        minimum + (self.next_u64() % width) as i64
    }
}

/// Every input to one dig's cave-in chance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaveInChanceRequest {
    pub base_layer: f64,
    pub route_bonus: f64,
    pub ascension_bonus: f64,
    pub curse_bonus: f64,
    pub weather_bonus: f64,
    pub corruption_bonus: f64,
    pub luminosity: i64,
    pub dark_adaptation: bool,
    pub dark_sight: bool,
    pub perk_reduction: f64,
    pub active_pickaxe_reduction: f64,
    pub active_buff_reduction: f64,
    pub smarts: i64,
    pub lantern: bool,
    pub crystal_compass: bool,
    pub prestige_multiplier: f64,
    pub overgrowth: bool,
    pub mana_hazard_modifier: f64,
    pub thick_skin: bool,
}

impl Default for CaveInChanceRequest {
    fn default() -> Self {
        Self {
            base_layer: 0.0,
            route_bonus: 0.0,
            ascension_bonus: 0.0,
            curse_bonus: 0.0,
            weather_bonus: 0.0,
            corruption_bonus: 0.0,
            luminosity: 100,
            dark_adaptation: false,
            dark_sight: false,
            perk_reduction: 0.0,
            active_pickaxe_reduction: 0.0,
            active_buff_reduction: 0.0,
            smarts: 0,
            lantern: false,
            crystal_compass: false,
            prestige_multiplier: 1.0,
            overgrowth: false,
            mana_hazard_modifier: 0.0,
            thick_skin: false,
        }
    }
}

impl CaveInChanceRequest {
    /// Resolve the live chance in the same order as Python.
    #[must_use]
    pub fn resolve(self) -> f64 {
        if self.thick_skin {
            return 0.0;
        }
        let luminosity_bonus = if self.dark_sight || self.luminosity >= 76 {
            0.0
        } else if self.luminosity >= 26 {
            if self.dark_adaptation { 0.0 } else { 0.08 }
        } else if self.luminosity >= 1 {
            0.20
        } else {
            0.35
        };
        let curse_bonus = self.curse_bonus.clamp(0.0, 0.10);
        let mut chance = self.base_layer
            + self.route_bonus
            + self.ascension_bonus
            + curse_bonus
            + self.weather_bonus
            + self.corruption_bonus
            + luminosity_bonus
            - self.perk_reduction
            - self.active_pickaxe_reduction
            - self.active_buff_reduction
            - (self.smarts.max(0) as f64 * 0.02);
        if self.lantern {
            chance *= 0.50;
        }
        if self.crystal_compass {
            chance *= 0.97;
        }
        chance *= self.prestige_multiplier.max(0.0);
        if self.overgrowth {
            chance *= 0.50;
        }
        // Mana applies after multiplicative hazard protections. Python
        // clamps this modifier before the ordinary 1% floor.
        (chance + self.mana_hazard_modifier)
            .clamp(0.0, 1.0)
            .max(0.01)
    }
}

#[cfg(test)]
mod cave_in_policy_tests {
    use super::CaveInChanceRequest;

    fn request(luminosity: i64) -> CaveInChanceRequest {
        CaveInChanceRequest {
            base_layer: 0.10,
            luminosity,
            ..CaveInChanceRequest::default()
        }
    }

    #[test]
    fn cave_in_policy_preserves_each_luminosity_band() {
        assert!((request(100).resolve() - 0.10).abs() < f64::EPSILON);
        assert!((request(76).resolve() - 0.10).abs() < f64::EPSILON);
        assert!((request(75).resolve() - 0.18).abs() < f64::EPSILON);
        assert!((request(26).resolve() - 0.18).abs() < f64::EPSILON);
        assert!((request(25).resolve() - 0.30).abs() < f64::EPSILON);
        assert!((request(0).resolve() - 0.45).abs() < f64::EPSILON);
    }

    #[test]
    fn cave_in_policy_dark_adaptation_only_cancels_dim_penalty() {
        let dim = CaveInChanceRequest {
            dark_adaptation: true,
            ..request(75)
        };
        let dark = CaveInChanceRequest {
            dark_adaptation: true,
            ..request(25)
        };
        assert!((dim.resolve() - 0.10).abs() < f64::EPSILON);
        assert!((dark.resolve() - 0.30).abs() < f64::EPSILON);
    }

    #[test]
    fn cave_in_policy_caps_curse_and_applies_mana_after_multipliers() {
        let capped = CaveInChanceRequest {
            curse_bonus: 0.50,
            lantern: true,
            mana_hazard_modifier: 0.01,
            ..request(100)
        };
        // (0.10 + 0.10) * .5 + .01 = .11.
        assert!((capped.resolve() - 0.11).abs() < f64::EPSILON);
        let negative = CaveInChanceRequest {
            curse_bonus: -0.50,
            ..request(100)
        };
        assert!((negative.resolve() - 0.10).abs() < f64::EPSILON);
    }
}

#[cfg(test)]
#[path = "dig_loot/tests.rs"]
mod tests;
