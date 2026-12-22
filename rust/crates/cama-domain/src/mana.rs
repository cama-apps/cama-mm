//! Pure mana-color effects and cross-system modifier policies.
//!
//! Persistence and Discord service lookup stay outside this module.

use std::fmt;

use chrono::{DateTime, NaiveDate, TimeZone, Timelike, Utc};
use chrono_tz::America::Los_Angeles;

/// Wall-clock hour in America/Los_Angeles at which the mana day rolls over.
pub const MANA_DAY_RESET_HOUR: u32 = 4;

fn mana_day_date(timestamp: i64) -> NaiveDate {
    let local = DateTime::<Utc>::from_timestamp(timestamp, 0)
        .unwrap_or_default()
        .with_timezone(&Los_Angeles);
    let date = local.date_naive();
    if local.hour() < MANA_DAY_RESET_HOUR {
        date.pred_opt().unwrap_or(date)
    } else {
        date
    }
}

/// The `YYYY-MM-DD` mana day containing a Unix timestamp.
///
/// Mana days roll over at 4 AM America/Los_Angeles wall-clock time and follow
/// daylight-saving time. Every writer and reader of a mana `assigned_date`
/// must use this label. It is deliberately not the fixed UTC-8 game day in
/// [`crate::game_date`], which never moves for daylight-saving time.
/// A timestamp chrono cannot represent counts as the Unix epoch.
#[must_use]
pub fn mana_day_label_at(timestamp: i64) -> String {
    mana_day_date(timestamp).format("%Y-%m-%d").to_string()
}

/// The Unix timestamp at which the mana day containing `timestamp` began.
#[must_use]
pub fn mana_day_start_at(timestamp: i64) -> i64 {
    let start = mana_day_date(timestamp)
        .and_hms_opt(MANA_DAY_RESET_HOUR, 0, 0)
        .expect("4 AM is a valid time of day");
    Los_Angeles
        .from_local_datetime(&start)
        .earliest()
        .expect("daylight-saving changes in Los Angeles never skip 4 AM")
        .timestamp()
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Land {
    Island,
    Mountain,
    Forest,
    Plains,
    Swamp,
}

impl Land {
    pub const ORDERED: [Self; 5] = [
        Self::Island,
        Self::Mountain,
        Self::Forest,
        Self::Plains,
        Self::Swamp,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Island => "Island",
            Self::Mountain => "Mountain",
            Self::Forest => "Forest",
            Self::Plains => "Plains",
            Self::Swamp => "Swamp",
        }
    }

    #[must_use]
    pub const fn color(self) -> &'static str {
        match self {
            Self::Island => "Blue",
            Self::Mountain => "Red",
            Self::Forest => "Green",
            Self::Plains => "White",
            Self::Swamp => "Black",
        }
    }

    #[must_use]
    pub const fn emoji(self) -> &'static str {
        match self {
            Self::Island => "🏝️",
            Self::Mountain => "⛰️",
            Self::Forest => "🌲",
            Self::Plains => "🌾",
            Self::Swamp => "🌿",
        }
    }

    #[must_use]
    pub const fn embed_color(self) -> u32 {
        match self {
            Self::Island => 0x34_98_DB,
            Self::Mountain => 0xE7_4C_3C,
            Self::Forest => 0x27_AE_60,
            Self::Plains => 0xF5_F5_DC,
            Self::Swamp => 0x2C_3E_50,
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "Island" => Some(Self::Island),
            "Mountain" => Some(Self::Mountain),
            "Forest" => Some(Self::Forest),
            "Plains" => Some(Self::Plains),
            "Swamp" => Some(Self::Swamp),
            _ => None,
        }
    }
}

impl fmt::Display for Land {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// Everything one player's active mana changes. The default is no mana.
#[derive(Clone, Debug, PartialEq)]
pub struct ManaEffects {
    pub land: Option<Land>,

    // Red (Mountain).
    pub red_10x_leverage: bool,
    pub red_bomb_pot_ante: i64,
    pub red_roll_cost: i64,
    pub red_roll_jackpot: i64,

