//! LLM-driven `/bait` call-to-action generator, sanitizer, and fallbacks.
//!
//! Supports three modes:
//! - [`BaitMode::Bounty`]: jopacoin-backed bribe (open or targeted) paid on shuffle.
//! - [`BaitMode::Callout`]: targeted dare grounded in real player receipts.
//! - [`BaitMode::Trap`]: high-urgency lobby-state clickbait with an irresistible
//!   join button label and no disclaimer.
//!
//! Every LLM response is parsed, length-bounded, stripped of links/markup and
//! raw mentions, and falls back to prewritten pools when no provider is
//! configured or the model fails.

use std::sync::Arc;

use cama_domain::dota_lobby::LobbyKind;
use cama_domain::formatting::escape_discord_text;

use crate::ai_services::{
    AIService, FlavorPersona, PlayerContext, Value, betting_personas, contains_link_or_markup,
};
use crate::duel_flavor::sanitize_detail;
use crate::flavor_lines::mix;

/// Minimum jopacoin bounty accepted by `/bait`.
pub const BAIT_MIN_BOUNTY: i64 = 10;
/// Maximum jopacoin bounty accepted by `/bait`.
pub const BAIT_MAX_BOUNTY: i64 = 500;
/// Maximum simultaneous open/claimed bounties one poster may hold on a lobby.
pub const BAIT_MAX_ACTIVE_BOUNTIES_PER_POSTER: usize = 1;
/// Maximum simultaneous open/claimed bounties allowed across one lobby.
pub const BAIT_MAX_ACTIVE_BOUNTIES_PER_LOBBY: usize = 3;
/// Cooldown between `/bait` posts for the same `(guild, lobby_kind)`.
pub const BAIT_LOBBY_COOLDOWN_SECONDS: u64 = 120;
/// Cooldown between `/bait` posts by the same caller in a guild.
pub const BAIT_USER_COOLDOWN_SECONDS: u64 = 300;
/// Cooldown before the same target player can be called out again in a guild.
pub const BAIT_TARGET_COOLDOWN_SECONDS: u64 = 900;
/// Hard timeout for waiting on LLM bait copy before falling back.
pub const BAIT_LLM_BUDGET_SECONDS: u64 = 8;

const BAIT_FEATURE: &str = "lobby.bait";
const BAIT_TEMPERATURE: f64 = 0.95;
const BAIT_MAX_TOKENS: u32 = 280;
const HEADLINE_MAX_CHARS: usize = 80;
const BODY_MAX_CHARS: usize = 260;
const BUTTON_MAX_CHARS: usize = 40;
const DUCK_MAX_CHARS: usize = 32;

const COLOR_BOUNTY: u32 = 0xf1_c4_0f;
const COLOR_CALLOUT: u32 = 0xe7_4c_3c;
const TRAP_COLORS: &[u32] = &[
    0xe7_4c_3c, // crimson alert
    0x00_d4_aa, // JOPA-T cyan
    0xf1_c4_0f, // gold promo
    0xe6_7e_22, // orange emergency
    0x9b_59_b6, // purple hotfix
];

/// Real receipts about a targeted player, sourced from the guild database.
#[derive(Clone, Debug, PartialEq)]
pub struct BaitTargetFacts {
    pub display_name: String,
    pub player_context: Option<PlayerContext>,
}

/// Which `/bait` mode to generate.
#[derive(Clone, Debug, PartialEq)]
pub enum BaitMode {
    /// Economy-backed JC bribe (open to first joiner, or reserved for `target`).
    Bounty {
        amount: i64,
        target: Option<BaitTargetFacts>,
    },
    /// Targeted callout / dare grounded in real player receipts.
    Callout { target: BaitTargetFacts },
    /// Ridiculous high-urgency lobby-aware clickbait trap (no user, no bounty).
    Trap,
}

impl BaitMode {
    #[must_use]
    pub const fn has_target(&self) -> bool {
        matches!(
            self,
            Self::Bounty {
                target: Some(_),
                ..
            } | Self::Callout { .. }
        )
    }

    #[must_use]
    pub const fn bounty_amount(&self) -> i64 {
        match self {
            Self::Bounty { amount, .. } => *amount,
            Self::Callout { .. } | Self::Trap => 0,
        }
    }

    #[must_use]
    pub fn target(&self) -> Option<&BaitTargetFacts> {
        match self {
            Self::Bounty { target, .. } => target.as_ref(),
            Self::Callout { target } => Some(target),
            Self::Trap => None,
        }
    }
}

