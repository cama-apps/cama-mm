//! The Dota lobby settings offered by `/shuffle` and `/admin dota`, and how
//! the chosen values are read back.

use cama_domain::dota_hosting::{DotaHostingOptions, FirstPick, HostingMode, StartMode};

use crate::registration::{InteractionOption, InteractionValue};

pub(crate) const GAME_MODES: [(&str, i64); 11] = [
    ("All Pick", 1),
    ("Captains Mode", 2),
    ("Random Draft", 3),
    ("Single Draft", 4),
    ("All Random", 5),
    ("Least Played", 12),
    ("Captains Draft", 16),
    ("Ability Draft", 18),
    ("All Random Deathmatch", 20),
    ("Ranked All Pick", 22),
    ("Turbo", 23),
];
pub(crate) const FIRST_PICKS: [(&str, &str); 3] = [
    ("Radiant", "radiant"),
    ("Dire", "dire"),
    ("Random", "random"),
];
pub(crate) const VISIBILITIES: [(&str, i64); 2] = [("Public", 0), ("Unlisted", 2)];

const SETTINGS: [&str; 8] = [
    "hosting",
    "server_region",
    "game_mode",
    "first_pick",
    "start",
    "tv_delay",
    "league_id",
    "visibility",
];

pub(crate) fn has_settings(options: &[InteractionOption]) -> bool {
    options
        .iter()
        .any(|option| SETTINGS.contains(&option.name.as_str()))
}

/// Read the Dota lobby settings among `options`; other options are ignored.
pub(crate) fn parse_settings(options: &[InteractionOption]) -> Result<DotaHostingOptions, String> {
    let mut settings = DotaHostingOptions::default();
    for option in options {
        let name = option.name.as_str();
        if !SETTINGS.contains(&name) {
            continue;
        }
        match (name, &option.value) {
            ("hosting", InteractionValue::String(value)) => {
                settings.hosting = Some(match value.as_str() {
                    "bot" => HostingMode::Bot,
                    "manual" => HostingMode::Manual,
                    _ => return Err("Hosting must be bot or manual.".to_owned()),
                });
            }
            ("first_pick", InteractionValue::String(value)) => {
                settings.first_pick = Some(match value.as_str() {
                    "radiant" => FirstPick::Radiant,
                    "dire" => FirstPick::Dire,
                    "random" => FirstPick::Random,
                    _ => return Err("First pick must be radiant, dire, or random.".to_owned()),
                });
            }
            ("start", InteractionValue::String(value)) => {
                settings.start = Some(match value.as_str() {
                    "automatic" => StartMode::Automatic,
                    "manual" => StartMode::Manual,
                    _ => return Err("Start must be automatic or manual.".to_owned()),
                });
            }
            (
                "server_region" | "game_mode" | "tv_delay" | "league_id" | "visibility",
                InteractionValue::Integer(value),
            ) => {
                let value = Some(
                    u32::try_from(*value)
                        .map_err(|_| format!("{name} must be a nonnegative 32-bit integer."))?,
                );
                match name {
                    "server_region" => settings.region = value,
                    "game_mode" => settings.game_mode = value,
                    "tv_delay" => settings.tv_delay = value,
                    "league_id" => settings.league_id = value,
                    _ => settings.visibility = value,
                }
            }
            _ => return Err(format!("Invalid value for Dota setting {name}.")),
        }
    }
    settings.validate()?;
    Ok(settings)
}
