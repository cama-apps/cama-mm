//! Pure policy for daily economy events: the Pacific-day calendar, the event
//! catalog, and the severity and effect math.
//!
//! Nothing here opens SQLite or Discord. [`crate::economy_event_sqlite`]
//! applies this policy to the live database.

use cama_db::economy_event_repository::{
    BalanceSheet, EventDirection, EventEffects, SurfaceVolumes,
};
use cama_domain::formatting::format_grouped;
use chrono::{Duration, NaiveDate, NaiveDateTime, TimeZone, Timelike};
use chrono_tz::America::Los_Angeles;
use thiserror::Error;

pub(crate) const SECOND_ANNOUNCEMENT_DELAY_SECONDS: i64 = 12 * 60 * 60;
const SEVERITY_INTENSITY: [f64; 5] = [0.5, 1.0, 1.5, 2.25, 3.0];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EventTemplate {
    pub name: &'static str,
    pub hero: &'static str,
    pub direction: EventDirection,
    pub flavor: &'static str,
    pub ability_icon_slug: &'static str,
    pub reward_step: f64,
    pub gamba_win_step: f64,
    pub gamba_loss_step: f64,
    pub bet_step: f64,
    pub prediction_payout_step: f64,
    pub spread_step: i32,
    pub reserve_release_step: f64,
    pub wallet_burn_step: f64,
}

impl EventTemplate {
    #[must_use]
    pub fn ability_icon_url(self) -> String {
        format!(
            "https://cdn.cloudflare.steamstatic.com/apps/dota2/images/dota_react/abilities/{}.png",
            self.ability_icon_slug
        )
    }
}

