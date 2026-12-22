//! Discord- and database-independent policy for the core `/dig` loop.
//!
//! The live Dig runtime, reminders, and social actions share these typed
//! helpers for payout ordering, cooldowns, layers, and boss progression gates.

use std::collections::BTreeSet;

use cama_domain::dig_economy::scale_positive_dig_jc;
use cama_domain::dig_stats::{MinerStats, miner_stat_effects};

use crate::dig_bosses::{BOSS_BOUNDARIES, PINNACLE_DEPTH};
use crate::dig_event_threats::COOLDOWN_CURSE_CAP;
use crate::dig_tunnels::{mutation_effects, mutations_from_json};

pub const FREE_DIG_COOLDOWN_SECONDS: i64 = 3_600;
pub const PAID_DIG_COSTS_PER_DAY: [i64; 8] = [3, 5, 10, 20, 40, 60, 80, 100];
pub const FIRST_DIG_ADVANCE_RANGE: (i64, i64) = (3, 7);
pub const FIRST_DIG_JC_RANGE: (i64, i64) = (1, 5);
pub const MAIN_DIG_ADVANCE_CAP: i64 = 10;
pub const BOOSTED_DIG_ADVANCE_CAP: i64 = 20;
pub const BASE_DIG_JC_PAYOUT_CAP: i64 = 20;
pub const DIG_STREAK_JC_PAYOUT_CAP: i64 = 10;
pub const DIG_STARTING_STAT_POINTS: i64 = 5;
pub const MINER_RESPEC_COST: i64 = 50;
pub const SABOTAGE_COOLDOWN_SECONDS: i64 = 43_200;

/// Fixed-point denominator for composed Dig yield multipliers.
///
/// Python composes the live yield factors as floats and truncates the result
/// once when it converts the multiplied base roll to `int`. Keeping the
/// multiplier inputs in millionths lets the Rust policy preserve that order
/// without carrying binary floating-point rounding into the payout boundary.
pub const DIG_YIELD_MULTIPLIER_SCALE: i64 = 1_000_000;
/// Fixed-point denominator for authored reward and perk multipliers.
pub const DIG_REWARD_BASIS_POINTS: i64 = 10_000;

pub const MILESTONES: [(i64, i64); 9] = [
    (25, 3),
    (50, 6),
    (75, 12),
    (100, 20),
    (150, 30),
    (200, 50),
    (275, 80),
    (350, 100),
    (400, 150),
];

pub const STREAKS: [(i64, i64); 4] = [(3, 1), (7, 3), (14, 6), (30, 10)];

/// Apply a non-negative basis-point multiplier with Python's positive-value
/// floor (`int(amount * multiplier)`). The i128 numerator keeps large but
/// valid persisted amounts from overflowing before the authored truncation.
#[must_use]
fn scale_dig_reward_basis_points(amount: i64, basis_points: i64) -> i64 {
    if amount <= 0 || basis_points <= 0 {
        return 0;
    }
    let scaled =
        (i128::from(amount) * i128::from(basis_points)) / i128::from(DIG_REWARD_BASIS_POINTS);
    scaled.min(i128::from(i64::MAX)) as i64
}

/// Compose and apply one or more non-negative fixed-point yield factors.
///
/// The product is divided exactly once, after all factors have been applied,
/// matching Python's `int(base * factor_a * factor_b * ...)` behavior. An
/// empty factor list is an identity operation. Negative factors are treated
/// as zero because a generated positive Dig reward cannot become negative
/// through a yield multiplier.
#[must_use]
pub fn scale_dig_yield_once(amount: i64, multipliers_millionths: &[i64]) -> i64 {
    if amount <= 0 {
        return 0;
    }
    if multipliers_millionths.is_empty() {
        return amount;
    }

    let mut numerator = i128::from(amount);
    let mut denominator = 1_i128;
    for multiplier in multipliers_millionths {
        numerator = numerator.saturating_mul(i128::from((*multiplier).max(0)));
        denominator = denominator.saturating_mul(i128::from(DIG_YIELD_MULTIPLIER_SCALE));
    }

    (numerator / denominator).min(i128::from(i64::MAX)) as i64
}

