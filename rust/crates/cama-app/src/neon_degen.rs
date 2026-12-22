//! Neon, the bot's running commentary: which events earn a line, how often, and
//! what the line says or shows. `/dig` lines live in [`crate::dig_neon`].

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use cama_db::neon_events::NeonEventRepository;
use cama_domain::clock::unix_now;
use cama_domain::discord_content::{UNKNOWN_PLAYER, readable_player_name};
use cama_domain::formatting::format_grouped;
use cama_domain::openskill::CamaOpenSkillSystem;
use fontdue::Font;
use gif::{Encoder, Frame, Repeat};

use crate::font_assets::{DejaVuFace, dejavu_font};
use crate::jopat_match_routing::{
    ContractGifRenderer, POST_MATCH_GIF_CHANCE, PostMatchGifPort, post_match_gif_theme,
};
use crate::jopat_post_match::{
    JopatPostMatchContext, SeededJopatChoice, choose_protocol, render_fallback,
};
use crate::neon_bigwin_media::{BigWinFlavor, BigWinSource, render_big_win};

#[must_use]
pub fn ansi_block(text: &str) -> String {
    format!("```ansi\n{text}\n```")
}

#[must_use]
pub fn ascii_box(lines: &[&str], width: usize) -> String {
    let width = width.max(2);
    let border = format!("+{}+", "-".repeat(width - 2));
    let mut output = vec![border.clone()];
    for line in lines {
        let visible = strip_sgr(line).chars().count();
        output.push(format!(
            "|{line}{}|",
            " ".repeat(width.saturating_sub(2 + visible))
        ));
    }
    output.push(border);
    output.join("\n")
}

fn strip_sgr(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for code in chars.by_ref() {
                if code == 'm' {
                    break;
                }
            }
        } else {
            output.push(character);
        }
    }
    output
}

/// The dice behind every Neon line.
#[derive(Clone, Debug)]
pub struct RollSource {
    random: fastrand::Rng,
    #[cfg(any(test, feature = "test-support"))]
    script: RollScript,
}

/// Rolls a test queued, and every chance that was rolled.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug, Default)]
struct RollScript {
    queued: std::collections::VecDeque<f64>,
    observed_chances: Vec<f64>,
}

impl RollSource {
    #[must_use]
    pub fn seeded(seed: u64) -> Self {
        Self {
            random: fastrand::Rng::with_seed(seed),
            #[cfg(any(test, feature = "test-support"))]
            script: RollScript::default(),
        }
    }

    fn sample(&mut self) -> f64 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(sample) = self.script.queued.pop_front() {
            return sample;
        }
        self.random.f64()
    }

    pub(crate) fn roll(&mut self, chance: f64) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        self.script.observed_chances.push(chance);
        self.sample() < chance
    }

    /// One of `options`, each equally likely.
    pub(crate) fn pick<T: Copy>(&mut self, options: &[T]) -> T {
        let index = (self.sample() * options.len() as f64) as usize;
        options[index.min(options.len() - 1)]
    }
}

#[must_use]
pub fn corrupt_text(text: &str, intensity: f64, random: &mut RollSource) -> String {
    const GLITCHES: &[char] = &[
        '@', '#', '$', '%', '&', '*', '!', '?', '~', '^', '|', '/', '\\', '<', '>', '{', '}', '[',
        ']',
    ];
    let intensity = intensity.clamp(0.0, 1.0);
    text.chars()
        .map(|character| {
            if character == ' ' || random.sample() >= intensity {
                character
            } else {
                random.pick(GLITCHES)
            }
        })
        .collect()
}

fn terminal_lines(lines: &[String]) -> String {
    ansi_block(&lines.join("\n"))
}

#[must_use]
pub fn render_balance_check(name: &str, balance: i64) -> String {
    terminal_lines(&[
        "[JOPA-T] CREDIT CHECK".into(),
        format!("Subject: {name}"),
        format!("Balance: {balance} JC"),
        "Risk profile: INADVISABLE".into(),
    ])
}

#[must_use]
pub fn render_bet_placed(amount: i64, team: &str, leverage: u8) -> String {
    terminal_lines(&[
        "[JOPA-T] WAGER ACCEPTED".into(),
        format!("Position: {amount} JC on {team}"),
        format!("Leverage: {leverage}x"),
    ])
}

#[must_use]
pub fn render_all_in_bet(name: &str, amount: i64, percentage: f64) -> String {
    terminal_lines(&[
        "ALL-IN DETECTED".into(),
        format!("Subject: {name}"),
        format!("Amount: {amount} JC"),
        format!("Portfolio exposure: {percentage:.0}%"),
        "Classification: TERMINAL".into(),
        "Risk assessment: VIOLENCE".into(),
        "Commitment level: MAXIMUM".into(),
        "Client chose violence.".into(),
    ])
}

#[must_use]
pub fn render_last_second_bet(name: &str, seconds_remaining: i64) -> String {
    terminal_lines(&[
        "BUZZER BEATER DETECTED".into(),
        format!("Subject: {name}"),
        format!("Time remaining: {seconds_remaining}s"),
        "Pattern: LAST_SECOND".into(),
        "Classification: INFORMATION OR DESPERATION".into(),
        "Probably desperation.".into(),
    ])
}

#[must_use]
pub fn render_first_leverage(name: &str, leverage: u8) -> String {
    terminal_lines(&[
        "[JOPA-T] MARGIN_ACCOUNT_OPENED".into(),
        format!("Client: {name}"),
        format!("First leverage: {leverage}x"),
        "Status: WELCOME TO THE DANGER ZONE".into(),
    ])
}

#[must_use]
pub fn render_bets_milestone(name: &str, total_bets: i64) -> String {
    terminal_lines(&[
        "BETTING CENTENNIAL".into(),
        format!("Subject: {name}"),
        format!("Total wagers: {total_bets}"),
        "Classification: COMMITTED".into(),
        format!("Milestone: {total_bets} bets"),
        "Status: TOO DEEP TO STOP".into(),
        "One hundred bets. Zero taken.".into(),
    ])
}

#[must_use]
pub fn render_tip(sender: &str, recipient: &str, amount: i64) -> String {
    terminal_lines(&[
        "[JOPA-T] TRANSFER OBSERVED".into(),
        format!("Sender: {sender}"),
        format!("Recipient: {recipient}"),
        format!("Amount: {amount} JC"),
    ])
}

#[must_use]
pub fn render_tip_surveillance(sender: &str, recipient: &str, amount: i64, fee: i64) -> String {
    terminal_lines(&[
        "SOCIAL SURVEILLANCE REPORT".into(),
        format!("Sender: {sender}"),
        format!("Recipient: {recipient}"),
        format!("Amount: {amount} JC"),
        format!("Reserve fee: {fee} JC"),
    ])
}

#[must_use]
pub fn render_loan_taken(amount: i64, total_owed: i64) -> String {
    terminal_lines(&[
        "[JOPA-T] CREDIT FACILITY".into(),
        format!("Principal: {amount} JC"),
        format!("Total owed: {total_owed} JC"),
    ])
}

#[must_use]
pub fn render_cooldown_hit(command: &str) -> String {
    terminal_lines(&[
        "[JOPA-T] REQUEST DENIED".into(),
        format!("Protocol {command} remains on cooldown."),
    ])
}

#[must_use]
pub fn render_bankruptcy_filing(name: &str, debt: i64, filing_number: u32) -> String {
    terminal_lines(&[
        "BANKRUPTCY FILING ACCEPTED".into(),
        format!("Client: {name}"),
        format!("Debt cleared: {debt} JC"),
        format!("Filing number: {filing_number}"),
    ])
}

#[must_use]
pub fn render_debt_collector(name: &str, debt: i64) -> String {
    terminal_lines(&[
        "DEBT COLLECTION PROTOCOL".into(),
        format!("Debtor: {name}"),
        format!("Exposure: {debt} JC"),
    ])
}

#[must_use]
pub fn render_system_breach(name: &str) -> String {
    terminal_lines(&[
        "SYSTEM BREACH".into(),
        format!("Client {name} reached the debt floor."),
    ])
}

#[must_use]
pub fn render_balance_zero(name: &str) -> String {
    terminal_lines(&[
        "BALANCE ZERO".into(),
        format!("Client {name} has no remaining collateral."),
    ])
}

#[must_use]
pub fn render_negative_loan(name: &str, amount: i64, new_debt: i64) -> String {
    terminal_lines(&[
        "RECURSIVE DEBT DETECTED".into(),
        format!("Client: {name}"),
        format!("Loan: {amount} JC. Debt: {new_debt} JC"),
    ])
}

#[must_use]
pub fn render_wheel_bankrupt(name: &str, loss: i64) -> String {
    terminal_lines(&[
        "WHEEL BANKRUPT OUTCOME".into(),
        format!("Client: {name}"),
        format!("Loss: {} JC", loss.abs()),
    ])
}

#[must_use]
pub fn render_lightning_bolt(total: i64, players: usize, overlay: bool) -> String {
    if overlay {
        terminal_lines(&[
            "LIGHTNING TAX ASSESSMENT".into(),
            format!("Accounts levied: {players}"),
            format!("Total extracted: {total} JC"),
            "Destination: NONPROFIT_FUND".into(),
            "The people suffer quietly. The fund grows.".into(),
        ])
    } else {
        terminal_lines(&[
            "[JOPA-T] LIGHTNING_EVENT processed.".into(),
            format!("{players} accounts taxed. {total} JC redistributed to nonprofit."),
        ])
    }
}