pub const EVENT_CATALOG: [EventTemplate; 15] = [
    EventTemplate {
        name: "Ravage",
        hero: "Tidehunter",
        direction: EventDirection::Deflationary,
        flavor: "A tidal shock tears through every corner of the Jopacoin economy.",
        ability_icon_slug: "tidehunter_ravage",
        reward_step: -0.08,
        gamba_win_step: -0.03,
        gamba_loss_step: 0.04,
        bet_step: -0.015,
        prediction_payout_step: -0.005,
        spread_step: 1,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Black Hole",
        hero: "Enigma",
        direction: EventDirection::Deflationary,
        flavor: "Liquidity is dragged toward a singularity and refuses to escape.",
        ability_icon_slug: "enigma_black_hole",
        reward_step: -0.05,
        gamba_win_step: -0.04,
        gamba_loss_step: 0.08,
        bet_step: -0.02,
        prediction_payout_step: -0.008,
        spread_step: 2,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Doom",
        hero: "Doom",
        direction: EventDirection::Deflationary,
        flavor: "The server's opt-in rewards have been marked for destruction.",
        ability_icon_slug: "doom_bringer_doom",
        reward_step: -0.15,
        gamba_win_step: -0.08,
        gamba_loss_step: 0.10,
        bet_step: -0.025,
        prediction_payout_step: -0.01,
        spread_step: 1,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Echo Slam",
        hero: "Earthshaker",
        direction: EventDirection::Deflationary,
        flavor: "Every transaction makes the next shock hit harder.",
        ability_icon_slug: "earthshaker_echo_slam",
        reward_step: -0.07,
        gamba_win_step: -0.04,
        gamba_loss_step: 0.12,
        bet_step: -0.015,
        prediction_payout_step: -0.005,
        spread_step: 1,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Reaper's Scythe",
        hero: "Necrophos",
        direction: EventDirection::Deflationary,
        flavor: "Large voluntary risks now carry a much sharper edge.",
        ability_icon_slug: "necrolyte_reapers_scythe",
        reward_step: -0.04,
        gamba_win_step: -0.10,
        gamba_loss_step: 0.14,
        bet_step: -0.035,
        prediction_payout_step: -0.012,
        spread_step: 1,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Global Silence",
        hero: "Silencer",
        direction: EventDirection::Deflationary,
        flavor: "Bonus rewards vanish and market makers fall quiet.",
        ability_icon_slug: "silencer_global_silence",
        reward_step: -0.12,
        gamba_win_step: -0.03,
        gamba_loss_step: 0.0,
        bet_step: -0.01,
        prediction_payout_step: 0.0,
        spread_step: 2,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Sanity's Eclipse",
        hero: "Outworld Destroyer",
        direction: EventDirection::Deflationary,
        flavor: "A rare hard shock erases a thin layer of exposed liquidity.",
        ability_icon_slug: "obsidian_destroyer_sanity_eclipse",
        reward_step: -0.05,
        gamba_win_step: -0.03,
        gamba_loss_step: 0.0,
        bet_step: -0.01,
        prediction_payout_step: -0.005,
        spread_step: 1,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0005,
    },
    EventTemplate {
        name: "Chronosphere",
        hero: "Faceless Void",
        direction: EventDirection::Neutral,
        flavor: "Time stops around the order books while the wider economy catches up.",
        ability_icon_slug: "faceless_void_chronosphere",
        reward_step: 0.0,
        gamba_win_step: 0.0,
        gamba_loss_step: 0.0,
        bet_step: 0.0,
        prediction_payout_step: 0.0,
        spread_step: 2,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Song of the Siren",
        hero: "Naga Siren",
        direction: EventDirection::Neutral,
        flavor: "Volatility sleeps; both upside and downside soften for a day.",
        ability_icon_slug: "naga_siren_song_of_the_siren",
        reward_step: 0.0,
        gamba_win_step: -0.04,
        gamba_loss_step: -0.04,
        bet_step: 0.0,
        prediction_payout_step: 0.0,
        spread_step: 1,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Sunder",
        hero: "Terrorblade",
        direction: EventDirection::Neutral,
        flavor: "Wallet and Reserve liquidity trade places without changing supply.",
        ability_icon_slug: "terrorblade_sunder",
        reward_step: 0.0,
        gamba_win_step: 0.0,
        gamba_loss_step: 0.0,
        bet_step: 0.0,
        prediction_payout_step: 0.0,
        spread_step: 0,
        reserve_release_step: 0.002,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Hand of God",
        hero: "Chen",
        direction: EventDirection::Boon,
        flavor: "The Reserve opens and every voluntary economy surface receives aid.",
        ability_icon_slug: "chen_hand_of_god",
        reward_step: 0.05,
        gamba_win_step: 0.05,
        gamba_loss_step: -0.04,
        bet_step: 0.015,
        prediction_payout_step: 0.005,
        spread_step: -1,
        reserve_release_step: 0.004,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Guardian Angel",
        hero: "Omniknight",
        direction: EventDirection::Boon,
        flavor: "Losses are softened and market liquidity receives divine protection.",
        ability_icon_slug: "omniknight_guardian_angel",
        reward_step: 0.03,
        gamba_win_step: 0.03,
        gamba_loss_step: -0.08,
        bet_step: 0.01,
        prediction_payout_step: 0.004,
        spread_step: -1,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Reincarnation",
        hero: "Wraith King",
        direction: EventDirection::Boon,
        flavor: "Defeated wagers rise again with part of their value restored.",
        ability_icon_slug: "skeleton_king_reincarnation",
        reward_step: 0.04,
        gamba_win_step: 0.06,
        gamba_loss_step: -0.10,
        bet_step: 0.015,
        prediction_payout_step: 0.006,
        spread_step: -1,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Stampede",
        hero: "Centaur Warrunner",
        direction: EventDirection::Boon,
        flavor: "Activity surges and liquidity charges into every open market.",
        ability_icon_slug: "centaur_stampede",
        reward_step: 0.10,
        gamba_win_step: 0.04,
        gamba_loss_step: -0.03,
        bet_step: 0.02,
        prediction_payout_step: 0.005,
        spread_step: -1,
        reserve_release_step: 0.0,
        wallet_burn_step: 0.0,
    },
    EventTemplate {
        name: "Supernova",
        hero: "Phoenix",
        direction: EventDirection::Boon,
        flavor: "Reserve liquidity is reborn as a burst of server-wide economic heat.",
        ability_icon_slug: "phoenix_supernova",
        reward_step: 0.08,
        gamba_win_step: 0.07,
        gamba_loss_step: -0.05,
        bet_step: 0.02,
        prediction_payout_step: 0.008,
        spread_step: -1,
        reserve_release_step: 0.006,
        wallet_burn_step: 0.0,
    },
];