    // Blue (Island).
    pub blue_gamba_scrying: bool,
    pub blue_gamba_reduction: f64,
    pub blue_cashback_rate: f64,
    pub blue_tax_rate: f64,

    // Green (Forest).
    pub green_steady_bonus: i64,
    pub green_gain_cap: Option<i64>,
    pub green_bankrupt_penalty: i64,
    pub green_max_wheel_win: i64,

    // White (Plains).
    pub plains_guardian_aura: bool,
    pub plains_guardian_cooldown_key: String,
    pub plains_max_wheel_win: Option<i64>,
    pub plains_tip_fee_rate: Option<f64>,
    pub plains_tithe_rate: f64,

    // Black (Swamp).
    pub swamp_siphon: bool,
    pub swamp_self_tax: i64,
    pub swamp_bankruptcy_games: i64,

    // Dig-specific effects.
    pub dig_yield_variance: f64,
    pub dig_hazard_modifier: f64,
    pub dig_durability_bonus_ticks: i64,
    pub dig_dynamite_overyield_chance: f64,
    pub dig_paid_cost_modifier_pct: f64,
    pub dig_cooldown_reduction_seconds: i64,
    pub dig_paid_refund_on_caveins: f64,

    // Boss-combat effects shared with the older mana mechanics.
    pub boss_damage_variance_modifier: f64,
    pub boss_durability_refund_rate: f64,
    pub boss_durability_prevention_rate: f64,

    // Match betting, predictions, shop, and trivia.
    pub match_bet_steady_bonus: i64,
    pub pred_fee_discount_rate: f64,
    pub pred_steady_bonus: i64,
    pub shop_info_discount_rate: f64,
    pub shop_consumable_discount_rate: f64,
    pub trivia_streak_bonus: i64,
    pub trivia_payout_multiplier: f64,
    pub trivia_hint_bonus: i64,

    // Loan and bankruptcy mechanics.
    pub loan_fee_mult: f64,
    pub loan_limit_mult: f64,
    pub bankruptcy_games_reduction: i64,

    // Sabotage and social PvP.
    pub sabotage_cost_mult: f64,
    pub sabotage_steal_depth_pct: f64,
    pub sabotage_reveal_attacker: bool,
    pub sabotage_passive_recovery: bool,

    // Boss combat.
    pub boss_damage_mult: f64,
    pub boss_dynamite_damage_mult: f64,
    pub boss_hp_mult: f64,
    pub boss_loot_mult: f64,
    pub boss_reveal_hp: bool,
    pub boss_no_crit_against: bool,

    // Roll, wheel, and prediction extras.
    pub roll_loss_refund_rate: f64,
    pub roll_critfail_halved: bool,
    pub pred_profit_cap_mult: f64,
    pub pred_leverage_allowed: bool,