#[must_use]
pub fn render_don_win(name: &str, balance: i64) -> String {
    terminal_lines(&[
        "DOUBLE OR NOTHING: WIN".into(),
        format!("Client: {name}"),
        format!("Balance: {balance} JC"),
    ])
}

#[must_use]
pub fn render_don_lose(name: &str, risk: i64) -> String {
    terminal_lines(&[
        "DOUBLE OR NOTHING: LOSS".into(),
        format!("Client: {name}"),
        format!("Risk liquidated: {risk} JC"),
    ])
}

#[must_use]
pub fn render_don_loss_box(name: &str, risk: i64) -> String {
    terminal_lines(&[
        "DOUBLE OR NOTHING SETTLEMENT".into(),
        ascii_box(
            &[&format!("Client: {name}"), &format!("Loss: {risk} JC")],
            38,
        ),
    ])
}

#[must_use]
pub fn render_coinflip(winner: &str, loser: &str) -> String {
    terminal_lines(&[
        "DRAFT COINFLIP".into(),
        format!("Winner: {winner}"),
        format!("Loser: {loser}"),
    ])
}

#[must_use]
pub fn render_bomb_pot(pool: i64, contributors: i64) -> String {
    terminal_lines(&[
        "BOMB POT DETONATED".into(),
        "==============================".into(),
        "Type: MANDATORY CONTRIBUTION".into(),
        format!("Pool size: {pool} JC"),
        format!("Victims: {contributors}"),
        "==============================".into(),
        "Consent: NOT REQUIRED".into(),
        "Escape: IMPOSSIBLE".into(),
    ])
}

#[must_use]
pub fn render_captain_symmetry(captain1: &str, captain2: &str, diff: i64) -> String {
    terminal_lines(&[
        "CAPTAIN SYMMETRY".into(),
        format!("{captain1} vs {captain2}"),
        format!("Rating delta: {diff}"),
        "Outcome: uncertain".into(),
    ])
}

#[must_use]
pub fn render_registration(name: &str) -> String {
    terminal_lines(&["CLIENT REGISTRATION".into(), format!("New subject: {name}")])
}

#[must_use]
pub fn render_lobby_join(name: &str, queue_position: usize, random: &mut RollSource) -> String {
    const CLOSING_LINES: &[&str] = &[
        "The countdown begins.",
        "Seat reserved. Excuses loading.",
        "Confidence accepted. Results may vary.",
        "One more volunteer for the incident report.",
        "Your evening has entered matchmaking.",
        "Optimism detected. Logging for review.",
        "Queue secured. Judgment pending.",
        "The queue grows. So do expectations.",
    ];
    terminal_lines(&[
        "QUEUE JOIN".into(),
        format!("Client: {name}"),
        format!("Position: {queue_position}"),
        random.pick(CLOSING_LINES).into(),
    ])
}

#[must_use]
pub fn render_gamba_spectator(name: &str) -> String {
    terminal_lines(&[
        "SPECTATOR MODE".into(),
        format!("Client: {name}"),
        "Not playing. Just watching.".into(),
    ])
}

#[must_use]
pub fn render_rivalry_detected(player1: &str, player2: &str, games: u32, winrate: f64) -> String {
    terminal_lines(&[
        "RIVALRY DETECTED".into(),
        format!("{player1} vs {player2}"),
        format!("Games against: {games}"),
        format!("Win rate: {winrate:.1}%"),
    ])
}

/// An encoded animation, ready to attach to a message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GifAsset {
    pub kind: &'static str,
    pub bytes: Vec<u8>,
    pub frame_durations_ms: Vec<u32>,
}

impl GifAsset {
    #[must_use]
    pub fn terminal_crash(name: &str, filing_number: u32) -> Self {
        // Pillow stores GIF delays in centiseconds, so its 80, 85, ... 175 ms
        // phase is decoded as 80, 80, 90, ... 170 ms.  Keep the encoded
        // timings here so the Rust asset has the same 58-frame/68.1-second
        // playback contract as create_terminal_crash_gif.
        let mut durations = vec![120; 10];
        durations.extend((0..20).map(|frame| 80 + (frame / 2) * 10));
        durations.extend([60; 20]);
        // Pillow coalesces the five identical black frames into one 1.1 s
        // frame and the blank reboot line into its preceding frame.  Encode
        // the same optimized 58-frame sequence rather than retaining
        // invisible duplicate frames in the Rust GIF.
        durations.push(1_100);
        durations.extend([300; 4]);
        durations.push(600);
        durations.push(300);
        durations.push(60_000);

        let mut random = RollSource::seeded(scene_seed(&(name, filing_number)));
        render_neon_animation(
            "terminal_crash",
            &durations,
            scene_seed(&(name, filing_number, "terminal_crash")),
            |frame, canvas| {
                if frame < 10 {
                    canvas.text_centered("JOPA-T/v3.7 TERMINAL", 20, COLOR_GREEN, 2);
                    canvas.text_left(
                        &format!("> Processing filing #{filing_number}..."),
                        20,
                        60,
                        COLOR_DIM_GREEN,
                        1,
                    );
                    canvas.text_left(&format!("> Debtor: {name}"), 20, 80, COLOR_DIM_GREEN, 1);
                    canvas.text_left("> Status: PROCESSING", 20, 100, COLOR_YELLOW, 1);
                    if frame.is_multiple_of(2) {
                        canvas.text_left("> _", 20, 120, COLOR_GREEN, 1);
                    }
                    return;
                }

                if frame < 30 {
                    let phase_frame = frame - 10;
                    let intensity = phase_frame as f64 / 20.0;
                    let header = corrupt_text("JOPA-T/v3.7 TERMINAL", intensity * 0.5, &mut random);
                    let header_color = if phase_frame < 7 {
                        COLOR_GREEN
                    } else if phase_frame < 14 {
                        COLOR_YELLOW
                    } else {
                        COLOR_RED
                    };
                    canvas.text_centered(&header, 20, header_color, 2);

                    let visible_errors = (phase_frame / 2 + 1).min(8);
                    for error_index in 0..visible_errors {
                        let original = match error_index {
                            0 => "ERR: COMPASSION_MODULE overflow".to_owned(),
                            1 => "WARN: Dignity buffer underrun".to_owned(),
                            2 => "ERR: Faith_in_humanity.dll CORRUPT".to_owned(),
                            3 => "FATAL: Too many bankruptcies".to_owned(),
                            4 => format!("ERR: Cannot process filing #{filing_number}"),
                            5 => "WARN: System patience EXCEEDED".to_owned(),
                            6 => "ERR: STACK OVERFLOW in empathy.c".to_owned(),
                            _ => "SEGFAULT at 0xDEADBEEF".to_owned(),
                        };
                        let displayed = if random.sample() < intensity * 0.3 {
                            corrupt_text(&original, 0.4, &mut random)
                        } else {
                            original
                        };
                        let color = if displayed.contains("FATAL") || displayed.contains("SEGFAULT")
                        {
                            COLOR_RED
                        } else {
                            COLOR_YELLOW
                        };
                        canvas.text_left(&displayed, 20, 60 + error_index as i32 * 16, color, 1);
                    }

                    if phase_frame > 10 {
                        let glitch_bands = 3 + (random.sample() * 8.0) as i32;
                        for band in 0..glitch_bands {
                            let y = (random.sample() * 290.0) as i32;
                            let offset = (random.sample() * 31.0) as i32 - 15;
                            let color = if band % 2 == 0 {
                                COLOR_DARK_RED
                            } else {
                                COLOR_DIM_GREEN
                            };
                            canvas.fill_rect(offset, y, offset + 70, y + 2, color);
                        }
                    }
                    return;
                }

                if frame < 50 {
                    let phase_frame = frame - 30;
                    let block_count = 10 + phase_frame * 3;
                    for _ in 0..block_count {
                        let left = (random.sample() * 360.0) as i32;
                        let top = (random.sample() * 290.0) as i32;
                        let width = 10 + (random.sample() * 50.0) as i32;
                        let height = 2 + (random.sample() * 6.0) as i32;
                        let color = match (random.sample() * 4.0) as u8 {
                            0 => COLOR_RED,
                            1 => COLOR_GREEN,
                            2 => COLOR_PINK,
                            _ => COLOR_CYAN,
                        };
                        canvas.fill_rect(left, top, left + width, top + height, color);
                    }

                    if random.sample() > 0.3 {
                        let crash_text = match (random.sample() * 5.0) as u8 {
                            0 => "SYSTEM FAILURE".to_owned(),
                            1 => "KERNEL PANIC".to_owned(),
                            2 => "FATAL ERROR".to_owned(),
                            3 => format!("BANKRUPTCY #{filing_number} CAUSED CRASH"),
                            _ => "TERMINAL UNRESPONSIVE".to_owned(),
                        };
                        let y = 80 + (random.sample() * 120.0) as i32;
                        canvas.text_centered(&crash_text, y, COLOR_RED, 2);
                    }
                    return;
                }

                if frame == 50 {
                    // Python deliberately holds a black screen before reboot.
                    canvas.fill(COLOR_BLACK);
                    return;
                }

                let reboot_lines = [
                    "JOPA-T/v3.7 REBOOTING...".to_owned(),
                    "Memory check... OK".to_owned(),
                    "Ledger integrity... OK".to_owned(),
                    format!("Bankruptcy #{filing_number}... FILED"),
                    format!("Client {name}... NOTED"),
                    String::new(),
                    "The system endures.".to_owned(),
                    "It always does.".to_owned(),
                ];
                let visible_lines = match frame {
                    51 => 1,
                    52 => 2,
                    53 => 3,
                    54 => 4,
                    55 => 5,
                    // The sixth Python logical frame only repeats the fifth
                    // frame (its line is empty), so Pillow folds its delay
                    // into frame 55.
                    56 => 7,
                    _ => 8,
                };
                for (line_index, line) in reboot_lines.iter().enumerate().take(visible_lines) {
                    if !line.is_empty() {
                        let color = match line_index {
                            0 | 6 => COLOR_GREEN,
                            3 => COLOR_RED,
                            4 => COLOR_YELLOW,
                            _ => COLOR_DIM_GREEN,
                        };
                        canvas.text_left(line, 20, 40 + line_index as i32 * 18, color, 1);
                    }
                }
            },
        )
    }
}