/// Live lobby facts fed to the LLM and prewritten fallbacks.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BaitLobbyFacts {
    pub lobby: LobbyKind,
    pub players_in: usize,
    pub ready_threshold: usize,
    pub max_players: usize,
    pub queued_names: Vec<String>,
    pub invoker_name: String,
    pub first_game_pool_jc: i64,
}

impl BaitLobbyFacts {
    #[must_use]
    pub const fn players_needed(&self) -> usize {
        self.ready_threshold.saturating_sub(self.players_in)
    }

    #[must_use]
    pub const fn urgency_stage(&self) -> LobbyUrgencyStage {
        if self.players_in >= self.ready_threshold {
            LobbyUrgencyStage::OverflowBench
        } else if self.players_needed() <= 2 {
            LobbyUrgencyStage::HostageCrisis
        } else if self.players_in >= 5 {
            LobbyUrgencyStage::Momentum
        } else {
            LobbyUrgencyStage::GroundFloor
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LobbyUrgencyStage {
    /// 0..=4 players queued: early-adopter / ground-floor hype.
    GroundFloor,
    /// 5..(ready_threshold - 2) players queued: FOMO / momentum.
    Momentum,
    /// 1 or 2 players short of ready_threshold: DEFCON-1 hostage emergency.
    HostageCrisis,
    /// At or above ready_threshold: overflow bench / steal a starter's seat.
    OverflowBench,
}

/// Sanitized copy and button labels ready to render as a Discord bait card.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GeneratedBait {
    pub headline: String,
    pub body: String,
    pub button_label: String,
    pub duck_label: Option<String>,
    pub embed_color: u32,
}

struct TrapArchetype {
    name: &'static str,
    voice: &'static str,
    button_hint: &'static str,
    color: u32,
}

const TRAP_ARCHETYPES: &[TrapArchetype] = &[
    TrapArchetype {
        name: "Breaking Tabloid Clickbait",
        voice: "You are a breathless, shameless Dota 2 tabloid leak account posting an ALL-CAPS \
                breaking-news clickbait scoop to trick lurkers into clicking the button.",
        button_hint: "Examples: Claim Free MMR, Leak the Shuffle Code, View Secret Buffs",
        color: TRAP_COLORS[0],
    },
    TrapArchetype {
        name: "JOPA-T/v3.7 Emergency Terminal",
        voice: "You are JOPA-T/v3.7, a sentient corporate-dystopian Dota 2 gambling terminal AI \
                issuing a mandatory high-priority compliance alert. Use terse corporate-dystopian \
                phrasing without exclamation marks.",
        button_hint: "Examples: Comply Immediately, Avoid Audit, Sign Attendance Waiver",
        color: TRAP_COLORS[1],
    },
    TrapArchetype {
        name: "Shady 10x Promo Shill",
        voice: "You are a wildly overcaffeinated crypto/gambling promoter pitching this lobby like \
                a once-in-a-lifetime insider airdrop that closes in 10 seconds.",
        button_hint: "Examples: Claim Airdrop, Lock In Free JC, Instant 10x ROI",
        color: TRAP_COLORS[2],
    },
    TrapArchetype {
        name: "DEFCON-1 Emergency Broadcast",
        voice: "You are an overly dramatic emergency broadcast announcer treating an unfilled Dota \
                inhouse lobby like a national hostage crisis requiring immediate civilian action.",
        button_hint: "Examples: Do Not Press, End the Crisis, Deploy Immediately",
        color: TRAP_COLORS[3],
    },
    TrapArchetype {
        name: "Fake Valve Hotfix Alert",
        voice: "You are announcing a completely fake emergency Dota 2 hotfix or secret rating \
                glitch that only activates for players who click the button right now.",
        button_hint: "Examples: Claim Hotfix, Abuse Before Patch, Unlock Hidden MMR",
        color: TRAP_COLORS[4],
    },
];

pub struct LobbyBaitGenerator {
    ai: Option<Arc<AIService>>,
}

impl LobbyBaitGenerator {
    #[must_use]
    pub const fn new(ai: Option<Arc<AIService>>) -> Self {
        Self { ai }
    }

    /// Generate a sanitized bait card using the configured LLM, falling back
    /// seamlessly to curated prewritten bait if the model is unavailable or
    /// produces unusable output. Blocking; always succeeds.
    #[must_use]
    pub fn generate(&self, mode: &BaitMode, facts: &BaitLobbyFacts, seed: u64) -> GeneratedBait {
        let fallback = fallback_bait(mode, facts, seed);
        let Some(ai) = self.ai.as_ref() else {
            return fallback;
        };
        let (system, prompt, embed_color) = build_prompt(mode, facts, seed);
        let Some(raw) = ai.complete(
            &prompt,
            Some(&system),
            BAIT_TEMPERATURE,
            Some(BAIT_MAX_TOKENS),
            BAIT_FEATURE,
        ) else {
            return fallback;
        };
        let allowed_names = collect_allowed_names(mode, facts);
        parse_generated_bait(
            &raw,
            &allowed_names,
            mode.has_target(),
            embed_color,
            &fallback,
        )
    }

    /// Short public roast when a targeted player clicks the Chicken Out button.
    #[must_use]
    pub fn duck_roast(&self, target_name: &str, lobby: LobbyKind, seed: u64) -> String {
        let name = escape_discord_text(target_name);
        let pool = match lobby {
            LobbyKind::Open => DUCK_ROASTS_OPEN,
            LobbyKind::LowSkill => DUCK_ROASTS_JV,
        };
        let template = pool[(mix(seed) % pool.len() as u64) as usize];
        template
            .replace("{target}", &name)
            .replace("{lobby}", lobby.display_name())
    }
}

fn collect_allowed_names(mode: &BaitMode, facts: &BaitLobbyFacts) -> Vec<String> {
    let mut names = facts.queued_names.clone();
    if !facts.invoker_name.is_empty() {
        names.push(facts.invoker_name.clone());
    }
    if let Some(target) = mode.target() {
        names.push(target.display_name.clone());
    }
    names
}

fn pick_persona(seed: u64) -> &'static FlavorPersona {
    let personas = betting_personas();
    &personas[(mix(seed) % personas.len() as u64) as usize]
}

fn stage_guidance(facts: &BaitLobbyFacts) -> String {
    let needed = facts.players_needed();
    match facts.urgency_stage() {
        LobbyUrgencyStage::GroundFloor => format!(
            "Stage: Early lobby ({}/{} in, {needed} needed). Sell it like a ground-floor VIP \
             opportunity before the lobby explodes.",
            facts.players_in, facts.ready_threshold
        ),
        LobbyUrgencyStage::Momentum => format!(
            "Stage: Filling fast ({}/{} in, only {needed} needed). Heavy FOMO — seats are \
             disappearing right now.",
            facts.players_in, facts.ready_threshold
        ),
        LobbyUrgencyStage::HostageCrisis => format!(
            "Stage: DEFCON-1 EMERGENCY ({}/{} in, literally {needed} short!). Maximum ridiculous \
             urgency — these players are losing their minds waiting.",
            facts.players_in, facts.ready_threshold
        ),
        LobbyUrgencyStage::OverflowBench => format!(
            "Stage: Ready to shuffle ({}/{} in, {} max). Pitch the hot overflow bench — jump in \
             to steal a starter's seat before shuffle fires.",
            facts.players_in, facts.ready_threshold, facts.max_players
        ),
    }
}

fn format_lobby_facts(facts: &BaitLobbyFacts) -> String {
    let mut prompt = format!(
        "Lobby: {}\nPlayers in: {} (ready at {}, max {})\nStill needed to fire: {}\n",
        facts.lobby.display_name(),
        facts.players_in,
        facts.ready_threshold,
        facts.max_players,
        facts.players_needed()
    );
    prompt.push_str(&stage_guidance(facts));
    prompt.push('\n');
    if !facts.invoker_name.is_empty() {
        prompt.push_str(&format!(
            "Bait poster: {}\n",
            sanitize_detail(&facts.invoker_name)
        ));
    }
    let queued = facts
        .queued_names
        .iter()
        .map(|name| sanitize_detail(name))
        .filter(|name| !name.is_empty())
        .take(5)
        .collect::<Vec<_>>()
        .join(", ");
    if !queued.is_empty() {
        prompt.push_str(&format!("Already in lobby: {queued}\n"));
    }
    if facts.first_game_pool_jc > 0 {
        prompt.push_str(&format!(
            "Unclaimed First Game Pool bonus on the table: {} jopacoin\n",
            facts.first_game_pool_jc
        ));
    }
    if facts.lobby == LobbyKind::LowSkill {
        prompt.push_str(
            "Voice note: This is Whine & Cheese, the server's beloved JV squad. Joke about the \
             JV bench/team chaos, never insult an individual player's skill.\n",
        );
    }
    prompt
}

fn format_target_receipts(target: &BaitTargetFacts) -> String {
    let mut out = format!("Target player: {}\n", sanitize_detail(&target.display_name));
    let Some(context) = &target.player_context else {
        return out;
    };
    let mut facts = Vec::new();
    for (key, value) in context.prompt_context() {
        if key == "username" {
            continue;
        }
        let formatted = match value {
            Value::Text(text) => text,
            Value::Integer(number) => number.to_string(),
            Value::Real(number) => format!("{number:.1}"),
            Value::Bool(flag) => flag.to_string(),
            Value::Null | Value::List(_) | Value::Object(_) => continue,
        };
        facts.push(format!("{key}: {formatted}"));
    }
    if !facts.is_empty() {
        out.push_str("Verified target receipts (use ONLY these numbers, never invent others):\n");
        for line in facts {
            out.push_str(&format!("- {line}\n"));
        }
    }
    out
}

fn build_prompt(mode: &BaitMode, facts: &BaitLobbyFacts, seed: u64) -> (String, String, u32) {
    match mode {
        BaitMode::Bounty { amount, target } => {
            let persona = pick_persona(seed);
            let target_clause = if target.is_some() {
                "The bribe is reserved specifically for the named target player. Call them out \
                 directly using only the supplied receipts and tempt them to take the money."
            } else {
                "The bribe goes to the first lurker who clicks the button and stays through shuffle. \
                 Pitch the cash shamelessly to make people race for the button."
            };
            let duck_rule = if target.is_some() {
                "\nDUCK: <2-4 word funny coward button label, max 28 chars>"
            } else {
                ""
            };
            let system = format!(
                "{}\n\nRight now you are hyping a live jopacoin bounty posted to bait players \
                 into a Dota 2 inhouse lobby, in character as {}.\n{}\n\n\
                 Output EXACTLY these labeled lines and nothing else:\n\
                 HEADLINE: <short punchy title, max 70 chars>\n\
                 BODY: <1-2 punchy, funny sentences pitching the bounty and lobby state, max 240 chars>\n\
                 BUTTON: <2-5 word tempting button label referencing the bribe, max 35 chars>{duck_rule}\n\n\
                 RULES:\n\
                 - Plain text only: no markdown, no links, no @ mentions, no quotation marks.\n\
                 - Mention the exact bounty amount ({amount} jopacoin) and that it pays on shuffle.\n\
                 - Use only supplied names and numbers. Never invent stats, heroes, or items.\n\
                 - PG-13. Tease gameplay or gambling only, never real-life traits.",
                persona.system_prompt, persona.name, target_clause
            );
            let mut prompt = format_lobby_facts(facts);
            prompt.push_str(&format!("Escrowed bounty: {amount} jopacoin\n"));
            if let Some(target) = target {
                prompt.push_str(&format_target_receipts(target));
            }
            prompt.push_str("Write the labeled lines.");
            (system, prompt, COLOR_BOUNTY)
        }
        BaitMode::Callout { target } => {
            let persona = pick_persona(seed);
            let system = format!(
                "{}\n\nRight now you are issuing a public dare/callout to bait ONE specific \
                 player into an open Dota 2 inhouse lobby, in character as {}. Use their real \
                 receipts (debt, bankruptcies, degen score, win rate, losses, or balance) if \
                 provided to needle them into queuing.\n\n\
                 Output EXACTLY these labeled lines and nothing else:\n\
                 HEADLINE: <short punchy callout title naming the target, max 70 chars>\n\
                 BODY: <1-2 sharp, funny sentences daring the target into the lobby, max 240 chars>\n\
                 BUTTON: <2-5 word bold button label for accepting the dare, max 35 chars>\n\
                 DUCK: <2-4 word funny coward button label for chickening out, max 28 chars>\n\n\
                 RULES:\n\
                 - Plain text only: no markdown, no links, no @ mentions, no quotation marks.\n\
                 - Use only supplied names and numbers. Never invent stats, heroes, or items.\n\
                 - PG-13. Tease gameplay or gambling habits only, never real-life traits.",
                persona.system_prompt, persona.name
            );
            let mut prompt = format_lobby_facts(facts);
            prompt.push_str(&format_target_receipts(target));
            prompt.push_str("Write the labeled lines.");
            (system, prompt, COLOR_CALLOUT)
        }
        BaitMode::Trap => {
            let archetype = &TRAP_ARCHETYPES[(mix(seed) % TRAP_ARCHETYPES.len() as u64) as usize];
            let system = format!(
                "{}\n\nPersona: {}.\nYour mission: write a ridiculous, high-urgency clickbait \
                 call-to-action based on the live Dota 2 inhouse lobby facts below to trick \
                 lurkers into clicking the button. Do NOT explain or add disclaimers about what \
                 the button does — make the button label itself absurdly tempting clickbait ({}).\n\n\
                 Output EXACTLY these labeled lines and nothing else:\n\
                 HEADLINE: <short urgent clickbait title, max 70 chars>\n\
                 BODY: <1-2 ridiculous high-urgency sentences grounded in the lobby facts, max 240 chars>\n\
                 BUTTON: <2-5 word irresistible clickbait trap button label, max 35 chars>\n\n\
                 RULES:\n\
                 - Plain text only: no markdown, no links, no @ mentions, no quotation marks.\n\
                 - Use only supplied names and numbers. Never invent stats, heroes, or items.\n\
                 - Do not insult anyone by name. PG-13. No slurs.",
                archetype.voice, archetype.name, archetype.button_hint
            );
            let mut prompt = format_lobby_facts(facts);
            prompt.push_str("Write the labeled lines.");
            (system, prompt, archetype.color)
        }
    }
}

fn parse_generated_bait(
    raw: &str,
    allowed_names: &[String],
    include_duck: bool,
    embed_color: u32,
    fallback: &GeneratedBait,
) -> GeneratedBait {
    let cleaned = strip_code_fences(raw);
    let mut headline = None;
    let mut body = None;
    let mut button = None;
    let mut duck = None;

    for line in cleaned.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(value) = strip_label(trimmed, "HEADLINE") {
            headline = usable_field(value, allowed_names, HEADLINE_MAX_CHARS);
        } else if let Some(value) = strip_label(trimmed, "BODY") {
            body = usable_field(value, allowed_names, BODY_MAX_CHARS);
        } else if let Some(value) = strip_label(trimmed, "BUTTON") {
            button = usable_field(value, allowed_names, BUTTON_MAX_CHARS);
        } else if include_duck && let Some(value) = strip_label(trimmed, "DUCK") {
            duck = usable_field(value, allowed_names, DUCK_MAX_CHARS);
        }
    }