    // Layer-weather combinations.
    pub weather_combo_storm_cooldown_mult: f64,
    pub weather_combo_sunny_yield_mult: f64,
    pub weather_combo_fog_hazard_mult: f64,
    pub weather_combo_heat_dynamite_extra_chains: i64,
    pub weather_combo_rain_recovery_mult: f64,
}

impl Default for ManaEffects {
    fn default() -> Self {
        Self {
            land: None,
            red_10x_leverage: false,
            red_bomb_pot_ante: 10,
            red_roll_cost: 1,
            red_roll_jackpot: 20,
            blue_gamba_scrying: false,
            blue_gamba_reduction: 0.0,
            blue_cashback_rate: 0.0,
            blue_tax_rate: 0.0,
            green_steady_bonus: 0,
            green_gain_cap: None,
            green_bankrupt_penalty: -100,
            green_max_wheel_win: 100,
            plains_guardian_aura: false,
            plains_guardian_cooldown_key: "plains_guardian".to_owned(),
            plains_max_wheel_win: None,
            plains_tip_fee_rate: None,
            plains_tithe_rate: 0.0,
            swamp_siphon: false,
            swamp_self_tax: 0,
            swamp_bankruptcy_games: 5,
            dig_yield_variance: 0.0,
            dig_hazard_modifier: 0.0,
            dig_durability_bonus_ticks: 0,
            dig_dynamite_overyield_chance: 0.0,
            dig_paid_cost_modifier_pct: 0.0,
            dig_cooldown_reduction_seconds: 0,
            dig_paid_refund_on_caveins: 0.0,
            boss_damage_variance_modifier: 0.0,
            boss_durability_refund_rate: 0.0,
            boss_durability_prevention_rate: 0.0,
            match_bet_steady_bonus: 0,
            pred_fee_discount_rate: 0.0,
            pred_steady_bonus: 0,
            shop_info_discount_rate: 0.0,
            shop_consumable_discount_rate: 0.0,
            trivia_streak_bonus: 0,
            trivia_payout_multiplier: 1.0,
            trivia_hint_bonus: 0,
            loan_fee_mult: 1.0,
            loan_limit_mult: 1.0,
            bankruptcy_games_reduction: 0,
            sabotage_cost_mult: 1.0,
            sabotage_steal_depth_pct: 0.0,
            sabotage_reveal_attacker: false,
            sabotage_passive_recovery: false,
            boss_damage_mult: 1.0,
            boss_dynamite_damage_mult: 1.0,
            boss_hp_mult: 1.0,
            boss_loot_mult: 1.0,
            boss_reveal_hp: false,
            boss_no_crit_against: false,
            roll_loss_refund_rate: 0.0,
            roll_critfail_halved: false,
            pred_profit_cap_mult: 1.0,
            pred_leverage_allowed: false,
            weather_combo_storm_cooldown_mult: 1.0,
            weather_combo_sunny_yield_mult: 1.0,
            weather_combo_fog_hazard_mult: 1.0,
            weather_combo_heat_dynamite_extra_chains: 0,
            weather_combo_rain_recovery_mult: 1.0,
        }
    }
}

impl ManaEffects {
    #[must_use]
    pub fn for_land(land: Land) -> Self {
        let base = Self {
            land: Some(land),
            ..Self::default()
        };
        match land {
            Land::Mountain => Self {
                red_10x_leverage: true,
                red_bomb_pot_ante: 30,
                red_roll_cost: 2,
                red_roll_jackpot: 40,
                dig_yield_variance: 0.15,
                dig_hazard_modifier: 0.01,
                dig_dynamite_overyield_chance: 0.10,
                dig_paid_cost_modifier_pct: -0.05,
                boss_damage_variance_modifier: 0.15,
                boss_dynamite_damage_mult: 1.5,
                trivia_payout_multiplier: 1.5,
                sabotage_cost_mult: 0.5,
                pred_leverage_allowed: true,
                weather_combo_heat_dynamite_extra_chains: 2,
                ..base
            },
            Land::Island => Self {
                blue_gamba_scrying: true,
                blue_gamba_reduction: 0.25,
                blue_cashback_rate: 0.05,
                blue_tax_rate: 0.055,
                dig_paid_refund_on_caveins: 0.5,
                boss_durability_refund_rate: 0.25,
                boss_reveal_hp: true,
                pred_fee_discount_rate: 0.05,
                shop_info_discount_rate: 0.10,
                trivia_hint_bonus: 1,
                sabotage_reveal_attacker: true,
                roll_loss_refund_rate: 0.25,
                weather_combo_storm_cooldown_mult: 0.5,
                ..base
            },
            Land::Forest => Self {
                green_steady_bonus: 1,
                green_gain_cap: Some(50),
                green_bankrupt_penalty: -50,
                green_max_wheel_win: 60,
                dig_hazard_modifier: -0.01,
                dig_durability_bonus_ticks: 1,
                dig_cooldown_reduction_seconds: 30,
                boss_damage_variance_modifier: -0.10,
                boss_no_crit_against: true,
                match_bet_steady_bonus: 1,
                pred_steady_bonus: 1,
                pred_profit_cap_mult: 2.0,
                shop_consumable_discount_rate: 0.05,
                trivia_streak_bonus: 1,
                sabotage_passive_recovery: true,
                weather_combo_rain_recovery_mult: 2.0,
                ..base
            },
            Land::Plains => Self {
                plains_guardian_aura: true,
                plains_max_wheel_win: Some(50),
                plains_tip_fee_rate: Some(0.0),
                plains_tithe_rate: 0.05,
                boss_durability_prevention_rate: 0.25,
                boss_damage_mult: 1.20,
                loan_fee_mult: 0.5,
                bankruptcy_games_reduction: 1,
                weather_combo_sunny_yield_mult: 1.10,
                ..base
            },
            Land::Swamp => Self {
                swamp_siphon: true,
                swamp_self_tax: 2,
                swamp_bankruptcy_games: 3,
                dig_hazard_modifier: 0.01,
                loan_fee_mult: 1.5,
                loan_limit_mult: 2.0,
                sabotage_steal_depth_pct: 0.25,
                boss_hp_mult: 1.30,
                boss_loot_mult: 1.25,
                roll_critfail_halved: true,
                weather_combo_fog_hazard_mult: 0.5,
                ..base
            },
        }
    }
}

/// The active land's emoji, or nothing without mana.
#[must_use]
pub fn format_mana_badge(effects: &ManaEffects) -> &'static str {
    effects.land.map_or("", Land::emoji)
}