pub(crate) const NEON_GIF_WIDTH: u16 = 400;
pub(crate) const NEON_GIF_HEIGHT: u16 = 300;
pub(crate) const COLOR_BLACK: u8 = 0;
pub(crate) const COLOR_GREEN: u8 = 1;
pub(crate) const COLOR_CYAN: u8 = 2;
pub(crate) const COLOR_PINK: u8 = 3;
pub(crate) const COLOR_RED: u8 = 4;
pub(crate) const COLOR_YELLOW: u8 = 5;
pub(crate) const COLOR_DIM_GREEN: u8 = 6;
pub(crate) const COLOR_DIM_CYAN: u8 = 7;
pub(crate) const COLOR_DARK_RED: u8 = 8;

// The Python generators draw a CRT-black terminal with a small fixed set of
// neon accents. Keeping one global palette makes these generated attachments
// seekable and compact, while still allowing the authored scenes to vary with
// every user/economy input.
const NEON_GIF_PALETTE: &[u8] = &[
    10, 10, 15, 0, 255, 65, 0, 255, 255, 255, 0, 128, 255, 30, 30, 255, 220, 0, 0, 120, 30, 0, 100,
    100, 80, 0, 0,
];

#[derive(Clone, Debug)]
pub(crate) struct NeonCanvas {
    width: u16,
    height: u16,
    pixels: Vec<u8>,
}

impl NeonCanvas {
    fn new() -> Self {
        Self::with_size(NEON_GIF_WIDTH, NEON_GIF_HEIGHT)
    }

    pub(crate) fn with_size(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            pixels: vec![COLOR_BLACK; usize::from(width) * usize::from(height)],
        }
    }

    pub(crate) fn fill(&mut self, color: u8) {
        self.pixels.fill(color);
    }

    pub(crate) fn pixel(&mut self, x: i32, y: i32, color: u8) {
        if (0..i32::from(self.width)).contains(&x) && (0..i32::from(self.height)).contains(&y) {
            self.pixels[y as usize * usize::from(self.width) + x as usize] = color;
        }
    }

    pub(crate) fn line(&mut self, mut x0: i32, mut y0: i32, x1: i32, y1: i32, color: u8) {
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut error = dx + dy;
        loop {
            self.pixel(x0, y0, color);
            if x0 == x1 && y0 == y1 {
                break;
            }
            let twice = 2 * error;
            if twice >= dy {
                error += dy;
                x0 += sx;
            }
            if twice <= dx {
                error += dx;
                y0 += sy;
            }
        }
    }

    pub(crate) fn rect(&mut self, left: i32, top: i32, right: i32, bottom: i32, color: u8) {
        self.line(left, top, right, top, color);
        self.line(right, top, right, bottom, color);
        self.line(right, bottom, left, bottom, color);
        self.line(left, bottom, left, top, color);
    }

    pub(crate) fn circle(&mut self, center_x: i32, center_y: i32, radius: i32, color: u8) {
        let radius = radius.max(0);
        let squared = radius.saturating_mul(radius);
        for y in -radius..=radius {
            for x in -radius..=radius {
                if x.saturating_mul(x).saturating_add(y.saturating_mul(y)) <= squared {
                    self.pixel(center_x + x, center_y + y, color);
                }
            }
        }
    }

    pub(crate) fn fill_rect(&mut self, left: i32, top: i32, right: i32, bottom: i32, color: u8) {
        for y in top..=bottom {
            self.line(left, y, right, y, color);
        }
    }

    pub(crate) fn text_left(&mut self, text: &str, x: i32, y: i32, color: u8, scale: i32) {
        let mut cursor = x;
        for character in text.chars() {
            self.glyph(character, cursor, y, color, scale);
            cursor += 6 * scale;
        }
    }

    pub(crate) fn text_centered(&mut self, text: &str, y: i32, color: u8, scale: i32) {
        let width = text.chars().count() as i32 * 6 * scale;
        self.text_left(text, (i32::from(self.width) - width) / 2, y, color, scale);
    }

    pub(crate) fn text_centered_dejavu(
        &mut self,
        text: &str,
        y: i32,
        color: u8,
        pixel_size: f32,
        bold: bool,
    ) {
        let Some(font) = neon_font(bold) else {
            self.text_centered(text, y, color, if pixel_size >= 16.0 { 2 } else { 1 });
            return;
        };
        let width = neon_text_width(text, pixel_size, font);
        let ascent = font
            .horizontal_line_metrics(pixel_size)
            .map_or(pixel_size, |metrics| metrics.ascent);
        let baseline = y as f32 + ascent;
        let mut pen_x = (f32::from(self.width) - width) / 2.0;
        let mut previous = None;
        for character in text.chars() {
            if let Some(previous) = previous {
                pen_x += font
                    .horizontal_kern(previous, character, pixel_size)
                    .unwrap_or_default();
            }
            let (metrics, bitmap) = font.rasterize(character, pixel_size);
            let origin_x = pen_x.round() as i32 + metrics.xmin;
            let origin_y = baseline.round() as i32
                - metrics.ymin
                - i32::try_from(metrics.height).unwrap_or_default();
            for glyph_y in 0..metrics.height {
                for glyph_x in 0..metrics.width {
                    if bitmap[glyph_y * metrics.width + glyph_x] < 48 {
                        continue;
                    }
                    self.pixel(
                        origin_x + i32::try_from(glyph_x).unwrap_or_default(),
                        origin_y + i32::try_from(glyph_y).unwrap_or_default(),
                        color,
                    );
                }
            }
            pen_x += metrics.advance_width;
            previous = Some(character);
        }
    }

    pub(crate) fn glyph(&mut self, character: char, left: i32, top: i32, color: u8, scale: i32) {
        let rows = glyph_rows(character);
        for (row, bits) in rows.iter().copied().enumerate() {
            for column in 0..5 {
                if bits & (1 << (4 - column)) != 0 {
                    self.fill_rect(
                        left + column * scale,
                        top + row as i32 * scale,
                        left + (column + 1) * scale - 1,
                        top + (row as i32 + 1) * scale - 1,
                        color,
                    );
                }
            }
        }
    }
}

fn neon_font(bold: bool) -> Option<&'static Font> {
    dejavu_font(if bold {
        DejaVuFace::SansMonoBold
    } else {
        DejaVuFace::SansMono
    })
}

fn neon_text_width(text: &str, pixel_size: f32, font: &Font) -> f32 {
    let mut width = 0.0_f32;
    let mut previous = None;
    for character in text.chars() {
        if let Some(previous) = previous {
            width += font
                .horizontal_kern(previous, character, pixel_size)
                .unwrap_or_default();
        }
        width += font.metrics(character, pixel_size).advance_width;
        previous = Some(character);
    }
    width
}

fn glyph_rows(character: char) -> [u8; 7] {
    match character.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0F, 0x10, 0x10, 0x10, 0x10, 0x10, 0x0F],
        'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0F, 0x10, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x1F],
        'J' => [0x01, 0x01, 0x01, 0x01, 0x11, 0x11, 0x0E],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0A],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x10, 0x1E, 0x01, 0x01, 0x1E],
        '6' => [0x0E, 0x10, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x01, 0x0E],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '/' => [0x01, 0x02, 0x04, 0x08, 0x10, 0x00, 0x00],
        '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        _ => [0; 7],
    }
}

fn score_color(score: i64) -> u8 {
    if score < 60 {
        COLOR_GREEN
    } else if score < 80 {
        COLOR_YELLOW
    } else {
        COLOR_RED
    }
}

fn scene_seed<T: std::hash::Hash + ?Sized>(value: &T) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

pub(crate) fn render_neon_animation<F>(
    kind: &'static str,
    durations: &[u32],
    seed: u64,
    mut draw: F,
) -> GifAsset
where
    F: FnMut(usize, &mut NeonCanvas),
{
    let mut bytes = Vec::new();
    {
        let mut encoder = Encoder::new(
            &mut bytes,
            NEON_GIF_WIDTH,
            NEON_GIF_HEIGHT,
            NEON_GIF_PALETTE,
        )
        .expect("fixed Neon palette is valid");
        encoder
            .set_repeat(Repeat::Finite(1))
            .expect("Neon GIF repeat marker is valid");
        for (index, duration_ms) in durations.iter().copied().enumerate() {
            let mut canvas = NeonCanvas::new();
            draw(index, &mut canvas);
            // Deterministic phosphor speckles make otherwise identical scene
            // phases visibly animate without adding a second palette.
            if index % 3 == 0 {
                let mut state = seed.wrapping_add(index as u64 * 0x9e37_79b9);
                for _ in 0..8 {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    canvas.pixel(
                        (state % 390 + 5) as i32,
                        ((state >> 16) % 280 + 10) as i32,
                        COLOR_DIM_GREEN,
                    );
                }
            }
            let mut frame = Frame {
                width: NEON_GIF_WIDTH,
                height: NEON_GIF_HEIGHT,
                delay: u16::try_from(duration_ms / 10).expect("Neon GIF delay fits centiseconds"),
                buffer: Cow::Owned(canvas.pixels),
                ..Frame::default()
            };
            frame.dispose = gif::DisposalMethod::Keep;
            encoder
                .write_frame(&frame)
                .expect("Neon GIF frame is valid");
        }
    }
    GifAsset {
        kind,
        bytes,
        frame_durations_ms: durations.to_vec(),
    }
}