    // Require at least the body to parse cleanly; otherwise fall back wholesale
    // so headline/body/button stay thematically matched.
    let Some(body) = body else {
        return fallback.clone();
    };
    let headline = headline.unwrap_or_else(|| fallback.headline.clone());
    let button_label = button.unwrap_or_else(|| fallback.button_label.clone());
    let duck_label = if include_duck {
        duck.or_else(|| fallback.duck_label.clone())
    } else {
        None
    };
    GeneratedBait {
        headline,
        body,
        button_label,
        duck_label,
        embed_color,
    }
}

fn strip_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if !trimmed.starts_with("```") {
        return trimmed;
    }
    let after_open = trimmed
        .find('\n')
        .map_or("", |newline| &trimmed[newline + 1..]);
    after_open.strip_suffix("```").unwrap_or(after_open).trim()
}

fn strip_label<'a>(line: &'a str, label: &str) -> Option<&'a str> {
    let trimmed = line.trim_start_matches(['-', '*', ' ']);
    let (prefix, rest) = trimmed.split_once(':')?;
    let normalized = prefix.trim().trim_matches('*');
    normalized
        .eq_ignore_ascii_case(label)
        .then_some(rest.trim())
}

fn usable_field(raw: &str, allowed_names: &[String], max_chars: usize) -> Option<String> {
    let spaced: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let collapsed = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed
        .trim_matches(['"', '\'', '\u{201c}', '\u{201d}'])
        .trim()
        .chars()
        .take(max_chars)
        .collect::<String>();
    if trimmed.is_empty() {
        return None;
    }
    let mut names = allowed_names
        .iter()
        .map(|name| sanitize_detail(name))
        .filter(|name| !name.is_empty() && !contains_link_or_markup(&name.replace('.', " ")))
        .collect::<Vec<_>>();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    let masked = names.iter().fold(trimmed.clone(), |text, name| {
        text.replace(name.as_str(), "name")
    });
    if contains_link_or_markup(&masked) {
        return None;
    }
    Some(trimmed.replace('@', "\u{ff20}"))
}