/// Mana-adjusted loan terms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoanModifiers {
    pub fee_rate: f64,
    pub limit: i64,
}

/// Apply active mana to the base loan fee and limit.
#[must_use]
pub fn apply_loan_modifiers(
    effects: &ManaEffects,
    base_fee_rate: f64,
    base_limit: i64,
) -> LoanModifiers {
    if effects.land.is_none() {
        return LoanModifiers {
            fee_rate: base_fee_rate,
            limit: base_limit,
        };
    }

    LoanModifiers {
        fee_rate: (base_fee_rate * effects.loan_fee_mult).max(0.0),
        limit: ((base_limit as f64 * effects.loan_limit_mult) as i64).max(1),
    }
}

/// Mana-adjusted sabotage inputs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SabotageModifiers {
    pub cost: i64,
    pub steal_depth_pct: f64,
}

/// Apply active mana to an attacker's sabotage cost and steal depth.
#[must_use]
pub fn apply_sabotage_modifiers(effects: &ManaEffects, base_cost: i64) -> SabotageModifiers {
    if effects.land.is_none() {
        return SabotageModifiers {
            cost: base_cost,
            steal_depth_pct: 0.0,
        };
    }

    SabotageModifiers {
        cost: ((base_cost as f64 * effects.sabotage_cost_mult) as i64).max(1),
        steal_depth_pct: effects.sabotage_steal_depth_pct,
    }
}

/// One weather-layer interaction result.  Defaults are identity modifiers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeatherComboModifiers {
    pub cooldown_mult: f64,
    pub yield_mult: f64,
    pub hazard_mult: f64,
    pub dynamite_extra_chains: i64,
    pub recovery_mult: f64,
    pub applied: bool,
}

impl Default for WeatherComboModifiers {
    fn default() -> Self {
        Self {
            cooldown_mult: 1.0,
            yield_mult: 1.0,
            hazard_mult: 1.0,
            dynamite_extra_chains: 0,
            recovery_mult: 1.0,
            applied: false,
        }
    }
}