/// Render an indexed GIF using the same deterministic canvas as the terminal
/// Neon family, but with an authored attachment size/palette.  Dig's quiet
/// dungeon animations are a separate production family from the 400x300
/// terminal chrome, so keeping this seam explicit prevents the two live
/// contracts from silently sharing dimensions or palette assumptions.
pub(crate) fn render_sized_neon_animation<F>(
    kind: &'static str,
    width: u16,
    height: u16,
    palette: &[u8],
    durations: &[u32],
    mut draw: F,
) -> GifAsset
where
    F: FnMut(usize, &mut NeonCanvas),
{
    let mut bytes = Vec::new();
    {
        let mut encoder = Encoder::new(&mut bytes, width, height, palette)
            .expect("fixed sized Neon palette is valid");
        encoder
            .set_repeat(Repeat::Finite(1))
            .expect("sized Neon GIF repeat marker is valid");
        for (index, duration_ms) in durations.iter().copied().enumerate() {
            let mut canvas = NeonCanvas::with_size(width, height);
            draw(index, &mut canvas);
            let mut frame = Frame {
                width,
                height,
                delay: u16::try_from(duration_ms / 10)
                    .expect("sized Neon GIF delay fits centiseconds"),
                buffer: Cow::Owned(canvas.pixels),
                ..Frame::default()
            };
            frame.dispose = gif::DisposalMethod::Keep;
            encoder
                .write_frame(&frame)
                .expect("sized Neon GIF frame is valid");
        }
    }
    GifAsset {
        kind,
        bytes,
        frame_durations_ms: durations.to_vec(),
    }
}

#[must_use]
pub fn create_void_welcome_gif(name: &str) -> GifAsset {
    let mut durations = vec![150; 10];
    durations.extend([400; 8]);
    durations.extend([200; 14]);
    durations.push(60_000);
    render_neon_animation(
        "void_welcome",
        &durations,
        scene_seed(name),
        |frame, canvas| {
            if frame < 10 {
                canvas.text_left("> _", 20, 140, COLOR_DIM_GREEN, 2);
                return;
            }
            if frame < 18 {
                let lines = [
                    "> INITIALIZING...",
                    "> NEW CLIENT DETECTED",
                    &format!("> IDENTITY: {name}"),
                    "> FIRST BANKRUPTCY RECORDED",
                    "> Welcome to the void.",
                    "> The system sees you now.",
                    "> There is no going back.",
                ];
                for (index, line) in lines.iter().enumerate().take(frame - 9) {
                    canvas.text_left(line, 20, 30 + index as i32 * 20, COLOR_DIM_GREEN, 1);
                }
                return;
            }
            canvas.text_left("> new client accepted", 20, 30, COLOR_DIM_GREEN, 1);
            canvas.text_left(&format!("> identity: {name}"), 20, 50, COLOR_CYAN, 1);
            canvas.text_centered("DEBTOR #1", 210, COLOR_GREEN, 3);
            canvas.text_centered("CLASSIFICATION: FRESH", 250, COLOR_DIM_GREEN, 1);
            if frame.is_multiple_of(2) {
                canvas.rect(18, 18, 382, 282, COLOR_DIM_GREEN);
            }
        },
    )
}

#[must_use]
pub fn create_debt_collector_gif(name: &str, debt: i64) -> GifAsset {
    let durations = (0..40)
        .map(|frame| if frame == 39 { 60_000 } else { 80 })
        .collect::<Vec<_>>();
    render_neon_animation(
        "debt_collector",
        &durations,
        scene_seed(&(name, debt)),
        |frame, canvas| {
            let scan_y = (frame as i32 * 300 / 40).min(299);
            canvas.line(0, scan_y, 399, scan_y, COLOR_RED);
            canvas.line(
                0,
                (scan_y - 2).max(0),
                399,
                (scan_y - 2).max(0),
                COLOR_DARK_RED,
            );
            if scan_y > 40 {
                canvas.text_centered("DEBT COLLECTION", 30, COLOR_RED, 2);
            }
            if scan_y > 70 {
                canvas.text_centered("==============================", 55, COLOR_RED, 1);
            }
            if scan_y > 100 {
                canvas.text_left(&format!("DEBTOR: {name}"), 20, 85, COLOR_RED, 1);
            }
            if scan_y > 130 {
                canvas.text_left(&format!("AMOUNT: {debt} JC"), 20, 105, COLOR_RED, 1);
            }
            if scan_y > 160 {
                canvas.text_left("STATUS: MAXIMUM DEBT", 20, 125, COLOR_RED, 1);
            }
            if scan_y > 190 {
                canvas.text_left("ACTION: GARNISHMENT", 20, 145, COLOR_RED, 1);
            }
            if scan_y > 245 {
                canvas.text_centered("ALL WINNINGS SEIZED", 200, COLOR_YELLOW, 2);
            }
        },
    )
}

#[must_use]
pub fn create_freefall_gif(name: &str, start_balance: i64, end_balance: i64) -> GifAsset {
    let durations = (0..45)
        .map(|frame| {
            if frame == 44 {
                60_000
            } else {
                let nominal = 60 + frame as u32 * 80 / 44;
                (nominal / 10) * 10
            }
        })
        .collect::<Vec<_>>();
    render_neon_animation(
        "freefall",
        &durations,
        scene_seed(&(name, start_balance, end_balance)),
        |frame, canvas| {
            let progress = frame as i64 * 1_000 / 44;
            let current = start_balance + (end_balance - start_balance) * progress / 1_000;
            canvas.text_centered("BALANCE UPDATE", 15, COLOR_RED, 1);
            canvas.text_left(&format!("CLIENT: {name}"), 20, 40, COLOR_DIM_GREEN, 1);
            let color = if progress < 500 {
                COLOR_GREEN
            } else {
                COLOR_RED
            };
            canvas.text_centered(&current.to_string(), 120, color, 4);
            canvas.text_centered("JC", 175, COLOR_DIM_GREEN, 2);
            for trail in 1..=frame.min(8) {
                let value = start_balance
                    + (end_balance - start_balance) * (progress - trail as i64 * 20).max(0) / 1_000;
                canvas.text_centered(
                    &value.to_string(),
                    175 + trail as i32 * 18,
                    COLOR_DARK_RED,
                    1,
                );
            }
            if progress > 800 {
                let status = if end_balance == 0 {
                    "FINAL: ZERO"
                } else {
                    "FINAL: DEBT"
                };
                canvas.text_centered(status, 260, COLOR_RED, 1);
            }
        },
    )
}

#[must_use]
pub fn create_degen_certificate_gif(name: &str, score: i64) -> GifAsset {
    let mut durations = vec![60; 25];
    durations.extend([200; 9]);
    durations.push(60_000);
    render_neon_animation(
        "degen_certificate",
        &durations,
        scene_seed(&(name, score)),
        |frame, canvas| {
            if frame < 20 {
                let shown = score.saturating_mul(frame as i64) / 19;
                canvas.text_centered("DEGEN SCORE ANALYSIS", 20, COLOR_DIM_GREEN, 1);
                canvas.text_centered(&format!("SUBJECT: {name}"), 45, COLOR_DIM_CYAN, 1);
                canvas.text_centered(&shown.to_string(), 100, score_color(shown), 5);
                canvas.text_centered("/ 100", 160, COLOR_DIM_GREEN, 1);
                canvas.rect(60, 205, 340 - 60, 220, COLOR_DIM_GREEN);
                canvas.fill_rect(
                    61,
                    206,
                    61 + (278 * shown.clamp(0, 100) / 100) as i32,
                    219,
                    score_color(shown),
                );
            } else if frame < 25 {
                canvas.fill(if frame.is_multiple_of(2) {
                    COLOR_RED
                } else {
                    COLOR_DARK_RED
                });
                canvas.text_centered("ACHIEVEMENT", 120, COLOR_YELLOW, 3);
            } else {
                canvas.rect(10, 10, 389, 289, COLOR_YELLOW);
                canvas.rect(15, 15, 384, 284, COLOR_DIM_GREEN);
                canvas.text_centered("ACHIEVEMENT UNLOCKED", 30, COLOR_YELLOW, 2);
                canvas.text_centered("LEGENDARY DEGEN", 85, COLOR_RED, 2);
                canvas.text_centered(&format!("SCORE: {score}"), 125, COLOR_YELLOW, 1);
                canvas.text_centered(&format!("CERTIFIED TO: {name}"), 160, COLOR_CYAN, 1);
                canvas.text_centered("FINANCIAL RUIN", 230, COLOR_GREEN, 1);
            }
        },
    )
}