#[must_use]
pub fn apply_reward_multiplier(amount: i64, multiplier: f64) -> i64 {
    if amount <= 0 {
        return amount;
    }
    (((amount as f64 * multiplier) + 0.5) as i64).max(0)
}

#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum EconomyEventError {
    #[error("invalid event date: {0}")]
    InvalidEventDate(String),
    #[error("timestamp is outside chrono's supported range: {0}")]
    InvalidTimestamp(i64),
}

/// The day's pick from a shortlist of `upper` templates.
///
/// Python parity: `random.Random(int.from_bytes(sha256(f"{guild}:{date}")
/// .digest()[:8], "big")).choice(shortlist)`. Any other generator would change
/// the announced event and its applied multipliers.
pub(crate) fn shortlist_index(guild_id: i64, event_date: &str, upper: usize) -> usize {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{guild_id}:{event_date}").as_bytes());
    let seed = u64::from_be_bytes(digest[..8].try_into().expect("SHA-256 yields 32 bytes"));
    crate::python_random::PythonRandom::from_u64_seed(seed).randbelow(upper)
}

#[derive(Clone, Debug)]
pub struct EconomyEventConfig {
    pub enabled: bool,
    pub normal_annual_rate: f64,
    pub lookback_days: i64,
    pub max_wallet_burn_pct: f64,
    pub trigger_hour_local: u8,
}

impl Default for EconomyEventConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            normal_annual_rate: 0.05,
            lookback_days: 7,
            max_wallet_burn_pct: 0.0025,
            trigger_hour_local: 10,
        }
    }
}

impl EconomyEventConfig {
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.normal_annual_rate = if self.normal_annual_rate.is_finite() {
            self.normal_annual_rate.max(-0.99)
        } else {
            Self::default().normal_annual_rate
        };
        self.lookback_days = self.lookback_days.max(1);
        self.max_wallet_burn_pct = self.max_wallet_burn_pct.clamp(0.0, 0.05);
        self.trigger_hour_local = self.trigger_hour_local.min(23);
        self
    }

    pub fn event_date_for_timestamp(&self, timestamp: i64) -> Result<String, EconomyEventError> {
        let local = pacific_local(timestamp)?;
        let mut date = local.date();
        if local.hour() < u32::from(self.trigger_hour_local) {
            date -= Duration::days(1);
        }
        Ok(date.format("%Y-%m-%d").to_string())
    }

    pub fn event_window(&self, event_date: &str) -> Result<(i64, i64), EconomyEventError> {
        let date = parse_event_date(event_date)?;
        let start = pacific_timestamp(date, self.trigger_hour_local)?;
        let end = pacific_timestamp(
            date.checked_add_signed(Duration::days(1))
                .ok_or_else(|| EconomyEventError::InvalidEventDate(event_date.to_owned()))?,
            self.trigger_hour_local,
        )?;
        Ok((start, end))
    }

    pub fn seconds_until_next_trigger(&self, now: i64) -> Result<i64, EconomyEventError> {
        let local = pacific_local(now)?;
        let mut date = local.date();
        let mut next = pacific_timestamp(date, self.trigger_hour_local)?;
        if now >= next {
            date = date
                .checked_add_signed(Duration::days(1))
                .ok_or(EconomyEventError::InvalidTimestamp(now))?;
            next = pacific_timestamp(date, self.trigger_hour_local)?;
        }
        Ok((next - now).max(0))
    }

    /// Whether the Pacific-local daily trigger has not happened yet.
    pub fn is_before_daily_trigger(&self, now: i64) -> Result<bool, EconomyEventError> {
        Ok(pacific_local(now)?.hour() < u32::from(self.trigger_hour_local))
    }

    #[must_use]
    pub(crate) fn effects_for(
        &self,
        template: EventTemplate,
        severity: u8,
        balance_sheet: &BalanceSheet,
    ) -> EventEffects {
        let severity = severity.clamp(1, 5);
        let intensity = SEVERITY_INTENSITY[usize::from(severity - 1)];
        let multiplier =
            |step: f64, low: f64, high: f64| round_to((1.0 + step * intensity).clamp(low, high), 4);
        let available = balance_sheet.reserve_available.max(0);
        let wallet_burn_rate = (template.wallet_burn_step * intensity)
            .max(0.0)
            .min(self.max_wallet_burn_pct);
        let release_pct = (template.reserve_release_step * intensity).max(0.0);
        EventEffects {
            reward_multiplier: multiplier(template.reward_step, 0.25, 2.0),
            gamba_win_multiplier: multiplier(template.gamba_win_step, 0.25, 2.0),
            gamba_loss_multiplier: multiplier(template.gamba_loss_step, 0.25, 2.0),
            bet_payout_multiplier: multiplier(template.bet_step, 0.5, 1.5),
            prediction_payout_multiplier: multiplier(template.prediction_payout_step, 0.9, 1.1),
            prediction_depth_multiplier: 1.0,
            prediction_spread_ticks_delta: (f64::from(template.spread_step) * intensity)
                .round_ties_even() as i64,
            reserve_burn_jc: 0,
            reserve_release_jc: (available as f64 * release_pct) as i64,
            wallet_burn_rate: round_to(wallet_burn_rate, 6),
            wallet_burn_jc: 0,
            wallet_collection_jc: 0,
            reserve_voting_disabled: template.direction == EventDirection::Deflationary
                && severity >= 3,
        }
    }
}