/// Return the active weather/color combination, if any.
#[must_use]
pub fn weather_combo_modifiers(
    effects: &ManaEffects,
    weather: Option<&str>,
) -> WeatherComboModifiers {
    let Some(land) = effects.land else {
        return WeatherComboModifiers::default();
    };
    let Some(weather) = weather else {
        return WeatherComboModifiers::default();
    };

    let mut result = WeatherComboModifiers::default();
    match (weather.to_lowercase().as_str(), land) {
        ("storm", Land::Island) => {
            result.cooldown_mult = effects.weather_combo_storm_cooldown_mult;
            result.applied = true;
        }
        ("sunny", Land::Plains) => {
            result.yield_mult = effects.weather_combo_sunny_yield_mult;
            result.applied = true;
        }
        ("fog", Land::Swamp) => {
            result.hazard_mult = effects.weather_combo_fog_hazard_mult;
            result.applied = true;
        }
        ("heat", Land::Mountain) => {
            result.dynamite_extra_chains = effects.weather_combo_heat_dynamite_extra_chains;
            result.applied = true;
        }
        ("rain", Land::Forest) => {
            result.recovery_mult = effects.weather_combo_rain_recovery_mult;
            result.applied = true;
        }
        _ => {}
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{
        Land, ManaEffects, apply_loan_modifiers, apply_sabotage_modifiers, format_mana_badge,
        weather_combo_modifiers,
    };

    fn utc(text: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(text)
            .expect("valid RFC 3339 instant")
            .timestamp()
    }

    #[test]
    fn mana_day_rolls_at_four_am_los_angeles_in_summer_and_winter() {
        use super::{mana_day_label_at, mana_day_start_at};
        // 03:59 / 04:00 PDT (UTC-7).
        assert_eq!(mana_day_label_at(utc("2026-07-18T10:59:59Z")), "2026-07-17");
        assert_eq!(mana_day_label_at(utc("2026-07-18T11:00:00Z")), "2026-07-18");
        assert_eq!(
            mana_day_start_at(utc("2026-07-18T11:30:00Z")),
            utc("2026-07-18T11:00:00Z")
        );
        // 03:59 / 04:00 PST (UTC-8).
        assert_eq!(mana_day_label_at(utc("2026-01-15T11:59:59Z")), "2026-01-14");
        assert_eq!(mana_day_label_at(utc("2026-01-15T12:00:00Z")), "2026-01-15");
        assert_eq!(
            mana_day_start_at(utc("2026-01-15T11:00:00Z")),
            utc("2026-01-14T12:00:00Z")
        );
    }

    #[test]
    fn mana_day_follows_daylight_saving_transitions() {
        use super::{mana_day_label_at, mana_day_start_at};
        // Spring forward, 2026-03-08: 02:00 PST becomes 03:00 PDT. At 03:30
        // PDT the day still belongs to Saturday, which began at 04:00 PST.
        let spring_early = utc("2026-03-08T10:30:00Z");
        assert_eq!(mana_day_label_at(spring_early), "2026-03-07");
        assert_eq!(mana_day_start_at(spring_early), utc("2026-03-07T12:00:00Z"));
        let spring_day = utc("2026-03-08T11:00:00Z");
        assert_eq!(mana_day_label_at(spring_day), "2026-03-08");
        assert_eq!(mana_day_start_at(spring_day), spring_day);
        // Fall back, 2026-11-01: 02:00 PDT becomes 01:00 PST. Saturday began at
        // 04:00 PDT and lasts 25 hours; Sunday begins at 04:00 PST.
        let fall_early = utc("2026-11-01T11:30:00Z");
        assert_eq!(mana_day_label_at(fall_early), "2026-10-31");
        assert_eq!(mana_day_start_at(fall_early), utc("2026-10-31T11:00:00Z"));
        let fall_day = utc("2026-11-01T12:00:00Z");
        assert_eq!(mana_day_label_at(fall_day), "2026-11-01");
        assert_eq!(mana_day_start_at(fall_day), fall_day);
    }

    #[test]
    fn mana_day_and_game_day_differ_only_in_the_daylight_hour() {
        use super::mana_day_label_at;
        use crate::game_date::game_date_for_timestamp;
        // 04:30 PDT is 03:30 in the fixed UTC-8 game clock: the mana day has
        // rolled, the game day has not.
        let summer = utc("2026-07-18T11:30:00Z");
        assert_eq!(mana_day_label_at(summer), "2026-07-18");
        assert_eq!(
            game_date_for_timestamp(summer as f64).expect("game day"),
            "2026-07-17"
        );
        // In winter both clocks are UTC-8 and agree.
        let winter = utc("2026-01-15T12:30:00Z");
        assert_eq!(mana_day_label_at(winter), "2026-01-15");
        assert_eq!(
            game_date_for_timestamp(winter as f64).expect("game day"),
            "2026-01-15"
        );
    }

    #[test]
    fn test_loan_modifiers_per_color_white_plains_0_5_1_0() {
        let effects = ManaEffects::for_land(Land::Plains);

        assert_eq!(effects.loan_fee_mult, 0.5);
        assert_eq!(effects.loan_limit_mult, 1.0);
    }

    #[test]
    fn test_loan_modifiers_per_color_black_swamp_1_5_2_0() {
        let effects = ManaEffects::for_land(Land::Swamp);

        assert_eq!(effects.loan_fee_mult, 1.5);
        assert_eq!(effects.loan_limit_mult, 2.0);
    }

    #[test]
    fn test_loan_modifiers_per_color_red_mountain_1_0_1_0() {
        let effects = ManaEffects::for_land(Land::Mountain);

        assert_eq!(effects.loan_fee_mult, 1.0);
        assert_eq!(effects.loan_limit_mult, 1.0);
    }

    #[test]
    fn test_loan_modifiers_per_color_blue_island_1_0_1_0() {
        let effects = ManaEffects::for_land(Land::Island);

        assert_eq!(effects.loan_fee_mult, 1.0);
        assert_eq!(effects.loan_limit_mult, 1.0);
    }

    #[test]
    fn test_loan_modifiers_per_color_green_forest_1_0_1_0() {
        let effects = ManaEffects::for_land(Land::Forest);

        assert_eq!(effects.loan_fee_mult, 1.0);
        assert_eq!(effects.loan_limit_mult, 1.0);
    }

    #[test]
    fn test_sabotage_modifiers_per_color() {
        let red = ManaEffects::for_land(Land::Mountain);
        let black = ManaEffects::for_land(Land::Swamp);
        let white = ManaEffects::for_land(Land::Plains);
        let blue = ManaEffects::for_land(Land::Island);
        let green = ManaEffects::for_land(Land::Forest);

        assert_eq!(red.sabotage_cost_mult, 0.5);
        assert_eq!(black.sabotage_steal_depth_pct, 0.25);
        assert!(white.plains_guardian_aura);
        assert!(blue.sabotage_reveal_attacker);
        assert!(green.sabotage_passive_recovery);
    }

    #[test]
    fn test_boss_combat_modifiers_per_color() {
        let white = ManaEffects::for_land(Land::Plains);
        let black = ManaEffects::for_land(Land::Swamp);
        let red = ManaEffects::for_land(Land::Mountain);
        let blue = ManaEffects::for_land(Land::Island);
        let green = ManaEffects::for_land(Land::Forest);

        assert_eq!(white.boss_damage_mult, 1.20);
        assert_eq!(black.boss_hp_mult, 1.30);
        assert_eq!(black.boss_loot_mult, 1.25);
        assert_eq!(red.boss_dynamite_damage_mult, 1.5);
        assert!(blue.boss_reveal_hp);
        assert!(green.boss_no_crit_against);
    }

    #[test]
    fn test_weather_combo_per_color() {
        let blue = ManaEffects::for_land(Land::Island);
        let white = ManaEffects::for_land(Land::Plains);
        let black = ManaEffects::for_land(Land::Swamp);
        let red = ManaEffects::for_land(Land::Mountain);
        let green = ManaEffects::for_land(Land::Forest);

        assert_eq!(blue.weather_combo_storm_cooldown_mult, 0.5);
        assert_eq!(white.weather_combo_sunny_yield_mult, 1.10);
        assert_eq!(black.weather_combo_fog_hazard_mult, 0.5);
        assert_eq!(red.weather_combo_heat_dynamite_extra_chains, 2);
        assert_eq!(green.weather_combo_rain_recovery_mult, 2.0);
    }

    #[test]
    fn test_no_color_is_all_defaults() {
        let effects = ManaEffects::default();

        assert_eq!(effects.loan_fee_mult, 1.0);
        assert_eq!(effects.sabotage_cost_mult, 1.0);
        assert_eq!(effects.boss_damage_mult, 1.0);
        assert_eq!(effects.weather_combo_storm_cooldown_mult, 1.0);
    }

    #[test]
    fn test_apply_loan_modifiers_white() {
        let effects = ManaEffects::for_land(Land::Plains);
        let result = apply_loan_modifiers(&effects, 0.20, 100);

        assert!((result.fee_rate - 0.10).abs() < f64::EPSILON);
        assert_eq!(result.limit, 100);
    }

    #[test]
    fn test_apply_loan_modifiers_black_doubles_limit() {
        let effects = ManaEffects::for_land(Land::Swamp);
        let result = apply_loan_modifiers(&effects, 0.20, 100);

        assert!((result.fee_rate - 0.30).abs() < 1e-12);
        assert_eq!(result.limit, 200);
    }

    #[test]
    fn test_apply_loan_modifiers_no_color_passthrough() {
        let effects = ManaEffects::default();
        let result = apply_loan_modifiers(&effects, 0.20, 100);

        assert_eq!(result.fee_rate, 0.20);
        assert_eq!(result.limit, 100);
    }

    #[test]
    fn test_apply_sabotage_modifiers_red_halves_cost() {
        let effects = ManaEffects::for_land(Land::Mountain);
        let result = apply_sabotage_modifiers(&effects, 10);

        assert_eq!(result.cost, 5);
        assert_eq!(result.steal_depth_pct, 0.0);
    }

    #[test]
    fn test_apply_sabotage_modifiers_black_skim() {
        let effects = ManaEffects::for_land(Land::Swamp);
        let result = apply_sabotage_modifiers(&effects, 10);

        assert_eq!(result.cost, 10);
        assert_eq!(result.steal_depth_pct, 0.25);
    }

    #[test]
    fn test_get_weather_combo_modifiers_storm_blue_cooldown() {
        let effects = ManaEffects::for_land(Land::Island);
        let result = weather_combo_modifiers(&effects, Some("storm"));

        assert!(result.applied);
        assert_eq!(result.cooldown_mult, 0.5);
    }

    #[test]
    fn test_get_weather_combo_modifiers_sunny_white_yield() {
        let effects = ManaEffects::for_land(Land::Plains);
        let result = weather_combo_modifiers(&effects, Some("sunny"));

        assert!(result.applied);
        assert_eq!(result.yield_mult, 1.10);
    }

    #[test]
    fn test_get_weather_combo_modifiers_mismatch_no_op() {
        let effects = ManaEffects::for_land(Land::Plains);
        let result = weather_combo_modifiers(&effects, Some("storm"));

        assert!(!result.applied);
        assert_eq!(result.cooldown_mult, 1.0);
        assert_eq!(result.yield_mult, 1.0);
    }

    #[test]
    fn test_get_weather_combo_modifiers_no_weather() {
        let effects = ManaEffects::for_land(Land::Island);
        let result = weather_combo_modifiers(&effects, None);

        assert!(!result.applied);
    }

    #[test]
    fn badge_is_the_land_emoji_or_empty() {
        assert_eq!(format_mana_badge(&ManaEffects::default()), "");
        for land in Land::ORDERED {
            assert_eq!(
                format_mana_badge(&ManaEffects::for_land(land)),
                land.emoji()
            );
        }
    }

    #[test]
    fn land_names_round_trip() {
        for land in Land::ORDERED {
            assert_eq!(Land::from_name(land.name()), Some(land));
        }
        assert_eq!(Land::from_name("Atlantis"), None);
    }

    #[test]
    fn test_default_effects() {
        let effects = ManaEffects::default();
        assert_eq!(effects.land, None);
        assert!(!effects.red_10x_leverage);
        assert!(!effects.blue_gamba_scrying);
        assert_eq!(effects.green_steady_bonus, 0);
        assert_eq!(effects.green_gain_cap, None);
        assert!(!effects.plains_guardian_aura);
        assert_eq!(effects.plains_max_wheel_win, None);
        assert_eq!(effects.plains_tip_fee_rate, None);
        assert!(!effects.swamp_siphon);
        assert_eq!(effects.swamp_self_tax, 0);
        assert_eq!(effects.swamp_bankruptcy_games, 5);
    }

    #[test]
    fn test_red_effects() {
        let effects = ManaEffects::for_land(Land::Mountain);
        assert_eq!(effects.land, Some(Land::Mountain));
        assert!(effects.red_10x_leverage);
        assert_eq!(effects.red_bomb_pot_ante, 30);
        assert_eq!(effects.red_roll_cost, 2);
        assert_eq!(effects.red_roll_jackpot, 40);
    }

    #[test]
    fn test_blue_effects() {
        let effects = ManaEffects::for_land(Land::Island);
        assert_eq!(effects.land, Some(Land::Island));
        assert!(effects.blue_gamba_scrying);
        assert_eq!(effects.blue_gamba_reduction, 0.25);
        assert_eq!(effects.blue_cashback_rate, 0.05);
        assert_eq!(effects.blue_tax_rate, 0.055);
    }

    #[test]
    fn test_green_effects() {
        let effects = ManaEffects::for_land(Land::Forest);
        assert_eq!(effects.land, Some(Land::Forest));
        assert_eq!(effects.green_steady_bonus, 1);
        assert_eq!(effects.green_gain_cap, Some(50));
        assert_eq!(effects.green_bankrupt_penalty, -50);
        assert_eq!(effects.green_max_wheel_win, 60);
    }

    #[test]
    fn test_white_effects() {
        let effects = ManaEffects::for_land(Land::Plains);
        assert_eq!(effects.land, Some(Land::Plains));
        assert!(effects.plains_guardian_aura);
        assert_eq!(effects.plains_max_wheel_win, Some(50));
        assert_eq!(effects.plains_tip_fee_rate, Some(0.0));
        assert_eq!(effects.plains_tithe_rate, 0.05);
    }

    #[test]
    fn test_black_effects() {
        let effects = ManaEffects::for_land(Land::Swamp);
        assert_eq!(effects.land, Some(Land::Swamp));
        assert!(effects.swamp_siphon);
        assert_eq!(effects.swamp_self_tax, 2);
        assert_eq!(effects.swamp_bankruptcy_games, 3);
    }

    #[test]
    fn test_red_new_fields() {
        let effects = ManaEffects::for_land(Land::Mountain);
        assert!(effects.dig_yield_variance > 0.0);
        assert!(effects.dig_dynamite_overyield_chance > 0.0);
        assert!(effects.dig_paid_cost_modifier_pct < 0.0);
        assert!(effects.boss_damage_variance_modifier > 0.0);
        assert!(effects.trivia_payout_multiplier > 1.0);
    }

    #[test]
    fn test_blue_new_fields() {
        let effects = ManaEffects::for_land(Land::Island);
        assert!(effects.dig_paid_refund_on_caveins > 0.0);
        assert!(effects.boss_durability_refund_rate > 0.0);
        assert!(effects.pred_fee_discount_rate > 0.0);
        assert!(effects.shop_info_discount_rate > 0.0);
        assert!(effects.trivia_hint_bonus > 0);
    }

    #[test]
    fn test_green_new_fields() {
        let effects = ManaEffects::for_land(Land::Forest);
        assert!(effects.dig_hazard_modifier < 0.0);
        assert!(effects.dig_durability_bonus_ticks > 0);
        assert!(effects.dig_cooldown_reduction_seconds > 0);
        assert!(effects.boss_damage_variance_modifier < 0.0);
        assert!(effects.match_bet_steady_bonus > 0);
        assert!(effects.pred_steady_bonus > 0);
        assert!(effects.shop_consumable_discount_rate > 0.0);
        assert!(effects.trivia_streak_bonus > 0);
    }

    #[test]
    fn test_white_new_fields() {
        let effects = ManaEffects::for_land(Land::Plains);
        assert!(effects.boss_durability_prevention_rate > 0.0);
        assert_eq!(effects.plains_tithe_rate, 0.05);
    }

    #[test]
    fn test_black_new_fields() {
        let effects = ManaEffects::for_land(Land::Swamp);
        assert!(effects.dig_hazard_modifier > 0.0);
    }

    #[test]
    fn test_red_does_not_activate_other_colors() {
        let effects = ManaEffects::for_land(Land::Mountain);
        assert!(!effects.blue_gamba_scrying);
        assert_eq!(effects.green_steady_bonus, 0);
        assert!(!effects.plains_guardian_aura);
        assert!(!effects.swamp_siphon);
    }

    #[test]
    fn test_default_non_color_fields_unchanged() {
        let effects = ManaEffects::for_land(Land::Island);
        assert!(!effects.red_10x_leverage);
        assert_eq!(effects.red_roll_cost, 1);
        assert_eq!(effects.green_gain_cap, None);
        assert_eq!(effects.swamp_bankruptcy_games, 5);
    }
}