#[must_use]
pub fn create_don_coin_flip_gif(name: &str, balance_lost: i64) -> GifAsset {
    let mut durations = vec![60; 15];
    durations.extend((0..15).map(|frame| 100 + frame * 30));
    durations.extend((0..20).map(|frame| {
        if frame == 19 {
            60_000
        } else {
            let nominal = 80 + frame * 60 / 19;
            (nominal / 10) * 10
        }
    }));
    render_neon_animation(
        "don_coin_flip",
        &durations,
        scene_seed(&(name, balance_lost)),
        |frame, canvas| {
            canvas.text_centered("DOUBLE OR NOTHING", 15, COLOR_YELLOW, 1);
            canvas.text_left(&format!("CLIENT: {name}"), 20, 40, COLOR_DIM_GREEN, 1);
            canvas.text_left(
                &format!("AT RISK: {balance_lost} JC"),
                20,
                58,
                COLOR_YELLOW,
                1,
            );
            if frame < 15 {
                let width = ((frame as i32 * 8) % 120 - 60).abs().max(10);
                canvas.rect(200 - width / 2, 105, 200 + width / 2, 155, COLOR_YELLOW);
                canvas.text_centered(
                    if frame.is_multiple_of(2) {
                        "DOUBLE"
                    } else {
                        "NOTHING"
                    },
                    118,
                    if frame.is_multiple_of(2) {
                        COLOR_GREEN
                    } else {
                        COLOR_RED
                    },
                    2,
                );
            } else if frame < 30 {
                canvas.text_centered("NOTHING", 118, COLOR_RED, 2);
                canvas.text_centered(
                    if frame < 27 {
                        "CALCULATING..."
                    } else {
                        "RESULT:"
                    },
                    170,
                    COLOR_YELLOW,
                    1,
                );
            } else {
                let progress = (frame - 30) as i64 * 1_000 / 19;
                let current = balance_lost.saturating_mul(1_000 - progress) / 1_000;
                canvas.text_centered("RESULT: NOTHING", 45, COLOR_RED, 1);
                canvas.text_centered(&current.to_string(), 115, COLOR_RED, 4);
                canvas.text_centered("JC", 170, COLOR_DIM_GREEN, 1);
                if frame == 49 {
                    canvas.text_centered("BALANCE: 0 JC", 245, COLOR_RED, 1);
                }
            }
        },
    )
}

#[must_use]
pub fn create_bomb_pot_gif(pool: i64, contributors: i64) -> GifAsset {
    let mut durations = vec![100; 15];
    durations.extend([60; 10]);
    durations.extend([200; 14]);
    durations.push(60_000);
    render_neon_animation(
        "bomb_pot",
        &durations,
        scene_seed(&(pool, contributors)),
        |frame, canvas| {
            if frame < 15 {
                let countdown = 15 - frame;
                canvas.text_centered("BOMB POT", 20, COLOR_RED, 2);
                canvas.text_centered("MANDATORY CONTRIBUTION", 50, COLOR_YELLOW, 1);
                canvas.text_centered(
                    &countdown.to_string(),
                    105,
                    if countdown > 5 {
                        COLOR_GREEN
                    } else {
                        COLOR_RED
                    },
                    5,
                );
                canvas.text_centered(
                    &format!("POOL: {} JC", pool * frame as i64 / 14),
                    175,
                    COLOR_DIM_GREEN,
                    1,
                );
                canvas.text_centered(
                    &format!("CONTRIBUTORS: {contributors}"),
                    200,
                    COLOR_DIM_GREEN,
                    1,
                );
            } else if frame < 25 {
                canvas.fill(if frame.is_multiple_of(2) {
                    COLOR_RED
                } else {
                    COLOR_YELLOW
                });
                canvas.text_centered("DETONATED", 120, COLOR_RED, 2);
                if frame > 18 {
                    canvas.text_centered(&format!("POOL: {pool} JC"), 170, COLOR_YELLOW, 2);
                }
            } else {
                canvas.text_centered("BOMB POT COMPLETE", 25, COLOR_RED, 2);
                canvas.text_centered(&format!("POOL: {pool} JC"), 110, COLOR_YELLOW, 2);
                canvas.text_centered(
                    &format!("CONTRIBUTORS: {contributors}"),
                    155,
                    COLOR_DIM_GREEN,
                    1,
                );
                canvas.text_centered("CONSENT: NOT REQUIRED", 215, COLOR_RED, 1);
                canvas.text_centered("ESCAPE: IMPOSSIBLE", 240, COLOR_RED, 1);
            }
        },
    )
}

/// Native counterpart of Python's `create_streak_record_gif`. The three
/// authored phases are kept explicit (count-up, record flash, certificate)
/// so the media contract remains seekable instead of collapsing to a static
/// fallback when the runtime has no font/image provider.
#[must_use]
pub fn create_streak_record_gif(name: &str, streak: i64) -> GifAsset {
    let mut durations = vec![60; 20];
    durations.extend([80; 10]);
    durations.extend([200; 14]);
    durations.push(60_000);
    render_neon_animation(
        "streak_record",
        &durations,
        scene_seed(&(name, streak)),
        |frame, canvas| {
            if frame < 20 {
                let shown = streak.saturating_mul(frame as i64) / 19;
                canvas.text_centered("WIN STREAK", 20, COLOR_GREEN, 2);
                canvas.text_centered(&format!("SUBJECT: {name}"), 50, COLOR_DIM_GREEN, 1);
                canvas.text_centered(&shown.to_string(), 95, COLOR_GREEN, 5);
                canvas.rect(60, 205, 340, 220, COLOR_DIM_GREEN);
                canvas.fill_rect(61, 206, 61 + (278 * frame as i32 / 19), 219, COLOR_GREEN);
            } else if frame < 30 {
                let flash = (150 - (frame - 20) * 15).clamp(0, 255);
                canvas.fill(if flash > 75 {
                    COLOR_DARK_RED
                } else {
                    COLOR_BLACK
                });
                canvas.text_centered("PERSONAL RECORD", 25, COLOR_YELLOW, 2);
                canvas.text_centered(&streak.to_string(), 95, COLOR_GREEN, 5);
                canvas.text_centered("CONSECUTIVE WINS", 175, COLOR_GREEN, 1);
                for sparkle in 0..(5 + (frame - 20).min(7)) {
                    let x = 35 + ((sparkle * 53 + frame * 17) % 330) as i32;
                    let y = 35 + ((sparkle * 29 + frame * 11) % 190) as i32;
                    canvas.pixel(
                        x,
                        y,
                        if sparkle.is_multiple_of(2) {
                            COLOR_CYAN
                        } else {
                            COLOR_YELLOW
                        },
                    );
                }
            } else {
                canvas.rect(10, 10, 389, 289, COLOR_GREEN);
                canvas.text_centered("ANOMALY DETECTED", 30, COLOR_GREEN, 2);
                canvas.text_centered(&format!("WIN X{streak}"), 115, COLOR_GREEN, 2);
                canvas.text_centered("STATUS: UNPRECEDENTED", 155, COLOR_YELLOW, 1);
                canvas.text_centered(&format!("SUBJECT: {name}"), 195, COLOR_DIM_CYAN, 1);
                canvas.text_centered("THE ALGORITHM ADJUSTS", 245, COLOR_DIM_GREEN, 1);
            }
        },
    )
}

/// Render the bounded text receipt used by the games-milestone hook.
#[must_use]
pub fn render_games_milestone(name: &str, total_games: i64) -> String {
    let tier = match total_games {
        10 => "BRONZE",
        50 => "SILVER",
        100 => "GOLD",
        200 => "DIAMOND",
        _ => "LEGENDARY",
    };
    terminal_lines(&[
        "GAMES MILESTONE".into(),
        "====================================".into(),
        format!("Subject: {name}"),
        format!("Games completed: {total_games}"),
        format!("Classification: {tier}"),
        "====================================".into(),
        "Milestone achieved.".into(),
        "Status: NOTED".into(),
        "You cannot leave.".into(),
        "None of them ever leave.".into(),
    ])
}

/// Render the bounded text receipt used by the personal win-streak hook.
#[must_use]
pub fn render_win_streak_record(name: &str, streak: i64) -> String {
    terminal_lines(&[
        "ANOMALY DETECTED".into(),
        "====================================".into(),
        format!("Subject: {name}"),
        format!("Pattern: WIN x{streak}"),
        "Status: UNPRECEDENTED".into(),
        "====================================".into(),
        "PERSONAL_RECORD_BROKEN".into(),
        format!("New streak: {streak}"),
        "Classification: HOT".into(),
        "The algorithm adjusts.".into(),
        "The system takes notice.".into(),
    ])
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NeonResult {
    pub text_block: Option<String>,
    pub gif_file: Option<GifAsset>,
}

impl NeonResult {
    #[must_use]
    pub fn text(text_block: impl Into<String>) -> Self {
        Self {
            text_block: Some(text_block.into()),
            gif_file: None,
        }
    }

    pub(crate) fn with_gif(mut self, gif: GifAsset) -> Self {
        self.gif_file = Some(gif);
        self
    }
}

/// Deployment settings for Neon lines.
#[derive(Clone, Debug, PartialEq)]
pub struct NeonConfig {
    pub enabled: bool,
    /// How long a player waits between ordinary lines.
    pub cooldown_seconds: i64,
    /// The betting service's debt floor; reaching it is an event of its own.
    pub max_debt: i64,
    /// A win of `bigwin_min_payout` or more is announced with a chance that
    /// climbs from `bigwin_floor` to 95% at `bigwin_full_payout`.
    pub bigwin_floor: f64,
    pub bigwin_full_payout: i64,
    pub bigwin_min_payout: i64,
    /// Chance of an ordinary `/dig` line before its scale raises it.
    pub dig_chance: f64,
}

impl Default for NeonConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cooldown_seconds: 60,
            max_debt: 500,
            bigwin_floor: 0.05,
            bigwin_full_payout: 5_000,
            bigwin_min_payout: 500,
            dig_chance: 0.12,
        }
    }
}