pub(crate) fn daily_target_correction(
    anchor_stock: i64,
    target_period_rate: f64,
    observed_change: i64,
    elapsed_days: f64,
) -> i64 {
    let target_change = (anchor_stock as f64 * target_period_rate).round_ties_even() as i128;
    let difference = target_change.saturating_sub(i128::from(observed_change));
    (difference as f64 / elapsed_days).round_ties_even() as i64
}

#[must_use]
pub(crate) fn band_for_weekly_deviation(weekly_deviation: f64) -> (EventDirection, u8) {
    let magnitude = weekly_deviation.abs();
    if magnitude <= 0.05 {
        return (EventDirection::Neutral, 1);
    }
    let direction = if weekly_deviation > 0.0 {
        EventDirection::Deflationary
    } else {
        EventDirection::Boon
    };
    let severity = if magnitude <= 0.10 {
        1
    } else if magnitude <= 0.20 {
        2
    } else if magnitude <= 0.40 {
        3
    } else if magnitude <= 0.80 {
        4
    } else {
        5
    };
    (direction, severity)
}

#[must_use]
pub(crate) fn estimate_effect(effects: &EventEffects, volumes: &SurfaceVolumes) -> i64 {
    let mut expected = 0.0;
    expected += volumes.reward_credits * (effects.reward_multiplier - 1.0);
    expected += volumes.gamba_credits * (effects.gamba_win_multiplier - 1.0);
    expected += volumes.bet_payouts * (effects.bet_payout_multiplier - 1.0);
    expected += volumes.prediction_payouts * (effects.prediction_payout_multiplier - 1.0);
    expected.round_ties_even() as i64
}