pub fn scale_dig_minigame_jc(amount: i64, scale_millionths: i64) -> i64 {
    if amount == 0 {
        return 0;
    }
    let magnitude = ((i128::from(amount.unsigned_abs())
        .saturating_mul(i128::from(scale_millionths.max(0)))
        + i128::from(DIG_YIELD_MULTIPLIER_SCALE / 2))
        / i128::from(DIG_YIELD_MULTIPLIER_SCALE))
    .max(1)
    .min(i128::from(i64::MAX)) as i64;
    if amount > 0 { magnitude } else { -magnitude }
}

fn scale_dig_helltide_tax(amount: i64) -> i64 {
    let base = amount.max(0);
    let stronger = ((i128::from(base) * 11 + 5) / 10).min(i128::from(i64::MAX)) as i64;
    if base < 4 {
        stronger
    } else if stronger <= base {
        base.saturating_add(1)
    } else {
        stronger
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layer {
    pub name: &'static str,
    pub min_depth: i64,
    pub max_depth: Option<i64>,
    pub cave_in_chance: f64,
    pub jc_range: (i64, i64),
    pub advance_range: (i64, i64),
    pub luminosity_drain: i64,
}

pub const LAYERS: [Layer; 8] = [
    Layer::new("Dirt", 0, Some(25), 0.05, (0, 1), (1, 3), 0),
    Layer::new("Stone", 26, Some(50), 0.10, (0, 1), (1, 3), 0),
    Layer::new("Crystal", 51, Some(75), 0.18, (0, 2), (1, 2), 0),
    Layer::new("Magma", 76, Some(100), 0.25, (1, 3), (1, 2), 3),
    Layer::new("Abyss", 101, Some(150), 0.35, (1, 4), (1, 2), 5),
    Layer::new("Fungal Depths", 151, Some(200), 0.40, (1, 5), (1, 2), 2),
    Layer::new("Frozen Core", 201, Some(275), 0.45, (2, 4), (1, 2), 7),
    Layer::new("The Hollow", 276, None, 0.50, (2, 6), (1, 1), 10),
];

impl Layer {
    const fn new(
        name: &'static str,
        min_depth: i64,
        max_depth: Option<i64>,
        cave_in_chance: f64,
        jc_range: (i64, i64),
        advance_range: (i64, i64),
        luminosity_drain: i64,
    ) -> Self {
        Self {
            name,
            min_depth,
            max_depth,
            cave_in_chance,
            jc_range,
            advance_range,
            luminosity_drain,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PickaxeTier {
    pub name: &'static str,
    pub advance_bonus: i64,
    pub depth_required: i64,
    pub jc_cost: i64,
    pub prestige_required: i64,
}

pub const PICKAXE_TIERS: [PickaxeTier; 8] = [
    PickaxeTier::new("Wooden", 0, 0, 0, 0),
    PickaxeTier::new("Stone", 1, 25, 15, 0),
    PickaxeTier::new("Iron", 1, 50, 50, 0),
    PickaxeTier::new("Diamond", 2, 75, 150, 0),
    PickaxeTier::new("Obsidian", 3, 100, 300, 1),
    PickaxeTier::new("Stormrend", 3, 150, 450, 2),
    PickaxeTier::new("Frostforged", 3, 200, 600, 3),
    PickaxeTier::new("Void-Touched", 4, 275, 1_200, 5),
];

impl PickaxeTier {
    const fn new(
        name: &'static str,
        advance_bonus: i64,
        depth_required: i64,
        jc_cost: i64,
        prestige_required: i64,
    ) -> Self {
        Self {
            name,
            advance_bonus,
            depth_required,
            jc_cost,
            prestige_required,
        }
    }
}

#[must_use]
pub fn layer_at(depth: i64) -> Layer {
    LAYERS
        .iter()
        .rev()
        .find(|layer| depth >= layer.min_depth)
        .copied()
        .unwrap_or(LAYERS[0])
}

#[must_use]
pub fn prestige_cave_in_multiplier(prestige_level: i64) -> f64 {
    0.9 + prestige_level.max(0) as f64 * 0.03
}

#[must_use]
pub fn paid_dig_cost(paid_count: usize, stamina: i64, ascension_markup: f64) -> i64 {
    let base = PAID_DIG_COSTS_PER_DAY[paid_count.min(PAID_DIG_COSTS_PER_DAY.len() - 1)];
    let marked_up = (base as f64 * (1.0 + ascension_markup.max(0.0))) as i64;
    let effects = miner_stat_effects(
        MinerStats::new(0, 0, stamina.max(0), 0)
            .expect("normalized stamina and survival are non-negative"),
    );
    ((marked_up as f64 * effects.paid_cost_multiplier) as i64).max(1)
}

/// The free-Dig cooldown in seconds.
///
/// This is the single definition shared by the live Dig gate, Dig reminders,
/// and helper previews, so a reminder can never fire before the gate opens.
/// A slower-cooldown injury replaces the base (and any Restless bonus),
/// stamina scales the base, an active curse's capped cooldown penalty
/// multiplies the result, and mana reduction subtracts last. Malformed legacy
/// JSON is deliberately fail-soft because this runs on every Dig request.
#[must_use]
pub fn effective_dig_cooldown(
    stat_stamina: i64,
    mutations_json: Option<&str>,
    injury_state_json: Option<&str>,
    temp_curse_json: Option<&str>,
    mana_reduction_seconds: i64,
) -> i64 {
    let restless_bonus = mutation_effects(&mutations_from_json(mutations_json))
        .get("cooldown_bonus_seconds")
        .and_then(|effect| effect.number())
        .unwrap_or(0.0)
        .max(0.0) as i64;
    let before_stamina = if json_type_is(injury_state_json, "slower_cooldown") {
        6 * 3_600
    } else {
        FREE_DIG_COOLDOWN_SECONDS.saturating_add(restless_bonus)
    };
    let effects = miner_stat_effects(
        MinerStats::new(0, 0, stat_stamina.max(0), 0)
            .expect("normalized stamina and survival are non-negative"),
    );
    let after_stamina = (before_stamina as f64 * effects.cooldown_multiplier) as i64;
    let cursed = (after_stamina.max(1) as f64
        * (1.0 + active_curse_cooldown_penalty(temp_curse_json))) as i64;
    cursed.saturating_sub(mana_reduction_seconds.max(0)).max(0)
}

/// The capped cooldown penalty of a still-active curse; `0.0` when absent,
/// expired, or malformed. Reads the canonical `effect` key and the legacy
/// `effects` spelling.
fn active_curse_cooldown_penalty(raw: Option<&str>) -> f64 {
    let Some(value) = raw.and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
    else {
        return 0.0;
    };
    if value
        .get("digs_remaining")
        .and_then(serde_json::Value::as_i64)
        .is_none_or(|remaining| remaining <= 0)
    {
        return 0.0;
    }
    value
        .get("effect")
        .or_else(|| value.get("effects"))
        .and_then(|effect| effect.get("cooldown_penalty"))
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, COOLDOWN_CURSE_CAP)
}

fn json_type_is(raw: Option<&str>, expected: &str) -> bool {
    raw.and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .is_some_and(|value| {
            value.get("type").and_then(serde_json::Value::as_str) == Some(expected)
        })
}

#[must_use]
pub fn cooldown_remaining(last_dig_at: Option<i64>, now: i64, duration: i64) -> i64 {
    last_dig_at.map_or(0, |last| (duration - (now - last)).max(0))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MinerAllocation {
    pub strength: i64,
    pub smarts: i64,
    pub stamina: i64,
    pub survival: i64,
    pub stat_points: i64,
}

impl Default for MinerAllocation {
    fn default() -> Self {
        Self {
            strength: 0,
            smarts: 0,
            stamina: 0,
            survival: 0,
            stat_points: DIG_STARTING_STAT_POINTS,
        }
    }
}

#[must_use]
pub fn sanitize_backstory(value: &str, max_chars: usize) -> String {
    value
        .replace('@', "(at)")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

#[must_use]
pub fn dig_advance_cap(stats: MinerAllocation, dynamite: bool, depth_charge: bool) -> i64 {
    let stat_effects = miner_stat_effects(
        MinerStats::new(stats.strength, stats.smarts, stats.stamina, stats.survival)
            .expect("miner allocations are non-negative"),
    );
    if stat_effects.advance_min_bonus > 0
        || stat_effects.advance_max_bonus > 0
        || dynamite
        || depth_charge
    {
        BOOSTED_DIG_ADVANCE_CAP
    } else {
        MAIN_DIG_ADVANCE_CAP
    }
}

#[must_use]
pub fn capped_advance(raw: i64, stats: MinerAllocation, dynamite: bool, depth_charge: bool) -> i64 {
    raw.max(0)
        .min(dig_advance_cap(stats, dynamite, depth_charge))
}

#[must_use]
pub fn next_undefeated_boss(defeated: &BTreeSet<i64>) -> Option<i64> {
    BOSS_BOUNDARIES
        .into_iter()
        .chain([PINNACLE_DEPTH])
        .map(i64::from)
        .find(|boundary| !defeated.contains(boundary))
}

/// Boundaries whose persisted status is `defeated`, read from raw
/// `boss_progress` JSON. Both the legacy flat (`"25":"defeated"`) and nested
/// (`"25":{"status":"defeated"}`) shapes count; invalid or non-object JSON
/// reads as empty, so the gate parks at the first boss.
#[must_use]
pub fn defeated_boundaries_from_json(raw: &str) -> BTreeSet<i64> {
    let mut defeated = BTreeSet::new();
    if let Ok(serde_json::Value::Object(progress)) = serde_json::from_str::<serde_json::Value>(raw)
    {
        for (boundary, value) in progress {
            let status = value
                .as_str()
                .or_else(|| value.get("status").and_then(serde_json::Value::as_str));
            if status == Some("defeated")
                && let Ok(boundary) = boundary.parse::<i64>()
            {
                defeated.insert(boundary);
            }
        }
    }
    defeated
}

/// Boss-progress entry key marking that the player just fought or retreated
/// from this boss. The next committed Dig is a breather: it still stops at
/// `boundary - 1` but never opens the encounter, and it clears the mark, so a
/// boss can never be engaged on two digs in a row.
pub const BOSS_REST_PENDING_KEY: &str = "rest_pending";

/// Whether the entry for `boundary` in raw `boss_progress` JSON carries the
/// post-fight breather mark.
#[must_use]
pub fn boss_rest_pending_from_json(raw: &str, boundary: i64) -> bool {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|progress| {
            progress
                .get(boundary.to_string())
                .and_then(|entry| entry.get(BOSS_REST_PENDING_KEY))
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(false)
}

/// Raw `boss_progress` JSON with every breather mark removed, or `None` when
/// there was nothing to clear (so an unmarked tunnel is written back byte for
/// byte).
#[must_use]
pub fn clear_boss_rest_json(raw: &str) -> Option<String> {
    let serde_json::Value::Object(mut progress) = serde_json::from_str(raw).ok()? else {
        return None;
    };
    let mut cleared = false;
    for entry in progress.values_mut() {
        if let Some(entry) = entry.as_object_mut() {
            cleared |= entry.remove(BOSS_REST_PENDING_KEY).is_some();
        }
    }
    cleared.then(|| serde_json::Value::Object(progress).to_string())
}

/// The boss a tunnel at `depth` is parked on: the next undefeated boundary
/// once the head is within one block of it. This is the single rule every
/// "which boss am I at" reader must share with [`apply_boss_gate`].
#[must_use]
pub fn parked_boss_boundary(depth: i64, defeated: &BTreeSet<i64>) -> Option<i64> {
    next_undefeated_boss(defeated).filter(|boundary| depth >= boundary - 1)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdvanceResult {
    pub advance: i64,
    pub depth_after: i64,
    pub boss_encounter: Option<i64>,
}

#[must_use]
pub fn apply_boss_gate(
    depth: i64,
    requested_advance: i64,
    defeated: &BTreeSet<i64>,
) -> AdvanceResult {
    let Some(boundary) = next_undefeated_boss(defeated) else {
        return AdvanceResult {
            advance: requested_advance.max(0),
            depth_after: depth + requested_advance.max(0),
            boss_encounter: None,
        };
    };
    if depth >= boundary - 1 {
        return AdvanceResult {
            advance: 0,
            depth_after: depth,
            boss_encounter: Some(boundary),
        };
    }
    if depth + requested_advance >= boundary {
        let advance = boundary - 1 - depth;
        return AdvanceResult {
            advance,
            depth_after: boundary - 1,
            boss_encounter: Some(boundary),
        };
    }
    AdvanceResult {
        advance: requested_advance.max(0),
        depth_after: depth + requested_advance.max(0),
        boss_encounter: None,
    }
}

/// The part of a tunnel one dig changes, and what decides how far it goes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TunnelState {
    pub depth: i64,
    pub max_depth: i64,
    pub balance: i64,
    pub total_digs: i64,
    pub last_dig_at: Option<i64>,
    pub stats: MinerAllocation,
    pub defeated_bosses: BTreeSet<i64>,
    /// The next boss was fought or retreated from on the previous action, so
    /// this Dig stops short of it without opening the encounter.
    pub boss_resting: bool,
}

/// What a dig rolled, before the payout rules.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DigOutcomeInput {
    pub advance: i64,
    /// Loot after every yield factor and flat bonus, before the payout cap.
    pub base_jc: i64,
    /// Not implied by `cave_in_loss`: a grappling hook can absorb every block
    /// of a cave-in.
    pub cave_in: bool,
    pub cave_in_loss: i64,
    pub dynamite: bool,
    pub depth_charge: bool,
    /// A temporary yield buff lifts the payout cap by the same factor.
    pub yield_buff_multiplier_millionths: i64,
    pub overgrowth_bonus: i64,
    /// The daily economy event's multiplier.
    pub economy_reward_multiplier_basis_points: i64,
    /// Deployment-wide scale for minigame rewards.
    pub minigame_jc_delta_scale_millionths: i64,
    pub streak_bonus: i64,
    pub streak_bonus_multiplier_basis_points: i64,
    /// Applied to each crossed milestone, floored one by one.
    pub milestone_multiplier_basis_points: i64,
    /// Withheld after the economy event and before Helltide.
    pub mana_yield_tax: i64,
    pub helltide_tax: i64,
    /// Authored events and pet work are not clipped to the advance cap.
    pub authored_event: bool,
    /// Share of the profit withheld for outstanding bankruptcy games.
    pub bankruptcy_withheld_rate: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DigOutcome {
    pub advance: i64,
    pub depth_after: i64,
    pub gross_jc: i64,
    pub economy_adjusted_jc: i64,
    pub jc_earned: i64,
    pub milestone_bonus: i64,
    pub streak_bonus: i64,
    pub mana_yield_tax: i64,
    pub bankruptcy_penalty: i64,
    pub cave_in: bool,
    pub boss_encounter: Option<i64>,
}

/// Move the tunnel by one dig and pay out what it earned.
pub fn apply_dig_outcome(state: &mut TunnelState, input: DigOutcomeInput, now: i64) -> DigOutcome {
    let old_max_depth = state.max_depth;
    let (advance, depth_after, boss_encounter) = if input.cave_in {
        (0, (state.depth - input.cave_in_loss).max(0), None)
    } else {
        let raw = if input.authored_event {
            input.advance.max(0)
        } else {
            capped_advance(
                input.advance,
                state.stats,
                input.dynamite,
                input.depth_charge,
            )
        };
        let gated = apply_boss_gate(state.depth, raw, &state.defeated_bosses);
        let encounter = gated.boss_encounter.filter(|_| !state.boss_resting);
        (gated.advance, gated.depth_after, encounter)
    };
    state.depth = depth_after;
    state.max_depth = state.max_depth.max(depth_after);
    state.total_digs += 1;
    state.last_dig_at = Some(now);

    let payout_cap = scale_dig_yield_once(
        BASE_DIG_JC_PAYOUT_CAP,
        &[input.yield_buff_multiplier_millionths],
    );
    let (milestone_bonus, streak_bonus) = if input.cave_in {
        (0, 0)
    } else {
        (
            MILESTONES
                .iter()
                .filter(|(depth, _)| old_max_depth < *depth && state.max_depth >= *depth)
                .map(|(_, bonus)| {
                    scale_dig_reward_basis_points(*bonus, input.milestone_multiplier_basis_points)
                })
                .sum(),
            scale_dig_reward_basis_points(
                input.streak_bonus,
                input.streak_bonus_multiplier_basis_points,
            )
            .min(DIG_STREAK_JC_PAYOUT_CAP),
        )
    };
    let gross_jc = scale_dig_minigame_jc(
        input.base_jc.clamp(0, payout_cap) + milestone_bonus + streak_bonus,
        input.minigame_jc_delta_scale_millionths,
    );
    // The daily economy event rounds half up on a whole amount, unlike the
    // floor used for yield and perk factors.
    let apply_economy = |amount: i64| {
        let numerator = i128::from(amount.max(0)).saturating_mul(i128::from(
            input.economy_reward_multiplier_basis_points.max(0),
        ));
        ((numerator + i128::from(DIG_REWARD_BASIS_POINTS / 2))
            / i128::from(DIG_REWARD_BASIS_POINTS))
        .min(i128::from(i64::MAX)) as i64
    };
    // Cave-in salvage takes the economy event before the positive scale and is
    // never taxed by Helltide. An ordinary dig takes it last, Overgrowth
    // included.
    let (economy_adjusted_jc, positive_jc, helltide_tax) = if input.cave_in {
        let adjusted = apply_economy(gross_jc);
        (adjusted, scale_positive_dig_jc(adjusted), 0)
    } else {
        let adjusted = apply_economy(
            scale_positive_dig_jc(gross_jc).saturating_add(input.overgrowth_bonus.max(0)),
        );
        (
            adjusted,
            adjusted,
            scale_dig_helltide_tax(input.helltide_tax),
        )
    };
    let mana_yield_tax = input.mana_yield_tax.clamp(0, positive_jc);
    let profit = (positive_jc - mana_yield_tax)
        .saturating_sub(helltide_tax)
        .max(0);
    // Truncate the withheld share, not the kept one, so a 1 JC reward survives.
    let bankruptcy_penalty = (profit as f64 * input.bankruptcy_withheld_rate) as i64;
    let jc_earned = profit - bankruptcy_penalty;
    state.balance += jc_earned;

    DigOutcome {
        advance,
        depth_after,
        gross_jc,
        economy_adjusted_jc,
        jc_earned,
        milestone_bonus,
        streak_bonus,
        mana_yield_tax,
        bankruptcy_penalty,
        cave_in: input.cave_in,
        boss_encounter,
    }
}

/// Open a tunnel with its first dig, which cannot cave in and is exempt from
/// every tax. Returns the JC earned.
pub fn apply_first_dig(
    state: &mut TunnelState,
    advance: i64,
    daily_adjusted_jc: i64,
    now: i64,
) -> i64 {
    let jc_earned = scale_positive_dig_jc(daily_adjusted_jc.max(0));
    state.depth = advance;
    state.max_depth = advance;
    state.total_digs = 1;
    state.last_dig_at = Some(now);
    state.balance += jc_earned;
    jc_earned
}

#[must_use]
pub fn streak_bonus(days: i64) -> i64 {
    STREAKS
        .iter()
        .filter(|(threshold, _)| days >= *threshold)
        .map(|(_, bonus)| *bonus)
        .max()
        .unwrap_or(0)
        .min(DIG_STREAK_JC_PAYOUT_CAP)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LuminosityLevel {
    Bright,
    Dim,
    Dark,
    PitchBlack,
}

#[must_use]
pub fn luminosity_level(luminosity: i64) -> LuminosityLevel {
    match luminosity.clamp(0, 100) {
        76.. => LuminosityLevel::Bright,
        26..=75 => LuminosityLevel::Dim,
        1..=25 => LuminosityLevel::Dark,
        _ => LuminosityLevel::PitchBlack,
    }
}

#[cfg(test)]
#[path = "dig_service/tests.rs"]
mod tests;