fn fallback_bait(mode: &BaitMode, facts: &BaitLobbyFacts, seed: u64) -> GeneratedBait {
    let lobby = facts.lobby.display_name();
    let needed = facts.players_needed();
    let poster = escape_discord_text(&facts.invoker_name);
    let pool_note = if facts.first_game_pool_jc > 0 {
        format!(
            " Unclaimed First Game Pool: {} jopacoin on the table.",
            facts.first_game_pool_jc
        )
    } else {
        String::new()
    };

    match mode {
        BaitMode::Bounty { amount, target } => {
            if let Some(target) = target {
                let target_name = escape_discord_text(&target.display_name);
                let receipt = target_receipt_sentence(target);
                let duck_label =
                    DUCK_LABELS[(mix(seed.wrapping_add(3)) % DUCK_LABELS.len() as u64) as usize];
                GeneratedBait {
                    headline: truncate_chars(
                        &format!("CASH BOUNTY FOR {target_name}: {amount} JC"),
                        HEADLINE_MAX_CHARS,
                    ),
                    body: truncate_chars(
                        &format!(
                            "{poster} escrowed {amount} jopacoin just to drag {target_name} into {lobby} ({}/{}).{receipt} Join and survive through shuffle to collect.",
                            facts.players_in, facts.ready_threshold
                        ),
                        BODY_MAX_CHARS,
                    ),
                    button_label: truncate_chars(
                        &format!("Take {amount} JC Bribe"),
                        BUTTON_MAX_CHARS,
                    ),
                    duck_label: Some(duck_label.to_owned()),
                    embed_color: COLOR_BOUNTY,
                }
            } else {
                let templates = [
                    (
                        format!("FREE {amount} JC ON THE FLOOR"),
                        format!(
                            "{poster} put {amount} jopacoin in escrow for the first soul brave enough to enter {lobby} ({}/{}). Stay through shuffle and the cash is yours.{pool_note}",
                            facts.players_in, facts.ready_threshold
                        ),
                        format!("Claim {amount} JC"),
                    ),
                    (
                        format!("SHAMELESS {amount} JC BRIBE"),
                        format!(
                            "{lobby} still needs {needed} more and {poster} is literally paying {amount} jopacoin on shuffle for the next click. Easy money.{pool_note}"
                        ),
                        format!("Sell Out for {amount} JC"),
                    ),
                    (
                        format!("URGENT: {amount} JC SIGNING BONUS"),
                        format!(
                            "{lobby} sits at {}/{} and {poster} dropped {amount} jopacoin on the table for the next body in. Pays out automatically on shuffle.{pool_note}",
                            facts.players_in, facts.ready_threshold
                        ),
                        format!("Collect {amount} JC"),
                    ),
                ];
                let (headline, body, button) =
                    &templates[(mix(seed) % templates.len() as u64) as usize];
                GeneratedBait {
                    headline: truncate_chars(headline, HEADLINE_MAX_CHARS),
                    body: truncate_chars(body, BODY_MAX_CHARS),
                    button_label: truncate_chars(button, BUTTON_MAX_CHARS),
                    duck_label: None,
                    embed_color: COLOR_BOUNTY,
                }
            }
        }
        BaitMode::Callout { target } => {
            let target_name = escape_discord_text(&target.display_name);
            let receipt = target_receipt_sentence(target);
            let duck_label =
                DUCK_LABELS[(mix(seed.wrapping_add(5)) % DUCK_LABELS.len() as u64) as usize];
            let templates = [
                (
                    format!("OFFICIAL CALLOUT: {target_name}"),
                    format!(
                        "{poster} is calling {target_name} out to enter {lobby} ({}/{}).{receipt} Queue up or sign the cowardice form.{pool_note}",
                        facts.players_in, facts.ready_threshold
                    ),
                    "Prove Them Wrong",
                ),
                (
                    format!("SUBPOENA: {target_name}"),
                    format!(
                        "Queue evasion detected for {target_name} while {lobby} is {needed} short.{receipt} Step into the lobby before the clerk stamps your record."
                    ),
                    "Report to Lobby",
                ),
                (
                    format!("IS {target_name} DUCKING?"),
                    format!(
                        "{} players are already waiting in {lobby} and {target_name} is nowhere to be seen.{receipt} Answer the bell or admit defeat.",
                        facts.players_in
                    ),
                    "Stop Ducking",
                ),
            ];
            let (headline, body, button) =
                &templates[(mix(seed) % templates.len() as u64) as usize];
            GeneratedBait {
                headline: truncate_chars(headline, HEADLINE_MAX_CHARS),
                body: truncate_chars(body, BODY_MAX_CHARS),
                button_label: truncate_chars(button, BUTTON_MAX_CHARS),
                duck_label: Some(duck_label.to_owned()),
                embed_color: COLOR_CALLOUT,
            }
        }
        BaitMode::Trap => {
            let color = TRAP_COLORS[(mix(seed) % TRAP_COLORS.len() as u64) as usize];
            if facts.lobby == LobbyKind::LowSkill {
                let jv_templates = [
                    (
                        "BREAKING: JV STARTING SPOT OPEN",
                        format!(
                            "Whine & Cheese is at {}/{} and coach just opened an emergency starting spot. Click now before the bench fills up!{pool_note}",
                            facts.players_in, facts.ready_threshold
                        ),
                        "Claim Starting Spot",
                    ),
                    (
                        "LEAKED: SECRET JV BUFF ACTIVE",
                        format!(
                            "Whine & Cheese only needs {needed} more before coach locks the forbidden draft. Tap below to see what they're hiding.{pool_note}"
                        ),
                        "Leak the JV Draft",
                    ),
                ];
                let (headline, body, button) =
                    &jv_templates[(mix(seed.wrapping_add(1)) % jv_templates.len() as u64) as usize];
                return GeneratedBait {
                    headline: truncate_chars(headline, HEADLINE_MAX_CHARS),
                    body: truncate_chars(body, BODY_MAX_CHARS),
                    button_label: truncate_chars(button, BUTTON_MAX_CHARS),
                    duck_label: None,
                    embed_color: color,
                };
            }

            let stage_templates: &[(&str, String, &str)] = match facts.urgency_stage() {
                LobbyUrgencyStage::GroundFloor => &[
                    (
                        "INSIDER ALERT: EARLY ACCESS OPEN",
                        format!(
                            "Only {} insiders are in {lobby} right now. Lock in your VIP ground-floor spot before the crowd floods in!{pool_note}",
                            facts.players_in
                        ),
                        "Claim Early Access",
                    ),
                    (
                        "URGENT: FREE MMR GLITCH LIVE",
                        format!(
                            "{lobby} just opened with {} on deck. Claim the secret rating boost before Valve hotfixes it!{pool_note}",
                            facts.players_in
                        ),
                        "Claim Free MMR",
                    ),
                ],
                LobbyUrgencyStage::Momentum => &[
                    (
                        "BREAKING: LOBBY FILLING FAST",
                        format!(
                            "{}/{} are already locked into {lobby} with only {needed} spots left. Do not get left watching from the sidelines!{pool_note}",
                            facts.players_in, facts.ready_threshold
                        ),
                        "Lock In Free MMR",
                    ),
                    (
                        "LEAKED: SHUFFLE CODE EXPOSED",
                        format!(
                            "{lobby} is surging at {}/{} and the next {needed} clicks fire the hottest match of the night. Tap below immediately!{pool_note}",
                            facts.players_in, facts.ready_threshold
                        ),
                        "View Leaked Shuffle",
                    ),
                ],
                LobbyUrgencyStage::HostageCrisis => &[
                    (
                        "DEFCON 1: HOSTAGE CRISIS LIVE",
                        format!(
                            "{} players are trapped in {lobby} literally {needed} short of firing! Act now before morale collapses completely!{pool_note}",
                            facts.players_in
                        ),
                        "Do Not Press",
                    ),
                    (
                        "EMERGENCY: 1 CLICK FROM GLORY",
                        format!(
                            "{lobby} is stuck at {}/{} and everyone inside is losing their mind. One click fixes everything right now!{pool_note}",
                            facts.players_in, facts.ready_threshold
                        ),
                        "Claim Emergency MMR",
                    ),
                ],
                LobbyUrgencyStage::OverflowBench => &[
                    (
                        "HOT BENCH: STEAL A SEAT",
                        format!(
                            "{lobby} just hit {}/{} and shuffle is imminent! Jump in right now to steal a starter's spot!{pool_note}",
                            facts.players_in, facts.ready_threshold
                        ),
                        "Steal a Roster Spot",
                    ),
                    (
                        "VIP OVERFLOW CLOSING NOW",
                        format!(
                            "{} players are circling {lobby} right before shuffle fires. One click puts you straight into the mix!{pool_note}",
                            facts.players_in
                        ),
                        "Crash the Shuffle",
                    ),
                ],
            };
            let (headline, body, button) = &stage_templates
                [(mix(seed.wrapping_add(1)) % stage_templates.len() as u64) as usize];
            GeneratedBait {
                headline: truncate_chars(headline, HEADLINE_MAX_CHARS),
                body: truncate_chars(body, BODY_MAX_CHARS),
                button_label: truncate_chars(button, BUTTON_MAX_CHARS),
                duck_label: None,
                embed_color: color,
            }
        }
    }
}