/// Decides whether an event earns a Neon line, and renders it.
pub struct NeonDegenService {
    pub(crate) config: NeonConfig,
    /// When each player last got a line, by player and guild.
    last_fired: HashMap<(i64, i64), i64>,
    events: NeonEventRepository,
    player_names: Arc<dyn NeonPlayerNames>,
    pub(crate) rolls: RollSource,
}

/// Readable display names for the players Neon copy names. Lookups must be
/// cache-only, because Neon runs under its service lock on async paths.
pub trait NeonPlayerNames: Send + Sync {
    fn cached_display_name(&self, guild_id: i64, discord_id: i64) -> Option<String>;
}

impl NeonDegenService {
    #[must_use]
    pub fn new(
        config: NeonConfig,
        events: NeonEventRepository,
        player_names: Arc<dyn NeonPlayerNames>,
    ) -> Self {
        Self {
            config: NeonConfig {
                max_debt: config.max_debt.max(0),
                bigwin_floor: if config.bigwin_floor.is_finite() {
                    config.bigwin_floor.clamp(0.0, 0.95)
                } else {
                    0.05
                },
                bigwin_full_payout: config.bigwin_full_payout.max(1),
                ..config
            },
            last_fired: HashMap::new(),
            events,
            player_names,
            rolls: RollSource::seeded(fastrand::u64(..)),
        }
    }

    /// Queue the next rolls; a roll of 0.0 always fires and 1.0 never does.
    #[cfg(any(test, feature = "test-support"))]
    pub fn queue_rolls(&mut self, samples: impl IntoIterator<Item = f64>) {
        self.rolls.script.queued.extend(samples);
    }

