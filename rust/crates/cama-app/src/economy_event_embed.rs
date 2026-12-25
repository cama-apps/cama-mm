//! Public Discord embed for an activated economy event, shared by the
//! economy-events worker announcement path.

use cama_db::economy_event_repository::EventEffects;

use crate::tax_commands::public_event_footer;

#[derive(Clone, Debug, PartialEq)]
pub struct EconomyEvent {
    pub name: Option<String>,
    pub severity: u8,
    pub direction: String,
    pub announcement: Option<String>,
    pub ends_at: Option<i64>,
    pub effects: EventEffects,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PublicEconomyEventEmbed {
    pub title: String,
    pub description: String,
    pub color: u32,
    pub fields: Vec<(String, String)>,
    pub thumbnail_url: Option<String>,
    pub footer: String,
}

fn roman_level(level: u8) -> &'static str {
    match level {
        1 => "I",
        2 => "II",
        3 => "III",
        4 => "IV",
        5 => "V",
        _ => "I",
    }
}

fn effect_inputs(effects: &EventEffects) -> crate::tax_commands::PublicEconomyEffectInputs {
    crate::tax_commands::PublicEconomyEffectInputs {
        reward_multiplier: effects.reward_multiplier,
        gamba_win_multiplier: effects.gamba_win_multiplier,
        gamba_loss_multiplier: effects.gamba_loss_multiplier,
        bet_payout_multiplier: effects.bet_payout_multiplier,
        prediction_payout_multiplier: effects.prediction_payout_multiplier,
        prediction_depth_multiplier: Some(effects.prediction_depth_multiplier),
        prediction_spread_ticks_delta: effects.prediction_spread_ticks_delta,
        reserve_voting_disabled: effects.reserve_voting_disabled,
        reserve_burn_jc: effects.reserve_burn_jc,
        wallet_collection_jc: effects.wallet_collection_jc,
        wallet_burn_jc: effects.wallet_burn_jc,
        reserve_release_jc: effects.reserve_release_jc,
    }
}

#[must_use]
pub fn build_public_economy_event_embed(
    event: &EconomyEvent,
    target_annual_rate: f64,
    icon_url: Option<&str>,
) -> PublicEconomyEventEmbed {
    let name = event.name.as_deref().unwrap_or("Economic Event");
    let (icon, color, edict) = match event.direction.as_str() {
        "deflationary" => ("🌑", 0xD9_4B_4B, "A deflationary edict grips the server."),
        "boon" => ("✨", 0x43_B5_81, "A boon washes over the server."),
        _ => (
            "🕰️",
            0x7F_8C_8D,
            "The market bends without changing course.",
        ),
    };
    let announcement = event.announcement.as_deref().unwrap_or("").trim();
    let flavor = announcement
        .lines()
        .next()
        .filter(|line| !line.is_empty())
        .unwrap_or(edict);
    let expiry = event.ends_at.map_or_else(
        || "Active until the next 10 AM Pacific rollover.".to_owned(),
        |ends_at| format!("Active until <t:{ends_at}:R>."),
    );
    let inputs = effect_inputs(&event.effects);
    PublicEconomyEventEmbed {
        title: format!("{icon} {name} — Level {}", roman_level(event.severity)),
        description: format!("*{flavor}*\n\n**{edict}** {expiry}"),
        color,
        fields: vec![
            (
                "The Spell Takes Effect".to_owned(),
                crate::tax_commands::format_public_event_effect_lines(inputs).join("\n"),
            ),
            (
                "Immediate Impact".to_owned(),
                crate::tax_commands::format_immediate_effect_text(inputs),
            ),
        ],
        thumbnail_url: icon_url.map(str::to_owned),
        footer: public_event_footer(target_annual_rate),
    }
}