#[must_use]
pub(crate) fn announcement_text(
    template: EventTemplate,
    severity: u8,
    effects: &EventEffects,
    required_effect: i64,
    observed_daily_flow: i64,
) -> String {
    let mut lines = vec![template.flavor.to_owned()];
    if effects.reserve_release_jc != 0 {
        lines.push(format!(
            "The Jopa Reserve releases **{} JC**.",
            format_grouped(effects.reserve_release_jc)
        ));
    }
    if effects.wallet_burn_rate != 0.0 {
        lines.push(format!(
            "Positive wallets contribute **{:.2}%** to the Jopa Reserve.",
            effects.wallet_burn_rate * 100.0
        ));
    }
    if effects.reward_multiplier != 1.0 {
        lines.push(format!(
            "Generated rewards (dig, trivia, and mana): **{:+.0}%**.",
            (effects.reward_multiplier - 1.0) * 100.0
        ));
    }
    if effects.gamba_win_multiplier != 1.0 || effects.gamba_loss_multiplier != 1.0 {
        lines.push(format!(
            "Gamba wins: **{:+.0}%**; losses: **{:+.0}%**.",
            (effects.gamba_win_multiplier - 1.0) * 100.0,
            (effects.gamba_loss_multiplier - 1.0) * 100.0
        ));
    }
    if effects.bet_payout_multiplier != 1.0 {
        lines.push(format!(
            "Placed-bet payouts resolving today: **{:+.1}%**.",
            (effects.bet_payout_multiplier - 1.0) * 100.0
        ));
    }
    let prediction_payout = (effects.prediction_payout_multiplier - 1.0) * 100.0;
    let mut prediction_parts = Vec::new();
    if prediction_payout != 0.0 {
        prediction_parts.push(format!("resolution **{prediction_payout:+.1}%**"));
    }
    if effects.prediction_spread_ticks_delta != 0 {
        prediction_parts.push(format!(
            "spread **{:+} ticks**",
            effects.prediction_spread_ticks_delta
        ));
    }
    if !prediction_parts.is_empty() {
        lines.push(format!(
            "Prediction markets: {}.",
            prediction_parts.join(", ")
        ));
    }
    lines.push(format!(
        "Observed 7-day stock movement: **{} JC/day**.",
        format_signed_integer(observed_daily_flow)
    ));
    lines.push(format!(
        "Today's target correction: **{} JC**.",
        format_signed_integer(required_effect)
    ));
    if severity == 5 {
        lines.push("**Aghanim's Scepter intensity is active.**".into());
    }
    lines.join("\n")
}

fn parse_event_date(value: &str) -> Result<NaiveDate, EconomyEventError> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map_err(|_| EconomyEventError::InvalidEventDate(value.to_owned()))
}

/// The instant of a Los Angeles wall-clock hour. An hour skipped by the
/// spring-forward jump reads as the instant one hour later; an hour repeated
/// by the fall-back reads as its first occurrence.
fn pacific_timestamp(date: NaiveDate, hour: u8) -> Result<i64, EconomyEventError> {
    let local = date
        .and_hms_opt(u32::from(hour), 0, 0)
        .ok_or_else(|| EconomyEventError::InvalidEventDate(date.to_string()))?;
    Los_Angeles
        .from_local_datetime(&local)
        .earliest()
        .or_else(|| {
            Los_Angeles
                .from_local_datetime(&(local + Duration::hours(1)))
                .earliest()
        })
        .map(|instant| instant.timestamp())
        .ok_or_else(|| EconomyEventError::InvalidEventDate(date.to_string()))
}

fn pacific_local(timestamp: i64) -> Result<NaiveDateTime, EconomyEventError> {
    chrono::DateTime::from_timestamp(timestamp, 0)
        .map(|utc| utc.with_timezone(&Los_Angeles).naive_local())
        .ok_or(EconomyEventError::InvalidTimestamp(timestamp))
}

fn round_to(value: f64, decimals: usize) -> f64 {
    // Python parity: CPython's `round(value, n)` rounds the exact binary
    // value; the previous scale-then-`round_ties_even` introduced its own
    // rounding at `value * 10^n` and flipped severity multipliers by 1e-4.
    cama_domain::formatting::python_round_decimals(value, decimals)
}

fn format_signed_integer(value: i64) -> String {
    if value >= 0 {
        format!("+{}", format_grouped(value))
    } else {
        format_grouped(value)
    }
}

#[cfg(test)]
mod tests;