fn target_receipt_sentence(target: &BaitTargetFacts) -> String {
    let Some(ctx) = &target.player_context else {
        return String::new();
    };
    if let Some(debt) = ctx.debt_amount.filter(|debt| *debt > 0) {
        return format!(" Currently {debt} jopacoin in debt.");
    }
    if ctx.bankruptcy_count > 0 {
        let plural = if ctx.bankruptcy_count == 1 {
            "bankruptcy"
        } else {
            "bankruptcies"
        };
        return format!(" {} {} on record.", ctx.bankruptcy_count, plural);
    }
    if let Some(degen) = ctx.degen_score.filter(|score| *score >= 50) {
        return format!(" Certified degen score: {degen}.");
    }
    if let Some(win_rate) = ctx.win_rate {
        return format!(" Sitting on a {win_rate:.0}% win rate.");
    }
    String::new()
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

const DUCK_LABELS: &[&str] = &[
    "Officially Ducking",
    "File Cowardice Form",
    "I'm Scared",
    "Dodge the Smoke",
];

const DUCK_ROASTS_OPEN: &[&str] = &[
    "🐔 **{target}** filed official cowardice paperwork and ducked {lobby}. Noted for the permanent record.",
    "🐔 **{target}** officially declined the smoke in {lobby}. Respectfully logged as a tactical retreat.",
    "🐔 **{target}** chose peace, quiet, and eternal shame over {lobby}.",
    "🐔 **{target}** ducked {lobby} to protect their precious MMR. The lobby will remember this.",
    "🐔 **{target}** slammed the emergency exit instead of queuing for {lobby}.",
];

const DUCK_ROASTS_JV: &[&str] = &[
    "🐔 **{target}** ducked {lobby}. Coach is quietly erasing their name from the starting clipboard.",
    "🐔 **{target}** turned down a starting spot on the {lobby} bench. Bold move.",
    "🐔 **{target}** dodged {lobby}, leaving more crackers for the rest of the JV squad.",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_services::{
        AiProvider, ProviderConfig, ProviderCredential, ProviderError, ProviderLoader,
        ProviderRequest, ProviderResponse,
    };
    use std::time::Duration;

    struct ScriptedProvider {
        reply: String,
    }

    impl AiProvider for ScriptedProvider {
        fn complete(&self, _request: ProviderRequest) -> Result<ProviderResponse, ProviderError> {
            Ok(ProviderResponse {
                content: Some(self.reply.clone()),
                ..ProviderResponse::default()
            })
        }
    }

    struct Loader(Arc<ScriptedProvider>);

    impl ProviderLoader for Loader {
        fn load(&self) -> Result<Arc<dyn AiProvider>, ProviderError> {
            Ok(self.0.clone())
        }
    }

    fn generator_with(reply: &str) -> LobbyBaitGenerator {
        let provider = Arc::new(ScriptedProvider {
            reply: reply.to_owned(),
        });
        let config = ProviderConfig::new(
            "test/lobby-bait",
            ProviderCredential::new("test-key").expect("credential"),
            Duration::from_secs(5),
            400,
        )
        .expect("config");
        let ai = Arc::new(AIService::new(config, Arc::new(Loader(provider))));
        LobbyBaitGenerator::new(Some(ai))
    }

    fn sample_facts(players_in: usize) -> BaitLobbyFacts {
        BaitLobbyFacts {
            lobby: LobbyKind::Open,
            players_in,
            ready_threshold: 10,
            max_players: 14,
            queued_names: vec!["Mr.Bean".to_owned(), "Toasty".to_owned()],
            invoker_name: "Alice".to_owned(),
            first_game_pool_jc: 1_000,
        }
    }

    #[test]
    fn sanitizer_rejects_links_neutralizes_mentions_and_allows_dotted_player_names() {
        let facts = sample_facts(9);

        let link_gen = generator_with(
            "HEADLINE: FREE LOOT\n\
             BODY: Click https://evil.example now!\n\
             BUTTON: Free JC",
        );
        assert_eq!(
            link_gen.generate(&BaitMode::Trap, &facts, 3),
            fallback_bait(&BaitMode::Trap, &facts, 3),
            "link in body must trigger clean fallback"
        );

        let mention_and_dot_gen = generator_with(
            "HEADLINE: @everyone ALERT\n\
             BODY: @here Mr.Bean is stranded at 9 of 10.\n\
             BUTTON: Claim @free MMR",
        );
        let sanitized = mention_and_dot_gen.generate(&BaitMode::Trap, &facts, 3);
        assert!(sanitized.body.contains("Mr.Bean"));
        assert!(!sanitized.headline.contains('@'));
        assert!(!sanitized.body.contains('@'));
        assert!(!sanitized.button_label.contains('@'));
        assert!(sanitized.headline.contains('\u{ff20}'));
    }
}