    /// Every chance rolled so far.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn observed_chances(&self) -> &[f64] {
        &self.rolls.script.observed_chances
    }

    /// The readable name Neon shows for a player: never an ID or part of one.
    fn player_label(&self, discord_id: i64, guild_id: i64) -> String {
        self.player_names
            .cached_display_name(guild_id, discord_id)
            .and_then(|name| readable_player_name(&name).map(str::to_owned))
            .unwrap_or_else(|| UNKNOWN_PLAYER.to_owned())
    }

    /// Whether Neon is on and the player's cooldown has passed.
    pub(crate) fn ready(&self, discord_id: i64, guild_id: i64) -> bool {
        self.config.enabled
            && self
                .last_fired
                .get(&(discord_id, guild_id))
                .is_none_or(|last| unix_now() - last >= self.config.cooldown_seconds)
    }

    pub(crate) fn mark_fired(&mut self, discord_id: i64, guild_id: i64) {
        self.last_fired.insert((discord_id, guild_id), unix_now());
    }

    /// Claim a one-time line for a player. False when it already fired or the
    /// claim cannot be saved, so it is never posted twice.
    fn claim_once(&self, discord_id: i64, guild_id: i64, event: &str, layer: i64) -> bool {
        self.events
            .claim_one_time_event(discord_id, guild_id, event, layer)
            .unwrap_or(false)
    }

    #[must_use]
    pub fn on_balance_check(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        balance: i64,
    ) -> Option<NeonResult> {
        if !self.ready(discord_id, guild_id) || !self.rolls.roll(0.30) {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(render_balance_check(
            &self.player_label(discord_id, guild_id),
            balance,
        )))
    }

    /// A command refused because its cooldown is still running.
    #[must_use]
    pub fn on_cooldown_hit(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        cooldown_type: &str,
    ) -> Option<NeonResult> {
        if !self.ready(discord_id, guild_id) || !self.rolls.roll(0.40) {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(render_cooldown_hit(cooldown_type)))
    }

    /// A losing `/gamba` spin. Falling to zero or below from 100 JC or more has
    /// a second chance at the freefall animation.
    #[must_use]
    pub fn on_wheel_loss(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        loss: i64,
        balance_before: i64,
        balance_after: i64,
    ) -> Option<NeonResult> {
        if !self.config.enabled {
            return None;
        }
        let name = self.player_label(discord_id, guild_id);
        let result = if self.rolls.roll(0.30) {
            NeonResult::text(render_wheel_bankrupt(&name, loss))
        } else if balance_before >= 100 && balance_after <= 0 && self.rolls.roll(0.25) {
            NeonResult {
                text_block: None,
                gif_file: Some(create_freefall_gif(&name, balance_before, balance_after)),
            }
        } else {
            return None;
        };
        self.mark_fired(discord_id, guild_id);
        Some(result)
    }

    /// A win worth announcing, from `/gamba`, a prediction market or a match.
    #[must_use]
    pub fn on_big_win(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        source: BigWinSource,
        payout: i64,
        flavor: BigWinFlavor,
    ) -> Option<NeonResult> {
        if payout < self.config.bigwin_min_payout || !self.ready(discord_id, guild_id) {
            return None;
        }
        let fraction = (payout as f64 / self.config.bigwin_full_payout as f64).clamp(0.0, 1.0);
        let chance = self.config.bigwin_floor + (0.95 - self.config.bigwin_floor) * fraction;
        if !self.rolls.roll(chance) {
            return None;
        }
        let gif = render_big_win(
            &self.player_label(discord_id, guild_id),
            payout,
            source,
            flavor,
        )
        .ok()?;
        self.mark_fired(discord_id, guild_id);
        Some(
            NeonResult::text(ansi_block(&format!(
                "[LEDGER] +{} JC settled. The house keeps receipts on winners too.",
                format_grouped(payout)
            )))
            .with_gif(gif),
        )
    }

    /// A lost bet that left the player at the debt limit or at zero. This and a
    /// leveraged loss ignore the cooldown: a match posts at most one line.
    #[must_use]
    pub fn on_bet_lost(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        new_balance: i64,
    ) -> Option<NeonResult> {
        if !self.config.enabled {
            return None;
        }
        if new_balance <= -self.config.max_debt && self.rolls.roll(0.90) {
            self.mark_fired(discord_id, guild_id);
            return Some(NeonResult::text(render_system_breach(
                &self.player_label(discord_id, guild_id),
            )));
        }
        if new_balance == 0 && self.rolls.roll(0.70) {
            self.mark_fired(discord_id, guild_id);
            return Some(NeonResult::text(render_balance_zero(
                &self.player_label(discord_id, guild_id),
            )));
        }
        None
    }

    /// A bet at 5x or more that left the player in debt.
    #[must_use]
    pub fn on_leverage_loss(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        leverage: i64,
        new_balance: i64,
    ) -> Option<NeonResult> {
        if !self.config.enabled || leverage < 5 || new_balance >= 0 || !self.rolls.roll(0.80) {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        let debt = new_balance.saturating_abs();
        let text = render_debt_collector(&self.player_label(discord_id, guild_id), debt);
        if new_balance <= -self.config.max_debt && self.rolls.roll(0.30) {
            return Some(NeonResult::text(text).with_gif(create_debt_collector_gif(
                &self.player_label(discord_id, guild_id),
                debt,
            )));
        }
        Some(NeonResult::text(text))
    }

    /// The wheel's server-wide tax.
    #[must_use]
    pub fn on_lightning_bolt(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        total_taxed: i64,
        players_hit: usize,
    ) -> Option<NeonResult> {
        if !self.ready(discord_id, guild_id) || !self.rolls.roll(0.20) {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(render_lightning_bolt(
            total_taxed,
            players_hit,
            total_taxed >= 500,
        )))
    }

    /// A bankruptcy filing always gets a line; the first and every one from the
    /// third on come with an animation.
    #[must_use]
    pub fn on_bankruptcy(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        display_name: &str,
        debt_cleared: i64,
        filing_number: u32,
    ) -> Option<NeonResult> {
        if !self.config.enabled {
            return None;
        }
        let text = render_bankruptcy_filing(display_name, debt_cleared, filing_number);
        self.mark_fired(discord_id, guild_id);
        let result = if filing_number == 1 {
            NeonResult::text(text).with_gif(create_void_welcome_gif(display_name))
        } else if filing_number >= 3 {
            NeonResult::text(text).with_gif(GifAsset::terminal_crash(display_name, filing_number))
        } else {
            NeonResult::text(text)
        };
        Some(result)
    }

    #[must_use]
    pub fn on_bet_placed(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        amount: i64,
        leverage: u8,
        team: &str,
    ) -> Option<NeonResult> {
        if !self.ready(discord_id, guild_id) {
            return None;
        }
        let chance = if leverage == 1 { 0.10 } else { 0.20 };
        if !self.rolls.roll(chance) {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(render_bet_placed(amount, team, leverage)))
    }

    /// A stake of at least 90% of the balance before the bet.
    #[must_use]
    pub fn on_all_in_bet(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        amount: i64,
        balance_before: i64,
    ) -> Option<NeonResult> {
        if balance_before <= 0 {
            return None;
        }
        let percentage = amount as f64 / balance_before as f64 * 100.0;
        if percentage < 90.0 || !self.ready(discord_id, guild_id) || !self.rolls.roll(0.35) {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(render_all_in_bet(
            &self.player_label(discord_id, guild_id),
            amount,
            percentage,
        )))
    }

    /// A bet in the final minute of the window.
    #[must_use]
    pub fn on_last_second_bet(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        seconds_remaining: i64,
    ) -> Option<NeonResult> {
        if !(1..=60).contains(&seconds_remaining)
            || !self.ready(discord_id, guild_id)
            || !self.rolls.roll(0.05)
        {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(render_last_second_bet(
            &self.player_label(discord_id, guild_id),
            seconds_remaining,
        )))
    }

    /// A player's first leveraged wager, announced once.
    #[must_use]
    pub fn on_first_leverage_bet(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        leverage: u8,
    ) -> Option<NeonResult> {
        if !self.config.enabled
            || leverage < 2
            || !self.rolls.roll(0.80)
            || !self.claim_once(discord_id, guild_id, "first_leverage", 1)
        {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(render_first_leverage(
            &self.player_label(discord_id, guild_id),
            leverage,
        )))
    }

    /// A player's hundredth bet, announced once.
    #[must_use]
    pub fn on_100_bets_milestone(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        total_bets: i64,
    ) -> Option<NeonResult> {
        if !self.config.enabled
            || total_bets != 100
            || !self.rolls.roll(0.50)
            || !self.claim_once(discord_id, guild_id, "100_bets", 2)
        {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(render_bets_milestone(
            &self.player_label(discord_id, guild_id),
            total_bets,
        )))
    }

    /// A tip: a rare surveillance report, otherwise a transfer notice.
    #[must_use]
    pub fn on_tip(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        sender: &str,
        recipient: &str,
        amount: i64,
        fee: i64,
    ) -> Option<NeonResult> {
        if !self.ready(discord_id, guild_id) {
            return None;
        }
        if self.rolls.roll(0.05) {
            self.mark_fired(discord_id, guild_id);
            return Some(NeonResult::text(render_tip_surveillance(
                sender, recipient, amount, fee,
            )));
        }
        if self.rolls.roll(0.20) {
            self.mark_fired(discord_id, guild_id);
            return Some(NeonResult::text(render_tip(sender, recipient, amount)));
        }
        None
    }

    #[must_use]
    pub fn on_loan(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        amount: i64,
        total_owed: i64,
        is_negative: bool,
    ) -> Option<NeonResult> {
        if !self.config.enabled {
            return None;
        }
        let text = if is_negative {
            if !self.rolls.roll(0.80) {
                return None;
            }
            NeonResult::text(render_negative_loan(
                &self.player_label(discord_id, guild_id),
                amount,
                -total_owed.abs(),
            ))
        } else {
            if !self.ready(discord_id, guild_id) || !self.rolls.roll(0.50) {
                return None;
            }
            NeonResult::text(render_loan_taken(amount, total_owed))
        };
        self.mark_fired(discord_id, guild_id);
        Some(text)
    }

    /// A match debrief. Remarkable results are likelier to get one, and results
    /// with a scene of their own may come with it.
    #[must_use]
    pub fn on_post_match_debrief(&mut self, context: &JopatPostMatchContext) -> Option<NeonResult> {
        if !self.config.enabled {
            return None;
        }
        let extreme = context.payout >= 750
            || context.loss >= 500
            || context.leverage >= 5
            || context.bankruptcy_count >= 2
            || context
                .degen_score
                .as_ref()
                .and_then(|value| value.as_str().parse::<f64>().ok())
                .is_some_and(|score| score >= 95.0)
            || context
                .rating_change
                .as_ref()
                .and_then(|value| value.as_str().parse::<f64>().ok())
                .is_some_and(|change| change.abs() >= 40.0)
            || context
                .expected_win_prob
                .as_ref()
                .and_then(|value| value.as_str().parse::<f64>().ok())
                .is_some_and(|probability| probability <= 0.30)
            || context.streak.abs() >= 7;
        let notable = context.payout >= 500
            || context.loss >= 200
            || context.leverage >= 3
            || context.bankruptcy_count > 0
            || context
                .degen_score
                .as_ref()
                .and_then(|value| value.as_str().parse::<f64>().ok())
                .is_some_and(|score| score >= 80.0)
            || context
                .rating_change
                .as_ref()
                .and_then(|value| value.as_str().parse::<f64>().ok())
                .is_some_and(|change| change.abs() >= 20.0)
            || context
                .expected_win_prob
                .as_ref()
                .and_then(|value| value.as_str().parse::<f64>().ok())
                .is_some_and(|probability| probability < 0.45)
            || context.streak.abs() >= 4;
        let chance = if extreme {
            0.75
        } else if notable {
            0.55
        } else {
            0.35
        };
        if !self.rolls.roll(chance) {
            return None;
        }
        let seed = u64::try_from(context.payout.max(0))
            .unwrap_or_default()
            .wrapping_mul(31)
            .wrapping_add(u64::try_from(context.loss.max(0)).unwrap_or_default())
            .wrapping_add(u64::try_from(context.streak.saturating_abs()).unwrap_or_default());
        let mut choice = SeededJopatChoice::new(seed);
        let protocol = choose_protocol(context, &mut choice);
        let fallback = render_fallback(protocol, context, &mut choice);
        if let Some(spec) = post_match_gif_theme(context)
            && self.rolls.roll(POST_MATCH_GIF_CHANCE)
        {
            let mut renderer = ContractGifRenderer;
            if let Ok(gif) = renderer.render(&spec) {
                return Some(NeonResult::text(fallback).with_gif(gif));
            }
        }
        Some(NeonResult::text(fallback))
    }

    /// A Degen Score of 90 or more, announced once.
    #[must_use]
    pub fn on_degen_milestone(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        degen_score: u8,
    ) -> Option<NeonResult> {
        if !self.config.enabled
            || degen_score < 90
            || !self.claim_once(discord_id, guild_id, "degen_90", 3)
        {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(
            NeonResult::text(terminal_lines(&[
                "ACHIEVEMENT UNLOCKED".into(),
                format!("Degen Score: {degen_score}"),
                "Classification: LEGENDARY".into(),
            ]))
            .with_gif(create_degen_certificate_gif(
                &self.player_label(discord_id, guild_id),
                i64::from(degen_score),
            )),
        )
    }

    /// The 10th, 50th, 100th, 200th and 500th game; from 100 on with a
    /// certificate.
    #[must_use]
    pub fn on_games_milestone(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        total_games: i64,
    ) -> Option<NeonResult> {
        if !matches!(total_games, 10 | 50 | 100 | 200 | 500)
            || !self.ready(discord_id, guild_id)
            || !self.rolls.roll(0.10)
        {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        let name = self.player_label(discord_id, guild_id);
        let text = render_games_milestone(&name, total_games);
        if total_games >= 100 {
            Some(NeonResult::text(text).with_gif(create_degen_certificate_gif(&name, total_games)))
        } else {
            Some(NeonResult::text(text))
        }
    }

    /// A personal-best streak of five or more wins; from eight on with an
    /// animation.
    #[must_use]
    pub fn on_win_streak_record(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        current_streak: i64,
        previous_best: i64,
    ) -> Option<NeonResult> {
        if current_streak < 5
            || current_streak <= previous_best
            || !self.ready(discord_id, guild_id)
            || !self.rolls.roll(0.20)
        {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        let name = self.player_label(discord_id, guild_id);
        let text = render_win_streak_record(&name, current_streak);
        if current_streak >= 8 {
            Some(NeonResult::text(text).with_gif(create_streak_record_gif(&name, current_streak)))
        } else {
            Some(NeonResult::text(text))
        }
    }

    /// A one-sided head-to-head record over at least ten games. It ignores the
    /// cooldown.
    #[must_use]
    pub fn on_rivalry_detected(
        &mut self,
        guild_id: i64,
        player1_id: i64,
        player2_id: i64,
        games_against: i64,
        winrate_vs: f64,
    ) -> Option<NeonResult> {
        if !self.config.enabled
            || games_against < 10
            || !winrate_vs.is_finite()
            || (30.0 < winrate_vs && winrate_vs < 70.0)
            || !self.rolls.roll(0.01)
        {
            return None;
        }
        Some(NeonResult::text(render_rivalry_detected(
            &self.player_label(player1_id, guild_id),
            &self.player_label(player2_id, guild_id),
            u32::try_from(games_against.max(0)).unwrap_or(u32::MAX),
            winrate_vs,
        )))
    }

    #[must_use]
    pub fn on_double_or_nothing(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        won: bool,
        balance_at_risk: i64,
        final_balance: i64,
    ) -> Option<NeonResult> {
        if !self.config.enabled {
            return None;
        }
        let name = self.player_label(discord_id, guild_id);
        let result = if won {
            NeonResult::text(render_don_win(&name, final_balance))
        } else if balance_at_risk > 100 && self.rolls.roll(0.18) {
            NeonResult::text(render_don_loss_box(&name, balance_at_risk))
                .with_gif(create_don_coin_flip_gif(&name, balance_at_risk))
        } else if balance_at_risk > 50 && self.rolls.roll(0.80) {
            NeonResult::text(render_don_loss_box(&name, balance_at_risk))
        } else {
            NeonResult::text(render_don_lose(&name, balance_at_risk))
        };
        self.mark_fired(discord_id, guild_id);
        Some(result)
    }

    #[must_use]
    pub fn on_draft_coinflip(
        &mut self,
        guild_id: i64,
        winner_id: i64,
        loser_id: i64,
    ) -> Option<NeonResult> {
        if !self.config.enabled || !self.rolls.roll(0.40) {
            return None;
        }
        Some(NeonResult::text(render_coinflip(
            &self.player_label(winner_id, guild_id),
            &self.player_label(loser_id, guild_id),
        )))
    }

    /// Captains rated within fifty points of each other.
    #[must_use]
    pub fn on_captain_symmetry(
        &mut self,
        guild_id: i64,
        captain1_id: i64,
        captain2_id: i64,
        rating_diff: i64,
    ) -> Option<NeonResult> {
        let diff = rating_diff.saturating_abs();
        if !self.config.enabled || diff > 50 || !self.rolls.roll(0.20) {
            return None;
        }
        Some(NeonResult::text(render_captain_symmetry(
            &self.player_label(captain1_id, guild_id),
            &self.player_label(captain2_id, guild_id),
            diff,
        )))
    }

    /// The pool of a bomb-pot match.
    #[must_use]
    pub fn on_bomb_pot(&mut self, pool_amount: i64, contributor_count: i64) -> Option<NeonResult> {
        if !self.config.enabled || !self.rolls.roll(0.25) {
            return None;
        }
        Some(
            NeonResult::text(render_bomb_pot(pool_amount, contributor_count))
                .with_gif(create_bomb_pot_gif(pool_amount, contributor_count)),
        )
    }

    #[must_use]
    pub fn on_registration(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        player_name: &str,
    ) -> Option<NeonResult> {
        if !self.config.enabled
            || !self.rolls.roll(0.50)
            || !self.claim_once(discord_id, guild_id, "registration", 1)
        {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(render_registration(player_name)))
    }

    /// A player who typed `/join`.
    #[must_use]
    pub fn on_lobby_join(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        player_name: &str,
        queue_position: usize,
    ) -> Option<NeonResult> {
        if !self.ready(discord_id, guild_id) || !self.rolls.roll(0.03) {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(render_lobby_join(
            player_name,
            queue_position,
            &mut self.rolls,
        )))
    }

    /// A player who joined only to bet.
    #[must_use]
    pub fn on_gamba_spectator(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        display_name: &str,
    ) -> Option<NeonResult> {
        if !self.ready(discord_id, guild_id) || !self.rolls.roll(0.05) {
            return None;
        }
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(render_gamba_spectator(display_name)))
    }
}

/// One player's rating before and after a settled match.
#[derive(Clone, Debug, PartialEq)]
pub struct RatingHistorySnapshot {
    pub discord_id: i64,
    pub rating_before: Option<f64>,
    pub rating_after: Option<f64>,
    pub openskill_mu_before: Option<f64>,
    pub openskill_mu_after: Option<f64>,
    pub expected_team_win_prob: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NotableWinnerDetails {
    pub rating_change: Option<f64>,
    pub rating_change_system: Option<&'static str>,
    pub glicko_rating_change: Option<f64>,
    pub openskill_rating_change: Option<i64>,
    pub expected_win_prob: Option<f64>,
    pub is_underdog: bool,
    pub is_big_gainer: bool,
}

fn rating_changes(
    entry: &RatingHistorySnapshot,
    openskill: &CamaOpenSkillSystem,
) -> (Option<f64>, Option<i64>) {
    let glicko = entry
        .rating_before
        .zip(entry.rating_after)
        .map(|(before, after)| after - before);
    let openskill =
        entry
            .openskill_mu_before
            .zip(entry.openskill_mu_after)
            .map(|(before, after)| {
                i64::from(openskill.mu_to_display(after) - openskill.mu_to_display(before))
            });
    (glicko, openskill)
}

fn notable_details(
    entry: &RatingHistorySnapshot,
    openskill: &CamaOpenSkillSystem,
    is_underdog: bool,
    is_big_gainer: bool,
) -> NotableWinnerDetails {
    let (glicko, openskill_change) = rating_changes(entry, openskill);
    let (rating_change, rating_change_system) = match (glicko, openskill_change) {
        (None, None) => (None, None),
        (Some(change), None) => (Some(change), Some("glicko")),
        (None, Some(change)) => (Some(change as f64), Some("openskill")),
        (Some(glicko), Some(openskill)) if glicko >= openskill as f64 => {
            (Some(glicko), Some("glicko"))
        }
        (Some(_), Some(openskill)) => (Some(openskill as f64), Some("openskill")),
    };
    NotableWinnerDetails {
        rating_change,
        rating_change_system,
        glicko_rating_change: glicko,
        openskill_rating_change: openskill_change,
        expected_win_prob: entry.expected_team_win_prob,
        is_underdog,
        is_big_gainer,
    }
}

/// The winner worth writing about: the least likely one if their odds were under
/// 45%, otherwise the one who gained the most display points in Glicko or
/// OpenSkill. Ties go to the earlier entry.
#[must_use]
pub fn choose_notable_winner(
    history: &[RatingHistorySnapshot],
    winning_ids: &[i64],
    openskill: &CamaOpenSkillSystem,
) -> Option<(i64, NotableWinnerDetails)> {
    let winners = history
        .iter()
        .filter(|entry| winning_ids.contains(&entry.discord_id))
        .collect::<Vec<_>>();
    // `Iterator::max_by` would keep the last of equal entries, not the first.
    let underdog = winners.iter().copied().fold(None, |best, candidate| {
        let Some(best) = best else {
            return Some(candidate);
        };
        let candidate_probability = candidate.expected_team_win_prob.unwrap_or(0.5);
        let best_probability = best.expected_team_win_prob.unwrap_or(0.5);
        (candidate_probability < best_probability)
            .then_some(candidate)
            .or(Some(best))
    });
    if let Some(underdog) = underdog {
        let probability = underdog.expected_team_win_prob.unwrap_or(0.5);
        if probability < 0.45 {
            return Some((
                underdog.discord_id,
                notable_details(underdog, openskill, true, false),
            ));
        }
    }
    let best = winners.into_iter().fold(None, |best, candidate| {
        let candidate_changes = rating_changes(candidate, openskill);
        let candidate_score = candidate_changes
            .0
            .into_iter()
            .chain(candidate_changes.1.map(|change| change as f64))
            .fold(f64::NEG_INFINITY, f64::max);
        let Some((best, best_score)) = best else {
            return Some((candidate, candidate_score));
        };
        (candidate_score > best_score)
            .then_some((candidate, candidate_score))
            .or(Some((best, best_score)))
    });
    best.map(|(winner, _)| {
        (
            winner.discord_id,
            notable_details(winner, openskill, false, true),
        )
    })
}

#[must_use]
pub fn sanitize_llm_terminal_text(text: &str, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\u{1b}' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    skip_control_sequence(&mut chars);
                }
                Some(']') => {
                    chars.next();
                    skip_osc_sequence(&mut chars);
                }
                _ => {}
            },
            '\u{009b}' => skip_control_sequence(&mut chars),
            '`' => cleaned.push('\''),
            '\n' | '\t' => cleaned.push(character),
            character if forbidden_format_character(character) || character.is_control() => {}
            character => cleaned.push(character),
        }
    }
    let compact = cleaned
        .lines()
        .filter_map(|line| {
            let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
            (!line.is_empty()).then_some(line)
        })
        .take(4)
        .collect::<Vec<_>>()
        .join("\n");
    let protected = protect_mentions(&compact);
    truncate_chars(&protected, max_chars)
}

