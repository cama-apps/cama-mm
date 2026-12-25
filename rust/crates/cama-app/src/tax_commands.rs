//! Discord-independent Tax Man command policy and adapter ports.
//!
//! Read models are typed, privileged commands gate
//! before touching their ports, and every enforcement mutation is a single
//! atomic port call so an eventual adapter cannot accidentally split a money
//! movement from its ledger/audit record.

use std::collections::BTreeMap;

use cama_domain::discord_content::{UNKNOWN_PLAYER, readable_player_name};
use cama_domain::economy_scaling::DEFAULT_MINIGAME_JC_DELTA_SCALE;
use cama_domain::embed_safety::{
    DESCRIPTION_LIMIT, EmbedModel, FIELD_VALUE_LIMIT, add_lines_field, truncate_field,
};
use cama_domain::formatting::{
    capitalize, collapse_whitespace, format_grouped, format_grouped_signed,
    format_grouped_unsigned, format_jc, format_signed_jc,
};
use cama_domain::permissions::{PermissionContext, has_admin_permission, has_tax_man_permission};

use crate::vanity_tax_service::{VanityEligibility, VanityTaxService};

pub const LEDGER_MAX_LIMIT: usize = 25;
pub const LEDGER_MAX_PAGE: usize = 10_000;
pub const PLAYER_LEDGER_DEFAULT_LIMIT: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaxEmbed {
    pub model: EmbedModel,
    pub thumbnail_url: Option<String>,
    pub color: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EconomyEffects {
    pub reward_multiplier: f64,
    pub gamba_win_multiplier: f64,
    pub gamba_loss_multiplier: f64,
    pub bet_payout_multiplier: f64,
    pub prediction_payout_multiplier: f64,
    /// Retained in the typed wire model. Legacy Python rows normalize this to
    /// one before presentation, so the public card intentionally omits it.
    pub prediction_depth_multiplier: f64,
    pub prediction_spread_ticks_delta: i32,
    pub reserve_voting_disabled: Option<bool>,
    pub reserve_burn_jc: i64,
    pub wallet_burn_jc: i64,
    pub wallet_collection_jc: i64,
    pub reserve_release_jc: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EconomyDirection {
    Deflationary,
    Boon,
    Neutral,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EconomyEvent {
    pub name: String,
    pub severity: u8,
    pub direction: EconomyDirection,
    pub announcement: String,
    pub effects: EconomyEffects,
    pub forecast_flow_jc: i64,
    pub target_effect_jc: i64,
    pub expected_effect_jc: i64,
    pub direct_effect_jc: i64,
    pub ends_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EconomyPolicy {
    pub mode: String,
    pub target_annual_rate: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BalanceSheet {
    pub monetary_stock: i64,
    pub player_wallets: i64,
    pub average_wallet: f64,
    pub reserve_available: i64,
    pub reserve_locked: i64,
    pub prediction_open_cash: i64,
    pub wager_escrow: i64,
    pub player_count: usize,
    pub positive_wallets: i64,
    pub visible_debt: i64,
    pub reserve_next_match_pot: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonetaryTrend {
    pub elapsed_days: f64,
    pub period_rate: f64,
    pub daily_rate: f64,
    pub change_jc: i64,
    pub average_daily_change_jc: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlowIndicator {
    pub average_daily_net_jc: f64,
    pub average_daily_gross_jc: f64,
    pub daily_turnover_rate: f64,
    pub active_players: usize,
    pub active_player_rate: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Distribution {
    pub median_positive_wallet: f64,
    pub top_decile_share: f64,
    pub gini: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PolicyStatus {
    pub policy: EconomyPolicy,
    pub balance_sheet: BalanceSheet,
    pub annualized_30d: Option<f64>,
    pub annualized_90d: Option<f64>,
    pub monetary_trends: BTreeMap<&'static str, MonetaryTrend>,
    pub flow_indicators: BTreeMap<&'static str, FlowIndicator>,
    pub distribution: Distribution,
    pub event: Option<EconomyEvent>,
}

#[must_use]
pub fn public_event_footer(target_annual_rate: f64) -> String {
    format!(
        "The treasury watches. Bands follow the rolling 7-day change around a {:.2}% annual target.",
        target_annual_rate * 100.0
    )
}

#[must_use]
pub fn build_public_event_embed(status: &PolicyStatus, icon_url: Option<&str>) -> TaxEmbed {
    let Some(event) = &status.event else {
        return TaxEmbed {
            model: EmbedModel {
                title: Some("🌤️ The Economy Is Between Spells".to_owned()),
                description: Some(
                    "No server-wide economic edict is active. The next decree is scheduled for **10 AM Pacific**."
                        .to_owned(),
                ),
                ..EmbedModel::default()
            },
            thumbnail_url: None,
            color: 0x7F8C8D,
        };
    };

    let severity = event.severity.clamp(1, 5);
    let level = ["I", "II", "III", "IV", "V"][usize::from(severity - 1)];
    let (icon, color, edict) = match event.direction {
        EconomyDirection::Deflationary => {
            ("🌑", 0xD94B4B, "A deflationary edict grips the server.")
        }
        EconomyDirection::Boon => ("✨", 0x43B581, "A boon washes over the server."),
        EconomyDirection::Neutral => ("🕰️", 0x7F8C8D, "The market bends without changing course."),
    };
    let flavor = event
        .announcement
        .trim()
        .lines()
        .next()
        .filter(|line| !line.is_empty())
        .unwrap_or(edict);
    let expiry = event.ends_at.map_or_else(
        || "Active until the next 10 AM Pacific rollover.".to_owned(),
        |timestamp| format!("Active until <t:{timestamp}:R>."),
    );

    let mut model = EmbedModel {
        title: Some(format!("{icon} {} — Level {level}", event.name)),
        description: Some(format!("*{flavor}*\n\n**{edict}** {expiry}")),
        footer: Some(public_event_footer(status.policy.target_annual_rate)),
        ..EmbedModel::default()
    };
    model.add_field(
        "The Spell Takes Effect",
        event_effect_lines(event).join("\n"),
        false,
    );
    model.add_field(
        "Immediate Impact",
        immediate_effect_text(&event.effects),
        false,
    );
    TaxEmbed {
        model,
        thumbnail_url: icon_url.map(str::to_owned),
        color,
    }
}

/// Effect figures rendered in public economy-event announcements.
#[derive(Clone, Copy, Debug)]
pub struct PublicEconomyEffectInputs {
    pub reward_multiplier: f64,
    pub gamba_win_multiplier: f64,
    pub gamba_loss_multiplier: f64,
    pub bet_payout_multiplier: f64,
    pub prediction_payout_multiplier: f64,
    pub prediction_depth_multiplier: Option<f64>,
    pub prediction_spread_ticks_delta: i64,
    pub reserve_voting_disabled: bool,
    pub reserve_burn_jc: i64,
    pub wallet_collection_jc: i64,
    pub wallet_burn_jc: i64,
    pub reserve_release_jc: i64,
}

#[must_use]
pub fn format_relative_effect(multiplier: f64, lower: &str, higher: &str) -> Option<String> {
    let change = (multiplier - 1.0) * 100.0;
    if change.abs() < 0.05 {
        return None;
    }
    let magnitude = (change.abs() * 10.0).round() / 10.0;
    let amount = if magnitude.fract().abs() < f64::EPSILON {
        format!("{magnitude:.0}%")
    } else {
        format!("{magnitude:.1}%")
    };
    Some(format!(
        "**{amount} {}**",
        if change < 0.0 { lower } else { higher }
    ))
}

#[must_use]
pub fn format_public_event_effect_lines(effects: PublicEconomyEffectInputs) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(effect) = format_relative_effect(effects.reward_multiplier, "lower", "higher") {
        lines.push(format!("🎁 Generated rewards are {effect}."));
    }
    let mut gamba = Vec::new();
    if let Some(effect) = format_relative_effect(effects.gamba_win_multiplier, "lower", "higher") {
        gamba.push(format!("wins {effect}"));
    }
    if let Some(effect) = format_relative_effect(effects.gamba_loss_multiplier, "softer", "harsher")
    {
        gamba.push(format!("losses {effect}"));
    }
    if !gamba.is_empty() {
        lines.push(format!("🎰 Gamba: {}.", gamba.join(", ")));
    }
    if let Some(effect) = format_relative_effect(effects.bet_payout_multiplier, "lower", "higher") {
        lines.push(format!("⚔️ Match-bet payouts are {effect}."));
    }
    let mut prediction = Vec::new();
    if let Some(effect) =
        format_relative_effect(effects.prediction_payout_multiplier, "lower", "higher")
    {
        prediction.push(format!("resolution payouts {effect}"));
    }
    if let Some(depth) = effects.prediction_depth_multiplier
        && let Some(effect) = format_relative_effect(depth, "thinner", "deeper")
    {
        prediction.push(format!("liquidity {effect}"));
    }
    let spread = effects.prediction_spread_ticks_delta;
    if spread != 0 {
        prediction.push(format!(
            "spreads **{} ticks {}**",
            spread.unsigned_abs(),
            if spread > 0 { "wider" } else { "tighter" }
        ));
    }
    if !prediction.is_empty() {
        lines.push(format!("📈 Prediction markets: {}.", prediction.join(", ")));
    }
    if effects.reserve_voting_disabled {
        lines.push("🏛️ Jopacoin Reserve allocation voting is suspended.".to_owned());
    }
    if lines.is_empty() {
        lines.push("⚖️ Payouts and market conditions remain at their normal strength.".to_owned());
    }
    lines
}

#[must_use]
pub fn format_immediate_effect_text(effects: PublicEconomyEffectInputs) -> String {
    let mut actions = Vec::new();
    if effects.reserve_burn_jc != 0 {
        actions.push(format!(
            "**{} JC** burned from the Jopa Reserve",
            format_grouped(effects.reserve_burn_jc)
        ));
    }
    if effects.wallet_collection_jc != 0 {
        actions.push(format!(
            "**{} JC** collected from positive wallets for the Jopa Reserve",
            format_grouped(effects.wallet_collection_jc)
        ));
    }
    if effects.wallet_burn_jc != 0 {
        actions.push(format!(
            "**{} JC** burned from positive wallets",
            format_grouped(effects.wallet_burn_jc)
        ));
    }
    if effects.reserve_release_jc != 0 {
        actions.push(format!(
            "**{} JC** redistributed from the Jopa Reserve",
            format_grouped(effects.reserve_release_jc)
        ));
    }
    if actions.is_empty() {
        "No JC moved when this spell activated. Its pressure arrives through adjusted payouts and liquidity as activity settles."
            .to_owned()
    } else {
        format!("The spell took immediate hold: {}.", actions.join("; "))
    }
}

fn event_effect_inputs(event: &EconomyEvent) -> PublicEconomyEffectInputs {
    let effects = event.effects;
    PublicEconomyEffectInputs {
        reward_multiplier: effects.reward_multiplier,
        gamba_win_multiplier: effects.gamba_win_multiplier,
        gamba_loss_multiplier: effects.gamba_loss_multiplier,
        bet_payout_multiplier: effects.bet_payout_multiplier,
        prediction_payout_multiplier: effects.prediction_payout_multiplier,
        prediction_depth_multiplier: None,
        prediction_spread_ticks_delta: i64::from(effects.prediction_spread_ticks_delta),
        reserve_voting_disabled: effects.reserve_voting_disabled.unwrap_or(
            event.direction == EconomyDirection::Deflationary && event.severity.clamp(1, 5) >= 3,
        ),
        reserve_burn_jc: effects.reserve_burn_jc,
        wallet_collection_jc: effects.wallet_collection_jc,
        wallet_burn_jc: effects.wallet_burn_jc,
        reserve_release_jc: effects.reserve_release_jc,
    }
}

fn event_effect_lines(event: &EconomyEvent) -> Vec<String> {
    format_public_event_effect_lines(event_effect_inputs(event))
}

fn immediate_effect_text(effects: &EconomyEffects) -> String {
    format_immediate_effect_text(PublicEconomyEffectInputs {
        reward_multiplier: effects.reward_multiplier,
        gamba_win_multiplier: effects.gamba_win_multiplier,
        gamba_loss_multiplier: effects.gamba_loss_multiplier,
        bet_payout_multiplier: effects.bet_payout_multiplier,
        prediction_payout_multiplier: effects.prediction_payout_multiplier,
        prediction_depth_multiplier: None,
        prediction_spread_ticks_delta: i64::from(effects.prediction_spread_ticks_delta),
        reserve_voting_disabled: false,
        reserve_burn_jc: effects.reserve_burn_jc,
        wallet_collection_jc: effects.wallet_collection_jc,
        wallet_burn_jc: effects.wallet_burn_jc,
        reserve_release_jc: effects.reserve_release_jc,
    })
}

#[must_use]
pub fn build_policy_embed(status: &PolicyStatus) -> TaxEmbed {
    let policy = &status.policy;
    let sheet = &status.balance_sheet;
    let mode = title_case(&policy.mode.replace('_', " "));
    let voting_disabled = mode == "Recovery"
        || status.event.as_ref().is_some_and(|event| {
            event.effects.reserve_voting_disabled.unwrap_or(
                event.direction == EconomyDirection::Deflationary
                    && event.severity.clamp(1, 5) >= 3,
            )
        });
    let mut model = EmbedModel {
        title: Some("Jopacoin Monetary Policy".to_owned()),
        description: Some(format!(
            "**Mode:** {mode}\n**Annual target:** {:+.2}%\n**Generated payout baseline:** {:.0}%\n**Reserve voting:** {}",
            policy.target_annual_rate * 100.0,
            DEFAULT_MINIGAME_JC_DELTA_SCALE * 100.0,
            if voting_disabled { "Paused" } else { "Enabled" }
        )),
        footer: Some(
            "Supply growth is a best-effort inflation proxy, not a price index. Windows use the nearest daily stock snapshot; turnover is gross ledger balance movement."
                .to_owned(),
        ),
        ..EmbedModel::default()
    };
    model.add_field(
        "Reconciled stock",
        format!(
            "Total: **{} JC**\nWallets: **{} JC** (avg **{:.2}**)\nPositive wallets: **{} JC** · visible debt: **{} JC**\nReserve: **{} available** + **{} locked**\nNext-match pot: **{} JC**\nPrediction cash: **{} JC**\nWager escrow: **{} JC**",
            format_grouped(sheet.monetary_stock),
            format_grouped(sheet.player_wallets),
            sheet.average_wallet,
            format_grouped(sheet.positive_wallets),
            format_grouped(sheet.visible_debt),
            format_grouped(sheet.reserve_available),
            format_grouped(sheet.reserve_locked),
            format_grouped(sheet.reserve_next_match_pot),
            format_grouped(sheet.prediction_open_cash),
            format_grouped(sheet.wager_escrow),
        ),
        false,
    );

    let mut trend_lines = vec![
        format_supply_trend("Live ~24h", status.monetary_trends.get("1d")),
        format_supply_trend("Rolling 3d", status.monetary_trends.get("3d")),
        format_supply_trend("Rolling 7d", status.monetary_trends.get("7d")),
    ];
    if let Some(momentum) = format_supply_momentum(&status.monetary_trends) {
        trend_lines.push(momentum);
    }
    trend_lines.push(format_optional_annualized(
        "30-day annualized",
        status.annualized_30d,
    ));
    trend_lines.push(format_optional_annualized(
        "90-day annualized",
        status.annualized_90d,
    ));
    model.add_field(
        "Money-supply inflation proxy",
        trend_lines.join("\n"),
        false,
    );

    let mut flow_lines = vec![
        format_flow_indicator("3d", status.flow_indicators.get("3d")),
        format_flow_indicator("7d", status.flow_indicators.get("7d")),
    ];
    if let Some(flow) = status.flow_indicators.get("7d") {
        flow_lines.push(format!(
            "7d participation: **{}/{} players** ({:.1}%)",
            grouped_usize(flow.active_players),
            grouped_usize(sheet.player_count),
            flow.active_player_rate * 100.0
        ));
    }
    model.add_field("Flows & activity", flow_lines.join("\n"), false);

    let committed = sheet.reserve_locked
        + sheet.reserve_next_match_pot
        + sheet.prediction_open_cash
        + sheet.wager_escrow;
    let per_player = ratio_or_na(
        sheet.monetary_stock as f64,
        sheet.player_count as f64,
        2,
        " JC",
    );
    let debt_ratio = percent_or_na(sheet.visible_debt as f64, sheet.positive_wallets as f64, 1);
    let reserve_ratio = percent_or_na(
        sheet.reserve_available as f64,
        sheet.positive_wallets as f64,
        1,
    );
    let committed_ratio = percent_or_na(committed as f64, sheet.monetary_stock as f64, 1);
    model.add_field(
        "Player-economy health",
        format!(
            "Supply per registered player: **{per_player}**\nVisible debt / positive wallets: **{debt_ratio}**\nAvailable Reserve / positive wallets: **{reserve_ratio}**\nCommitted or escrowed supply: **{committed_ratio}**\nMedian positive wallet: **{:.2} JC**\nPositive-wallet top 10% share: **{:.1}%** · positive-wallet Gini: **{:.3}**",
            status.distribution.median_positive_wallet,
            status.distribution.top_decile_share * 100.0,
            status.distribution.gini,
        ),
        false,
    );

    if let Some(event) = &status.event {
        let immediate = if event.direct_effect_jc == 0 && event.effects.wallet_collection_jc > 0 {
            format!(
                "**0 JC** ({} JC moved from wallets to the reserve)",
                format_grouped(event.effects.wallet_collection_jc)
            )
        } else if event.direct_effect_jc == 0 {
            "**None** — this event works through adjusted outcomes".to_owned()
        } else {
            format!("**{} JC**", format_grouped_signed(event.direct_effect_jc))
        };
        model.add_field(
            format!("Active event: {} (Level {})", event.name, event.severity),
            format!(
                "Observed 7-day stock movement: **{} JC/day**\nToday's target correction: **{} JC**\nProjected daily impact: **{} JC**\nImmediate supply change: {immediate}",
                format_grouped_signed(event.forecast_flow_jc),
                format_grouped_signed(event.target_effect_jc),
                format_grouped_signed(event.expected_effect_jc),
            ),
            false,
        );
    } else {
        model.add_field("Active event", "No event has activated today.", false);
    }

    TaxEmbed {
        model,
        thumbnail_url: None,
        color: if mode == "Recovery" {
            0xD94B4B
        } else {
            0x43B581
        },
    }
}

fn format_supply_trend(label: &str, trend: Option<&MonetaryTrend>) -> String {
    let Some(trend) = trend else {
        return format!("{label}: **collecting data**");
    };
    let arrow = if trend.daily_rate > 0.0 {
        "↗"
    } else if trend.daily_rate < 0.0 {
        "↘"
    } else {
        "→"
    };
    format!(
        "{label}: **{:+.2}%** ({} JC) {arrow} **{:+.2}%/day**, **{} JC/day** over {:.1}d",
        trend.period_rate * 100.0,
        format_grouped_signed(trend.change_jc),
        trend.daily_rate * 100.0,
        format_grouped_signed(trend.average_daily_change_jc.round() as i64),
        trend.elapsed_days,
    )
}

fn format_supply_momentum(trends: &BTreeMap<&'static str, MonetaryTrend>) -> Option<String> {
    let three_day = trends.get("3d")?;
    let seven_day = trends.get("7d")?;
    let difference = three_day.daily_rate - seven_day.daily_rate;
    let label = if difference.abs() <= 0.0001 {
        "steady"
    } else if difference > 0.0 {
        "heating"
    } else {
        "cooling"
    };
    Some(format!(
        "Momentum: **{label}** (3d pace vs 7d: **{:+.2}%/day**)",
        difference * 100.0
    ))
}

fn format_flow_indicator(label: &str, flow: Option<&FlowIndicator>) -> String {
    let Some(flow) = flow else {
        return format!("{label}: **collecting data**");
    };
    format!(
        "{label}: net **{} JC/day** · ledger movement **{} JC/day** · turnover **{:.2}%/day**",
        format_grouped_signed(flow.average_daily_net_jc.round() as i64),
        format_grouped(flow.average_daily_gross_jc.round() as i64),
        flow.daily_turnover_rate * 100.0,
    )
}

fn format_optional_annualized(label: &str, rate: Option<f64>) -> String {
    rate.map_or_else(
        || format!("{label}: collecting data"),
        |rate| format!("{label}: **{:+.2}%**", rate * 100.0),
    )
}

fn ratio_or_na(numerator: f64, denominator: f64, precision: usize, suffix: &str) -> String {
    if denominator == 0.0 {
        "n/a".to_owned()
    } else {
        format!("{:.*}{suffix}", precision, numerator / denominator)
    }
}

fn percent_or_na(numerator: f64, denominator: f64, precision: usize) -> String {
    if denominator == 0.0 {
        "n/a".to_owned()
    } else {
        format!("{:.*}%", precision, numerator / denominator * 100.0)
    }
}

fn title_case(value: &str) -> String {
    value
        .split_whitespace()
        .map(capitalize)
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserRef {
    pub id: u64,
    pub display_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LedgerAccount {
    Player(u64),
    Reserve,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerRow {
    pub ledger_id: i64,
    pub guild_id: u64,
    pub account: LedgerAccount,
    /// Display name for a player account, filled by the runtime adapter.
    pub account_name: Option<String>,
    pub delta: i64,
    pub balance_before: i64,
    pub balance_after: i64,
    pub source: String,
    pub actor_id: Option<u64>,
    pub related_type: Option<String>,
    pub related_id: Option<String>,
    pub reason: Option<String>,
    pub created_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PredictionSummary {
    pub cost_basis: i64,
    pub expected_payout: i64,
    pub ev: i64,
    pub max_payout: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PredictionPosition {
    pub prediction_id: i64,
    pub current_price: i64,
    pub question: String,
    pub yes_contracts: i64,
    pub yes_cost_basis: i64,
    pub no_contracts: i64,
    pub no_cost_basis: i64,
    pub ev: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PredictionExposure {
    pub summary: PredictionSummary,
    pub positions: Vec<PredictionPosition>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayerSnapshot {
    pub balance: i64,
    pub visible_debt: i64,
    pub loan_principal: i64,
    pub loan_fee: i64,
    pub loan_total: i64,
    pub total_loans_taken: i64,
    pub bankruptcy_count: i64,
    pub penalty_games_remaining: i64,
    pub dark_bargain_count: i64,
    pub dark_bargain_due: i64,
    pub effective_obligations: i64,
    pub prediction_exposure: PredictionExposure,
    pub recent_ledger: Vec<LedgerRow>,
}

#[must_use]
pub fn ledger_total_pages(total_entries: usize, limit: usize) -> usize {
    let limit = limit.max(1);
    total_entries.div_ceil(limit).max(1)
}

#[must_use]
pub fn clamp_ledger_page(page: usize, limit: usize, total_entries: usize) -> usize {
    page.max(1).min(ledger_total_pages(total_entries, limit))
}

#[must_use]
pub fn ledger_offset(page: usize, limit: usize) -> usize {
    (page.max(1) - 1).saturating_mul(limit.max(1))
}

#[must_use]
pub fn ledger_footer_text(page: usize, total_entries: usize, limit: usize) -> String {
    let page = clamp_ledger_page(page, limit, total_entries);
    let total_pages = ledger_total_pages(total_entries, limit);
    if total_entries == 0 {
        return "Tax Man ledger | Page 1/1 | 0 entries".to_owned();
    }
    let first_entry = ledger_offset(page, limit) + 1;
    let last_entry = total_entries.min(page.saturating_mul(limit.max(1)));
    format!(
        "Tax Man ledger | Page {page}/{total_pages} | Entries {}-{} of {}",
        grouped_usize(first_entry),
        grouped_usize(last_entry),
        grouped_usize(total_entries)
    )
}

fn player_ledger_footer_text(page: usize, total_entries: usize, limit: usize) -> String {
    format!(
        "Tax Man audit only | Recent ledger {}",
        ledger_footer_text(page, total_entries, limit)
            .strip_prefix("Tax Man ledger | ")
            .unwrap_or_default()
    )
}

#[must_use]
pub fn format_ledger_rows(rows: &[LedgerRow]) -> String {
    format_ledger_lines(rows, 25).join("\n")
}

fn format_ledger_lines(rows: &[LedgerRow], limit: usize) -> Vec<String> {
    if rows.is_empty() {
        return vec!["No ledger entries yet.".to_owned()];
    }
    rows.iter()
        .take(limit)
        .map(|row| {
            let account = match row.account {
                LedgerAccount::Player(_) => row
                    .account_name
                    .as_deref()
                    .and_then(readable_player_name)
                    .unwrap_or(UNKNOWN_PLAYER)
                    .to_owned(),
                LedgerAccount::Reserve => "Jopacoin Reserve".to_owned(),
            };
            format!(
                "<t:{}:R> - {account}: {} - {} -> {}",
                row.created_at,
                format_signed_jc(row.delta),
                ledger_detail(row),
                format_jc(row.balance_after),
            )
        })
        .collect()
}

fn ledger_detail(row: &LedgerRow) -> String {
    if let Some(reason) = row
        .reason
        .as_deref()
        .map(collapse_whitespace)
        .filter(|reason| !reason.is_empty())
    {
        return reason;
    }
    let label = match row.source.as_str() {
        "balance_update" => "balance adjustment".to_owned(),
        "player_insert" => "registration starting balance".to_owned(),
        "nonprofit_insert" => "Jopacoin Reserve created".to_owned(),
        "nonprofit_update" => "Jopacoin Reserve update".to_owned(),
        "ledger_backfill" => "opening balance backfill".to_owned(),
        "dig" => "dig balance change".to_owned(),
        "gamba" => "gamba wheel balance change".to_owned(),
        source => source.replace('_', " "),
    };
    let related_type = row
        .related_type
        .as_deref()
        .map(collapse_whitespace)
        .unwrap_or_default();
    let related_id = row
        .related_id
        .as_deref()
        .map(collapse_whitespace)
        .unwrap_or_default();
    match (related_type.is_empty(), related_id.is_empty()) {
        (false, false) => format!("{label} ({related_type} #{related_id})"),
        (false, true) => format!("{label} ({related_type})"),
        _ => label,
    }
}

#[must_use]
pub fn build_ledger_embed(
    rows: &[LedgerRow],
    user: Option<&UserRef>,
    page: usize,
    total_entries: usize,
    limit: usize,
) -> TaxEmbed {
    let title = user.map_or_else(
        || "Central Economy Ledger".to_owned(),
        |user| format!("Central Economy Ledger - {}", user.display_name),
    );
    let description = if rows.is_empty() && total_entries > 0 {
        "No ledger entries on this page.".to_owned()
    } else {
        format_ledger_rows(rows)
    };
    TaxEmbed {
        model: EmbedModel {
            title: Some(title),
            description: Some(truncate_field(&description, DESCRIPTION_LIMIT)),
            footer: Some(ledger_footer_text(page, total_entries, limit)),
            ..EmbedModel::default()
        },
        thumbnail_url: None,
        color: 0x5865F2,
    }
}

#[must_use]
pub fn build_player_embed(
    user: &UserRef,
    snapshot: &PlayerSnapshot,
    ledger_page: usize,
    total_ledger_entries: usize,
    ledger_limit: usize,
) -> TaxEmbed {
    let mut model = EmbedModel {
        title: Some(format!("Tax Man Player Audit - {}", user.display_name)),
        footer: Some(player_ledger_footer_text(
            ledger_page,
            total_ledger_entries,
            ledger_limit,
        )),
        ..EmbedModel::default()
    };
    model.add_field(
        "Balance",
        format!(
            "Current: {}\nVisible debt: {}",
            format_jc(snapshot.balance),
            format_jc(snapshot.visible_debt)
        ),
        true,
    );
    model.add_field(
        "Loans",
        format!(
            "Principal: {}\nFee: {}\nTotal owed: {}\nTaken: {}",
            format_jc(snapshot.loan_principal),
            format_jc(snapshot.loan_fee),
            format_jc(snapshot.loan_total),
            format_grouped(snapshot.total_loans_taken),
        ),
        true,
    );
    model.add_field(
        "Duration Effects",
        format!(
            "Bankruptcies: {}\nPenalty games: {}\nDark Bargains: {}\nDark Bargain due: {}",
            format_grouped(snapshot.bankruptcy_count),
            format_grouped(snapshot.penalty_games_remaining),
            format_grouped(snapshot.dark_bargain_count),
            format_jc(snapshot.dark_bargain_due),
        ),
        true,
    );
    model.add_field(
        "Total Obligations",
        format_jc(snapshot.effective_obligations),
        false,
    );
    model.add_field(
        "Prediction Positions",
        format_prediction_positions(&snapshot.prediction_exposure),
        false,
    );
    add_lines_field(
        &mut model,
        "Recent Ledger",
        &format_ledger_lines(&snapshot.recent_ledger, 25),
        false,
        FIELD_VALUE_LIMIT,
    );
    TaxEmbed {
        model,
        thumbnail_url: None,
        color: 0xB8860B,
    }
}

fn format_prediction_positions(exposure: &PredictionExposure) -> String {
    if exposure.positions.is_empty() {
        return "No open prediction positions.".to_owned();
    }
    let summary = &exposure.summary;
    let mut lines = vec![format!(
        "Cost basis: {} | Expected payout: {} | EV: {} | Max payout: {}",
        format_jc(summary.cost_basis),
        format_jc(summary.expected_payout),
        format_signed_jc(summary.ev),
        format_jc(summary.max_payout),
    )];
    lines.extend(exposure.positions.iter().take(5).map(|position| {
        format!(
            "#{} `{}%` {}\n  YES {} ({}) / NO {} ({}); EV {}",
            position.prediction_id,
            position.current_price,
            short_text(&position.question, 48),
            format_grouped(position.yes_contracts),
            format_jc(position.yes_cost_basis),
            format_grouped(position.no_contracts),
            format_jc(position.no_cost_basis),
            format_signed_jc(position.ev),
        )
    }));
    lines.join("\n")
}

fn short_text(value: &str, limit: usize) -> String {
    let value = collapse_whitespace(value);
    if value.chars().count() <= limit {
        value
    } else if limit <= 3 {
        value.chars().take(limit).collect()
    } else {
        let mut result = value.chars().take(limit - 3).collect::<String>();
        result.push_str("...");
        result
    }
}

fn grouped_usize(amount: usize) -> String {
    format_grouped_unsigned(amount as u64)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandResponse {
    pub ephemeral: bool,
    pub content: Option<String>,
    pub embed: Option<TaxEmbed>,
}

impl CommandResponse {
    fn message(content: impl Into<String>, ephemeral: bool) -> Self {
        Self {
            ephemeral,
            content: Some(content.into()),
            embed: None,
        }
    }

    fn embed(embed: TaxEmbed, ephemeral: bool) -> Self {
        Self {
            ephemeral,
            content: None,
            embed: Some(embed),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TaxCommandAuthorization<'a> {
    pub permissions: PermissionContext,
    pub admin_user_ids: &'a [u64],
    pub tax_man_user_ids: &'a [u64],
}

fn tax_man_denial(authorization: &TaxCommandAuthorization<'_>) -> Option<CommandResponse> {
    if has_tax_man_permission(
        &authorization.permissions,
        authorization.admin_user_ids,
        authorization.tax_man_user_ids,
    ) {
        None
    } else {
        Some(CommandResponse::message(
            "Only Tax Men can use this command.",
            true,
        ))
    }
}

pub trait EconomyStatusPort {
    type Error;

    fn get_policy_status(&self, guild_id: u64) -> Result<PolicyStatus, Self::Error>;
}

pub trait SpellIconPort {
    type Error;

    fn get_ability_icon_url(&self, event_name: &str) -> Result<Option<String>, Self::Error>;
}

/// Public command: permission policy is deliberately absent.
#[must_use]
pub fn event_command<S: EconomyStatusPort, I: SpellIconPort>(
    guild_id: u64,
    economy: &S,
    icons: &I,
) -> CommandResponse {
    let Ok(status) = economy.get_policy_status(guild_id) else {
        return CommandResponse::message(
            "The current economic edict is obscured. Try again shortly.",
            false,
        );
    };
    let icon = status
        .event
        .as_ref()
        .and_then(|event| icons.get_ability_icon_url(&event.name).ok().flatten());
    CommandResponse::embed(build_public_event_embed(&status, icon.as_deref()), false)
}

#[must_use]
pub fn policy_command<S: EconomyStatusPort>(
    guild_id: u64,
    authorization: &TaxCommandAuthorization<'_>,
    economy: &S,
) -> CommandResponse {
    if let Some(response) = tax_man_denial(authorization) {
        return response;
    }
    match economy.get_policy_status(guild_id) {
        Ok(status) => CommandResponse::embed(build_policy_embed(&status), true),
        Err(_) => {
            CommandResponse::message("Couldn't load the monetary-policy status right now.", true)
        }
    }
}

pub trait LedgerReadPort {
    type Error;

    fn count_ledger_entries(
        &self,
        guild_id: u64,
        user_id: Option<u64>,
    ) -> Result<usize, Self::Error>;

    fn get_recent_ledger(
        &self,
        guild_id: u64,
        limit: usize,
        offset: usize,
        user_id: Option<u64>,
    ) -> Result<Vec<LedgerRow>, Self::Error>;

    /// `None` when the player is not registered in the guild.
    fn get_player_snapshot(
        &self,
        user_id: u64,
        guild_id: u64,
        ledger_limit: usize,
        ledger_offset: usize,
    ) -> Result<Option<PlayerSnapshot>, Self::Error>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LedgerSubject {
    /// The guild ledger, optionally limited to one account.
    Ledger(Option<UserRef>),
    /// One player's balances, obligations and recent entries.
    PlayerAudit(UserRef),
}

/// A paged ledger opened by one Tax Man.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerPager {
    pub guild_id: u64,
    pub requester_id: u64,
    pub subject: LedgerSubject,
    pub limit: usize,
    pub page: usize,
    pub total_pages: usize,
}

impl LedgerPager {
    #[must_use]
    pub const fn new(
        guild_id: u64,
        requester_id: u64,
        subject: LedgerSubject,
        limit: usize,
    ) -> Self {
        Self {
            guild_id,
            requester_id,
            subject,
            limit,
            page: 1,
            total_pages: 1,
        }
    }

    /// Render `page`, clamped to the entries that exist now. The pager moves
    /// only when every read succeeds. `None` means the audited player is not
    /// registered.
    pub fn show_page<P: LedgerReadPort>(
        &mut self,
        port: &P,
        page: usize,
    ) -> Result<Option<TaxEmbed>, P::Error> {
        let user = match &self.subject {
            LedgerSubject::Ledger(user) => user.as_ref(),
            LedgerSubject::PlayerAudit(user) => Some(user),
        };
        let user_id = user.map(|user| user.id);
        let total_entries = port.count_ledger_entries(self.guild_id, user_id)?;
        let page = clamp_ledger_page(page, self.limit, total_entries);
        let offset = ledger_offset(page, self.limit);
        let embed = match &self.subject {
            LedgerSubject::Ledger(user) => {
                let rows = port.get_recent_ledger(self.guild_id, self.limit, offset, user_id)?;
                build_ledger_embed(&rows, user.as_ref(), page, total_entries, self.limit)
            }
            LedgerSubject::PlayerAudit(user) => {
                let Some(snapshot) =
                    port.get_player_snapshot(user.id, self.guild_id, self.limit, offset)?
                else {
                    return Ok(None);
                };
                build_player_embed(user, &snapshot, page, total_entries, self.limit)
            }
        };
        self.page = page;
        self.total_pages = ledger_total_pages(total_entries, self.limit);
        Ok(Some(embed))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerCommandOutput {
    pub response: CommandResponse,
    /// Set when the ledger has more than one page.
    pub pager: Option<LedgerPager>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerCommandRequest {
    pub guild_id: u64,
    pub requester_id: u64,
    pub user: Option<UserRef>,
    pub page: usize,
    pub limit: usize,
}

#[must_use]
pub fn ledger_command<P: LedgerReadPort>(
    port: &P,
    authorization: &TaxCommandAuthorization<'_>,
    request: LedgerCommandRequest,
) -> LedgerCommandOutput {
    if let Some(response) = tax_man_denial(authorization) {
        return LedgerCommandOutput {
            response,
            pager: None,
        };
    }
    let mut pager = LedgerPager::new(
        request.guild_id,
        request.requester_id,
        LedgerSubject::Ledger(request.user),
        request.limit.clamp(1, LEDGER_MAX_LIMIT),
    );
    let page = request.page.clamp(1, LEDGER_MAX_PAGE);
    let Ok(Some(embed)) = pager.show_page(port, page) else {
        return LedgerCommandOutput {
            response: CommandResponse::message("Couldn't load the central ledger right now.", true),
            pager: None,
        };
    };
    LedgerCommandOutput {
        response: CommandResponse::embed(embed, true),
        pager: (pager.total_pages > 1).then_some(pager),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FineRequest {
    pub user_id: u64,
    pub guild_id: u64,
    pub amount: i64,
    pub actor_id: u64,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FineResult {
    Ok {
        requested_amount: i64,
        applied_amount: i64,
        balance_before: i64,
        balance_after: i64,
        next_fine_at: Option<i64>,
    },
    Cooldown {
        next_fine_at: i64,
    },
    TargetNotRegistered,
    InvalidAmount,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetFineCooldownRequest {
    pub user_id: u64,
    pub guild_id: u64,
    pub actor_id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResetFineCooldownResult {
    Ok { had_cooldown: bool },
    TargetNotRegistered,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BankruptcyAction {
    Add { games: i64 },
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BankruptcyRequest {
    pub user_id: u64,
    pub guild_id: u64,
    pub actor_id: u64,
    pub action: BankruptcyAction,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BankruptcyResult {
    Added {
        games: i64,
        previous_games: i64,
        penalty_games_remaining: i64,
    },
    Removed {
        previous_games: i64,
        penalty_games_remaining: i64,
    },
    TargetNotRegistered,
    InvalidGames,
}

/// Transaction boundary for Tax Man mutations.
///
/// Implementations must update the player, reserve, cooldown/modifier state,
/// and central audit ledger in the same transaction. In particular, adapters
/// must not translate `levy_fine_atomic` into independent balance writes.
pub trait TaxEnforcementPort {
    type Error;

    fn levy_fine_atomic(&self, request: FineRequest) -> Result<FineResult, Self::Error>;

    fn reset_fine_cooldown_atomic(
        &self,
        request: ResetFineCooldownRequest,
    ) -> Result<ResetFineCooldownResult, Self::Error>;

    fn change_bankruptcy_modifier_atomic(
        &self,
        request: BankruptcyRequest,
    ) -> Result<BankruptcyResult, Self::Error>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FineCommandRequest {
    pub target: UserRef,
    pub guild_id: u64,
    pub actor_id: u64,
    pub amount: i64,
    pub reason: Option<String>,
}

#[must_use]
pub fn fine_command<P: TaxEnforcementPort>(
    port: &P,
    authorization: &TaxCommandAuthorization<'_>,
    command: FineCommandRequest,
) -> CommandResponse {
    if let Some(response) = tax_man_denial(authorization) {
        return response;
    }
    let request = FineRequest {
        user_id: command.target.id,
        guild_id: command.guild_id,
        amount: command.amount,
        actor_id: command.actor_id,
        reason: command.reason,
    };
    match port.levy_fine_atomic(request) {
        Ok(result) => CommandResponse::message(format_fine_result(&command.target, &result), true),
        Err(_) => CommandResponse::message("Couldn't levy that Tax Man fine right now.", true),
    }
}

#[must_use]
pub fn format_fine_result(user: &UserRef, result: &FineResult) -> String {
    match result {
        FineResult::Ok {
            requested_amount,
            applied_amount,
            balance_before,
            balance_after,
            next_fine_at,
        } => {
            let mut line = format!(
                "Levied a {} fine against {}. Balance: {} -> {}. Credited {} to the Jopacoin Reserve.",
                format_jc(*applied_amount),
                user.display_name,
                format_jc(*balance_before),
                format_jc(*balance_after),
                format_jc(*applied_amount),
            );
            debug_assert_eq!(applied_amount, requested_amount);
            if let Some(next_fine_at) = next_fine_at {
                line.push_str(&format!(" Next fine available <t:{next_fine_at}:R>."));
            }
            line
        }
        FineResult::Cooldown { next_fine_at } => format!(
            "{} is still on Tax Man fine cooldown until <t:{next_fine_at}:f> (<t:{next_fine_at}:R>).",
            user.display_name
        ),
        FineResult::TargetNotRegistered => "That user is not registered in this guild.".to_owned(),
        FineResult::InvalidAmount => "Fine amount must be positive.".to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetCooldownCommandRequest {
    pub target: UserRef,
    pub guild_id: u64,
    pub actor_id: u64,
}

#[must_use]
pub fn resetcooldown_command<P: TaxEnforcementPort>(
    port: &P,
    authorization: &TaxCommandAuthorization<'_>,
    command: ResetCooldownCommandRequest,
) -> CommandResponse {
    if let Some(response) = tax_man_denial(authorization) {
        return response;
    }
    let request = ResetFineCooldownRequest {
        user_id: command.target.id,
        guild_id: command.guild_id,
        actor_id: command.actor_id,
    };
    match port.reset_fine_cooldown_atomic(request) {
        Ok(result) => CommandResponse::message(format_reset_result(&command.target, result), true),
        Err(_) => {
            CommandResponse::message("Couldn't reset that Tax Man fine cooldown right now.", true)
        }
    }
}

fn format_reset_result(user: &UserRef, result: ResetFineCooldownResult) -> String {
    match result {
        ResetFineCooldownResult::Ok { had_cooldown: true } => {
            format!("Reset Tax Man fine cooldown for {}.", user.display_name)
        }
        ResetFineCooldownResult::Ok {
            had_cooldown: false,
        } => format!(
            "{} did not have an active Tax Man fine cooldown.",
            user.display_name
        ),
        ResetFineCooldownResult::TargetNotRegistered => {
            "That user is not registered in this guild.".to_owned()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BankruptcyCommandRequest {
    pub target: UserRef,
    pub guild_id: u64,
    pub actor_id: u64,
    pub action: BankruptcyAction,
    pub reason: Option<String>,
}

#[must_use]
pub fn bankruptcy_command<P: TaxEnforcementPort>(
    port: &P,
    authorization: &TaxCommandAuthorization<'_>,
    command: BankruptcyCommandRequest,
) -> CommandResponse {
    if let Some(response) = tax_man_denial(authorization) {
        return response;
    }
    let request = BankruptcyRequest {
        user_id: command.target.id,
        guild_id: command.guild_id,
        actor_id: command.actor_id,
        action: command.action,
        reason: command.reason,
    };
    match port.change_bankruptcy_modifier_atomic(request) {
        Ok(result) => {
            CommandResponse::message(format_bankruptcy_result(&command.target, result), true)
        }
        Err(_) => {
            CommandResponse::message("Couldn't update that bankruptcy modifier right now.", true)
        }
    }
}

fn format_bankruptcy_result(user: &UserRef, result: BankruptcyResult) -> String {
    match result {
        BankruptcyResult::Added {
            games,
            previous_games,
            penalty_games_remaining,
        } => format!(
            "Added {} bankruptcy modifier game(s) to {}. Penalty games: {} -> {}.",
            format_grouped(games),
            user.display_name,
            format_grouped(previous_games),
            format_grouped(penalty_games_remaining),
        ),
        BankruptcyResult::Removed {
            previous_games,
            penalty_games_remaining,
        } => format!(
            "Removed bankruptcy modifier from {}. Penalty games: {} -> {}.",
            user.display_name,
            format_grouped(previous_games),
            format_grouped(penalty_games_remaining),
        ),
        BankruptcyResult::TargetNotRegistered => {
            "That user is not registered in this guild.".to_owned()
        }
        BankruptcyResult::InvalidGames => {
            "Bankruptcy modifier games must be positive when adding.".to_owned()
        }
    }
}

#[must_use]
pub fn vanity_command(
    service: &VanityTaxService,
    permissions: &PermissionContext,
    admin_user_ids: &[u64],
    guild_id: u64,
    actor_id: u64,
    target: &UserRef,
    taxable: Option<bool>,
) -> CommandResponse {
    let (Ok(guild_id), Ok(actor_id), Ok(target_id)) = (
        i64::try_from(guild_id),
        i64::try_from(actor_id),
        i64::try_from(target.id),
    ) else {
        return CommandResponse::message(
            "That vanity-tax status could not be loaded right now.",
            true,
        );
    };
    if let Some(enforced) = taxable {
        if !has_admin_permission(permissions, admin_user_ids) {
            return CommandResponse::message(
                "Only admins can change vanity-tax enforcement.",
                true,
            );
        }
        return match service.set_manual_taxation(guild_id, target_id, enforced, actor_id) {
            Ok(()) if enforced => CommandResponse::message(
                format!(
                    "**{}** is now manually subject to the vanity tax, regardless of their server nickname.",
                    target.display_name
                ),
                true,
            ),
            Ok(()) => CommandResponse::message(
                format!(
                    "**{}** returned to the automatic nickname rule and is {}.",
                    target.display_name,
                    automatic_vanity_status(service.eligibility_status(guild_id, target_id))
                ),
                true,
            ),
            Err(_) => {
                CommandResponse::message("Couldn't update vanity-tax enforcement right now.", true)
            }
        };
    }

    let rate_text = format_python_general(service.rate() * 100.0);
    let message = match service.eligibility_status(guild_id, target_id) {
        VanityEligibility::ManualTaxation => format!(
            "**{}** is subject to the {rate_text}% vanity tax by an admin override, regardless of their server nickname.",
            target.display_name
        ),
        VanityEligibility::Taxable => format!(
            "🏷️ **{}** has no server nickname, so a **{rate_text}% vanity tax** is levied on profits — bets, digs, wheel wins, predictions, mafia, match bonuses.\nExemption: right-click your name → **Edit Server Profile** → set a nickname. The taxman notices immediately.",
            target.display_name
        ),
        VanityEligibility::NicknameExemption => format!(
            "✅ **{}** has a server nickname and is exempt from the {rate_text}% vanity tax. Remove it and the taxman returns.",
            target.display_name
        ),
        VanityEligibility::Unknown => format!(
            "**{}** is not currently in the server member cache, so their vanity-tax status cannot be determined.",
            target.display_name
        ),
    };
    CommandResponse::message(message, true)
}

/// Match Python's default `:g` rendering used by `/tax vanity`.
fn format_python_general(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value == f64::INFINITY {
        return "inf".to_owned();
    }
    if value == f64::NEG_INFINITY {
        return "-inf".to_owned();
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0".to_owned()
        } else {
            "0".to_owned()
        };
    }

    const SIGNIFICANT_DIGITS: usize = 6;
    let scientific = format!("{value:.5e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("Rust scientific float formatting includes an exponent");
    let exponent = exponent
        .parse::<i32>()
        .expect("Rust emits a numeric scientific exponent");
    if !(-4..SIGNIFICANT_DIGITS as i32).contains(&exponent) {
        return format!("{}e{exponent:+03}", trim_fractional_zeroes(mantissa));
    }
    let fractional_digits = (SIGNIFICANT_DIGITS as i32 - exponent - 1).max(0) as usize;
    trim_fractional_zeroes(&format!("{value:.fractional_digits$}"))
}

fn trim_fractional_zeroes(value: &str) -> String {
    if !value.contains('.') {
        return value.to_owned();
    }
    value.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn automatic_vanity_status(eligibility: VanityEligibility) -> &'static str {
    match eligibility {
        VanityEligibility::Taxable => "taxable because they have no server nickname",
        VanityEligibility::NicknameExemption => "exempt because they have a server nickname",
        VanityEligibility::ManualTaxation => "taxable by a newer admin override",
        VanityEligibility::Unknown => "not currently in the server member cache",
    }
}

#[cfg(test)]
#[path = "tax_commands/tests.rs"]
mod tests;