fn skip_control_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    for character in chars.by_ref() {
        if ('@'..='~').contains(&character) {
            break;
        }
    }
}

fn skip_osc_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(character) = chars.next() {
        if character == '\u{7}' {
            break;
        }
        if character == '\u{1b}' && chars.peek() == Some(&'\\') {
            chars.next();
            break;
        }
    }
}

fn forbidden_format_character(character: char) -> bool {
    matches!(
        character,
        '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

fn protect_mentions(text: &str) -> String {
    let mut protected = String::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        let remainder = &text[index..];
        let lower = remainder.to_ascii_lowercase();
        if lower.starts_with("@everyone") {
            protected.push_str("@\u{200b}");
            protected.push_str(&remainder[1..9]);
            index += 9;
        } else if lower.starts_with("@here") {
            protected.push_str("@\u{200b}");
            protected.push_str(&remainder[1..5]);
            index += 5;
        } else if let Some(after) = remainder.strip_prefix("<@") {
            let mention_len = after
                .char_indices()
                .find_map(|(offset, character)| (character == '>').then_some(offset + 1));
            if let Some(mention_len) = mention_len {
                let body = &after[..mention_len];
                let numeric = body
                    .strip_suffix('>')
                    .unwrap_or(body)
                    .trim_start_matches(['!', '&']);
                if !numeric.is_empty()
                    && numeric.chars().all(|character| character.is_ascii_digit())
                {
                    protected.push_str("<@\u{200b}");
                    protected.push_str(body);
                    index += 2 + mention_len;
                    continue;
                }
            }
            protected.push_str("<@");
            index += 2;
        } else {
            let character = remainder.chars().next().expect("non-empty remainder");
            protected.push(character);
            index += character.len_utf8();
        }
    }
    protected
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.into();
    }
    if max_chars <= 3 {
        return ".".repeat(max_chars);
    }
    let mut output = text.chars().take(max_chars - 3).collect::<String>();
    while output.ends_with(char::is_whitespace) {
        output.pop();
    }
    output.push_str("...");
    output
}

#[cfg(test)]
#[path = "neon_degen/tests.rs"]
mod tests;
