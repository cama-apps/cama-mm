//! Neon lines for `/dig`: animated scenes captioned by the tunnel's voices.

use crate::dig_assets::{LAYER_PALETTES, LayerPalette};
use crate::neon_degen::{
    COLOR_BLACK, COLOR_CYAN, COLOR_DARK_RED, COLOR_DIM_CYAN, COLOR_DIM_GREEN, COLOR_GREEN,
    COLOR_RED, COLOR_YELLOW, GifAsset, NEON_GIF_HEIGHT, NEON_GIF_WIDTH, NeonCanvas,
    NeonDegenService, NeonResult, RollSource, render_neon_animation, render_sized_neon_animation,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DigVoice {
    pub key: &'static str,
    pub name: &'static str,
    pub affinity: &'static [&'static str],
}

pub const DIG_VOICES: [DigVoice; 7] = [
    DigVoice {
        key: "the_deep",
        name: "THE DEEP",
        affinity: &[],
    },
    DigVoice {
        key: "the_stone",
        name: "THE STONE",
        affinity: &[],
    },
    DigVoice {
        key: "old_pick",
        name: "OLD PICK",
        affinity: &[],
    },
    DigVoice {
        key: "the_vein",
        name: "THE VEIN",
        affinity: &["rare_relic", "legendary_relic", "boss_victory"],
    },
    DigVoice {
        key: "the_damp",
        name: "THE DAMP",
        affinity: &["cave_in"],
    },
    DigVoice {
        key: "the_lantern",
        name: "THE LANTERN",
        affinity: &["boss_victory", "rare_relic"],
    },
    DigVoice {
        key: "a_drowned_map",
        name: "A DROWNED MAP",
        affinity: &["pinnacle", "prestige", "cave_in"],
    },
];

const BOSS_VICTORY_LINES: &[&str] = &[
    "the guardian kept its post for an age. it keeps nothing now.",
    "something that never knelt has knelt.",
    "the dark is quieter by one old hunger.",
];
const RARE_RELIC_LINES: &[&str] = &[
    "the deep gives up one of its own. it will want it back.",
    "older than the tunnel, older than the hand that holds it.",
    "it was waiting. it is always waiting.",
];
const LEGENDARY_RELIC_LINES: &[&str] = &[
    "it waited longer than your name will last.",
    "the deep opens its hand. it does this once an age.",
    "something old surfaces, and remembers being held.",
];
const CAVE_IN_LINES: &[&str] = &[
    "the dark keeps what the dark is owed.",
    "stone forgets you were ever here.",
    "the way down closes like a mouth.",
];
const PINNACLE_LINES: &[&str] = &[
    "there is no further down. only this.",
    "the descent ends where the world does.",
    "you have reached the floor of everything.",
];
const PRESTIGE_LINES: &[&str] = &[
    "what goes down far enough comes back changed.",
    "the dark exhales, and lets one rise.",
    "you climb out wearing the deep like a second skin.",
];
const DEFAULT_LINES: &[&str] = &[
    "the deep notices. it rarely does.",
    "something shifts in the dark, and is still again.",
];

fn pick_dig_voice(event_key: &str, rolls: &mut RollSource) -> DigVoice {
    let matching = DIG_VOICES
        .iter()
        .copied()
        .filter(|voice| voice.affinity.contains(&event_key))
        .collect::<Vec<_>>();
    if !matching.is_empty() && rolls.roll(0.70) {
        return rolls.pick(&matching);
    }
    rolls.pick(&DIG_VOICES)
}

fn caption_line(event_key: &str, rolls: &mut RollSource) -> &'static str {
    rolls.pick(match event_key {
        "boss_victory" => BOSS_VICTORY_LINES,
        "rare_relic" => RARE_RELIC_LINES,
        "legendary_relic" => LEGENDARY_RELIC_LINES,
        "cave_in" => CAVE_IN_LINES,
        "pinnacle" => PINNACLE_LINES,
        "prestige" => PRESTIGE_LINES,
        _ => DEFAULT_LINES,
    })
}

/// A prewritten caption spoken by one of the tunnel's voices.
fn dig_caption(event_key: &str, rolls: &mut RollSource) -> String {
    let voice = pick_dig_voice(event_key, rolls);
    let line = caption_line(event_key, rolls);
    format!("> *{line}*\n> — {}", voice.name)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DigRevealMotion {
    Victory,
    Unearth,
}

#[must_use]
pub fn layer_palette(layer_name: &str) -> &'static LayerPalette {
    LAYER_PALETTES
        .iter()
        .find(|palette| palette.name == layer_name)
        .unwrap_or(&LAYER_PALETTES[0])
}

const DIG_ANIMATION_HOLD_MS: u32 = 60_000;

fn dig_durations(frame_count: usize, early_ms: u32, late_ms: u32) -> Vec<u32> {
    let mut durations = (0..frame_count)
        .map(|frame| {
            let progress = frame as f64 / frame_count.saturating_sub(1).max(1) as f64;
            if progress < 0.65 { early_ms } else { late_ms }
        })
        .collect::<Vec<_>>();
    if let Some(last) = durations.last_mut() {
        *last = DIG_ANIMATION_HOLD_MS;
    }
    durations
}

fn dig_scene_seed(parts: &[&str]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn dig_next_seed(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn bounded_scene_text(value: &str, max_chars: usize) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(max_chars)
        .collect::<String>()
}

fn nearest_neon_color(rgb: (u8, u8, u8)) -> u8 {
    const NEON_COLORS: &[(u8, (u8, u8, u8))] = &[
        (COLOR_GREEN, (0, 255, 65)),
        (COLOR_CYAN, (0, 255, 255)),
        (3, (255, 0, 128)),
        (COLOR_RED, (255, 30, 30)),
        (COLOR_YELLOW, (255, 220, 0)),
        (COLOR_DIM_GREEN, (0, 120, 30)),
        (COLOR_DIM_CYAN, (0, 100, 100)),
    ];
    NEON_COLORS
        .iter()
        .min_by_key(|(_, candidate)| {
            let distance = |left: u8, right: u8| {
                let difference = i32::from(left) - i32::from(right);
                difference * difference
            };
            distance(rgb.0, candidate.0)
                + distance(rgb.1, candidate.1)
                + distance(rgb.2, candidate.2)
        })
        .map_or(COLOR_GREEN, |(index, _)| *index)
}

fn layer_neon_colors(palette: &LayerPalette) -> (u8, u8, u8) {
    (
        nearest_neon_color(palette.colors[1]),
        nearest_neon_color(palette.colors[2]),
        nearest_neon_color(palette.colors[3]),
    )
}

fn draw_dig_frame_grid(canvas: &mut NeonCanvas, shadow: u8, accent: u8, frame: usize) {
    canvas.rect(
        12,
        12,
        i32::from(NEON_GIF_WIDTH) - 13,
        i32::from(NEON_GIF_HEIGHT) - 13,
        shadow,
    );
    for x in (24..380).step_by(40) {
        canvas.line(x, 30, x, 275, shadow);
    }
    for y in (40..280).step_by(32) {
        canvas.line(24, y, 376, y, shadow);
    }
    if frame.is_multiple_of(2) {
        canvas.line(
            24,
            30 + (frame as i32 * 7) % 240,
            376,
            30 + (frame as i32 * 7) % 240,
            accent,
        );
    }
}

fn draw_dig_particles(canvas: &mut NeonCanvas, seed: u64, frame: usize, color: u8, count: usize) {
    let mut state = seed.wrapping_add(frame as u64 * 0x9e37_79b9);
    for index in 0..count {
        let sample = dig_next_seed(&mut state);
        let x = 24 + (sample % 352) as i32;
        let y = 35 + ((sample >> 16) % 238) as i32;
        if !(index + frame).is_multiple_of(3) {
            canvas.pixel(x, y, color);
        } else {
            canvas.fill_rect(x - 1, y - 1, x + 1, y + 1, color);
        }
    }
}

fn draw_dig_player(canvas: &mut NeonCanvas, x: i32, y: i32, color: u8) {
    canvas.rect(x, y, x + 24, y + 30, color);
    canvas.fill_rect(x + 8, y + 8, x + 16, y + 16, color);
    canvas.line(x + 22, y + 4, x + 34, y - 8, color);
    canvas.line(x + 34, y - 8, x + 39, y - 2, color);
}

fn draw_dig_relic(canvas: &mut NeonCanvas, x: i32, y: i32, size: i32, color: u8, glow: u8) {
    canvas.line(x, y - size, x + size, y, color);
    canvas.line(x + size, y, x, y + size, color);
    canvas.line(x, y + size, x - size, y, color);
    canvas.line(x - size, y, x, y - size, color);
    canvas.rect(x - size / 2, y - size / 2, x + size / 2, y + size / 2, glow);
}

#[must_use]
pub fn animate_dig_reveal(
    layer_name: &str,
    motion: DigRevealMotion,
    title: &str,
    sub_lines: &[&str],
    sprite_id: Option<&str>,
) -> GifAsset {
    let palette = layer_palette(layer_name);
    let layer_label = bounded_scene_text(layer_name, 42);
    let title = bounded_scene_text(title, 42);
    let sprite = bounded_scene_text(sprite_id.unwrap_or("crystal"), 28);
    let sub_lines = sub_lines
        .iter()
        .map(|line| bounded_scene_text(line, 42))
        .collect::<Vec<_>>();
    let seed = dig_scene_seed(&[
        layer_name,
        title.as_str(),
        sprite.as_str(),
        match motion {
            DigRevealMotion::Victory => "victory",
            DigRevealMotion::Unearth => "unearth",
        },
    ]);
    let durations = dig_durations(26, 80, 110);
    let frame_count = durations.len();
    let (shadow, accent, highlight) = layer_neon_colors(palette);
    let kind = match motion {
        DigRevealMotion::Victory => "dig_reveal_victory",
        DigRevealMotion::Unearth => "dig_reveal_unearth",
    };
    render_neon_animation(kind, &durations, seed, move |frame, canvas| {
        let progress = frame as f64 / (frame_count.saturating_sub(1).max(1)) as f64;
        canvas.fill(COLOR_BLACK);
        draw_dig_frame_grid(canvas, shadow, accent, frame);
        canvas.text_centered("DIG REVEAL", 22, highlight, 2);
        canvas.text_centered(&layer_label, 48, shadow, 1);
        draw_dig_particles(canvas, seed, frame, accent, 24);
        match motion {
            DigRevealMotion::Victory => {
                let boss_x = 245 - (progress * 55.0) as i32;
                let boss_y = 105;
                canvas.rect(boss_x, boss_y, boss_x + 48, boss_y + 48, accent);
                canvas.line(boss_x, boss_y, boss_x + 48, boss_y + 48, highlight);
                canvas.line(boss_x + 48, boss_y, boss_x, boss_y + 48, highlight);
                draw_dig_player(canvas, 100, 145, highlight);
                canvas.text_centered("GUARDIAN FALLS", 218, accent, 2);
            }
            DigRevealMotion::Unearth => {
                let relic_size = 12 + (progress * 34.0) as i32;
                draw_dig_relic(canvas, 200, 132, relic_size, highlight, accent);
                let curtain_top = 160 - (progress * 95.0) as i32;
                canvas.fill_rect(130, curtain_top, 270, 177, shadow);
                draw_dig_relic(canvas, 200, 132, relic_size, highlight, accent);
                canvas.text_centered("UNEARTHED", 218, accent, 2);
            }
        }
        canvas.text_centered(&title, 246, highlight, 1);
        for (index, line) in sub_lines.iter().enumerate().take(2) {
            canvas.text_centered(line, 260 + index as i32 * 14, shadow, 1);
        }
        canvas.text_left(&format!("SPRITE: {sprite}"), 22, 282, shadow, 1);
    })
}

#[must_use]
pub fn animate_legendary_relic(relic_name: &str) -> GifAsset {
    let name = bounded_scene_text(relic_name, 42);
    let seed = dig_scene_seed(&["legendary_relic", relic_name]);
    let durations = dig_durations(34, 90, 130);
    let frame_count = durations.len();
    render_neon_animation(
        "dig_legendary_relic",
        &durations,
        seed,
        move |frame, canvas| {
            let progress = frame as f64 / (frame_count.saturating_sub(1).max(1)) as f64;
            canvas.fill(COLOR_BLACK);
            canvas.rect(12, 12, 387, 287, COLOR_DIM_CYAN);
            canvas.text_centered("LEGENDARY RELIC", 26, COLOR_YELLOW, 2);
            let size = 12 + (progress * 46.0) as i32;
            let y = 240 - (progress * 105.0) as i32;
            draw_dig_relic(canvas, 200, y, size, COLOR_YELLOW, COLOR_CYAN);
            draw_dig_particles(canvas, seed, frame, COLOR_CYAN, 38);
            canvas.line(200 - size * 2, y, 200 + size * 2, y, COLOR_DIM_CYAN);
            canvas.text_centered(&name, 258, COLOR_GREEN, 1);
            canvas.text_centered("THE DEEP OPENS ITS HAND", 278, COLOR_DIM_GREEN, 1);
        },
    )
}

#[must_use]
pub fn animate_cave_in(layer_name: &str, depth_before: i64, depth_after: i64) -> GifAsset {
    let palette = layer_palette(layer_name);
    let layer_label = bounded_scene_text(layer_name, 42);
    let before = depth_before.to_string();
    let after = depth_after.to_string();
    let seed = dig_scene_seed(&["cave_in", layer_name, &before, &after]);
    let durations = dig_durations(28, 70, 110);
    let frame_count = durations.len();
    let (shadow, accent, highlight) = layer_neon_colors(palette);
    render_neon_animation("dig_cave_in", &durations, seed, move |frame, canvas| {
        let progress = frame as f64 / (frame_count.saturating_sub(1).max(1)) as f64;
        canvas.fill(COLOR_BLACK);
        draw_dig_frame_grid(canvas, shadow, accent, frame);
        canvas.text_centered("CAVE IN", 24, COLOR_RED, 2);
        canvas.text_centered(&layer_label, 50, shadow, 1);
        let current =
            (depth_before as f64 + (depth_after - depth_before) as f64 * progress).round();
        canvas.text_centered(&format!("DEPTH {current:.0}"), 118, highlight, 3);
        let darkness = (progress * 150.0) as i32;
        canvas.fill_rect(48, 88 + darkness / 6, 352, 275, COLOR_DARK_RED);
        for index in 0..12 {
            let mut state = seed
                .wrapping_add(index as u64 * 0x517c_c1b7)
                .wrapping_add(frame as u64 * 0x9e37_79b9);
            let x = 30 + (dig_next_seed(&mut state) % 340) as i32;
            let y = 70 + ((dig_next_seed(&mut state) >> 16) % 190) as i32;
            let size = 2 + (dig_next_seed(&mut state) % 8) as i32;
            canvas.fill_rect(x, y, x + size, y + size / 2, accent);
        }
        canvas.text_centered(&format!("{before} -> {after}"), 250, highlight, 1);
        canvas.text_centered("THE DARK CLOSES IN", 272, shadow, 1);
    })
}

// The Python Dig prestige/Pinnacle renderer is a deliberately quiet 320x180
// dungeon attachment, rather than one of the 400x300 terminal animations.
// Keep its palette local to this family so changing the terminal palette does
// not silently change the live `/dig` prestige attachment.
const DIG_PINNACLE_WIDTH: u16 = 320;
const DIG_PINNACLE_HEIGHT: u16 = 180;
const DIG_PINNACLE_BG_TERMINAL: u8 = 0;
const DIG_PINNACLE_BG_PRESTIGE_START: u8 = 1;
const DIG_PINNACLE_GLOW_START: u8 = 17;
const DIG_PINNACLE_PRESTIGE_GLOW_START: u8 = 41;
const DIG_PINNACLE_PRESTIGE_TITLE: u8 = 25;
const DIG_PINNACLE_TERMINAL_TITLE: u8 = 26;
const DIG_PINNACLE_PRESTIGE_SUBTITLE: u8 = 27;
const DIG_PINNACLE_TERMINAL_SUBTITLE: u8 = 28;
const DIG_PINNACLE_PLAYER: u8 = 29;
const DIG_PINNACLE_PICKAXE: u8 = 30;
const DIG_PINNACLE_PRESTIGE_TITLE_DIM: u8 = 31;
const DIG_PINNACLE_TERMINAL_TITLE_DIM: u8 = 32;
const DIG_PINNACLE_PRESTIGE_SUBTITLE_DIM: u8 = 33;
const DIG_PINNACLE_TERMINAL_SUBTITLE_DIM: u8 = 34;
const DIG_PINNACLE_PRESTIGE_TITLE_MID: u8 = 35;
const DIG_PINNACLE_TERMINAL_TITLE_MID: u8 = 36;
const DIG_PINNACLE_PRESTIGE_SUBTITLE_MID: u8 = 37;
const DIG_PINNACLE_TERMINAL_SUBTITLE_MID: u8 = 38;
const DIG_PINNACLE_PICKAXE_HEAD: u8 = 39;
const DIG_PINNACLE_PLAYER_EYE: u8 = 40;

const DIG_PINNACLE_PALETTE: &[u8] = &[
    // terminal background
    6, 5, 9, // prestige backgrounds: Python's int(10 + 60*t), clamped into 16 bands
    10, 6, 0, 14, 10, 0, 18, 14, 0, 22, 18, 2, 26, 22, 6, 30, 26, 10, 34, 30, 14, 38, 34, 18, 42,
    38, 22, 46, 42, 26, 50, 46, 30, 54, 50, 34, 58, 54, 38, 62, 58, 42, 66, 62, 46, 70, 66, 50,
    // terminal glow bands, from outer/dim to inner/bright
    12, 9, 10, 16, 12, 12, 24, 16, 14, 32, 23, 16, 45, 32, 20, 67, 47, 26, 91, 64, 33, 111, 76,
    39, // titles, subtitles, player, and pickaxe
    255, 240, 200, 235, 195, 140, 204, 192, 160, 188, 156, 112, 255, 255, 100, 180, 180, 180,
    // staged title/subtitle colors for Python's zero-to-full alpha ramp
    60, 50, 32, 55, 45, 32, 50, 45, 35, 45, 38, 28, 160, 145, 100, 150, 120, 80, 120, 110, 90, 110,
    90, 65, // distinct 200,200,200 point and black eye pixels
    200, 200, 200, 0, 0, 0,
    // prestige glow bands: the authored prestige background is already
    // brighter, so the foreground threshold is reached farther out.
    70, 66, 50, 76, 72, 53, 84, 78, 57, 100, 92, 66, 118, 108, 75, 140, 128, 87, 165, 150, 103, 190,
    170, 115,
];

fn dig_pinnacle_ease(linear_progress: f64) -> f64 {
    let progress = linear_progress.clamp(0.0, 1.0);
    progress * progress * (3.0 - 2.0 * progress)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DigPinnacleTextStage {
    Hidden,
    Dim,
    Mid,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DigPinnaclePhaseState {
    linear_progress: f64,
    progress: f64,
    player_top: i32,
    glow_center_y: i32,
    title_stage: DigPinnacleTextStage,
    subtitle_stage: DigPinnacleTextStage,
}

fn dig_pinnacle_text_stage(progress: f64) -> DigPinnacleTextStage {
    let alpha = ((progress - 0.45) / 0.55).clamp(0.0, 1.0);
    if alpha <= 0.0 {
        DigPinnacleTextStage::Hidden
    // Python alpha-blends the full title color. Around 25% opacity its
    // brightest glyph pixels cross the visual foreground threshold, so move
    // to the middle palette band at the same point.
    } else if alpha < 0.25 {
        DigPinnacleTextStage::Dim
    } else if alpha < 0.78 {
        DigPinnacleTextStage::Mid
    } else {
        DigPinnacleTextStage::Full
    }
}

fn dig_pinnacle_phase_state(
    frame: usize,
    frame_count: usize,
    prestige: bool,
) -> DigPinnaclePhaseState {
    let linear_progress = frame as f64 / (frame_count.saturating_sub(1).max(1)) as f64;
    let progress = dig_pinnacle_ease(linear_progress);
    let player_top = if prestige {
        i32::from(DIG_PINNACLE_HEIGHT / 2)
            - (i32::from(DIG_PINNACLE_HEIGHT / 3) as f64 * progress) as i32
    } else {
        i32::from(DIG_PINNACLE_HEIGHT / 3)
            + (i32::from(DIG_PINNACLE_HEIGHT / 3) as f64 * progress) as i32
    };
    let glow_center_y = if prestige {
        i32::from(DIG_PINNACLE_HEIGHT / 2)
    } else {
        i32::from(DIG_PINNACLE_HEIGHT / 2) + 10
    };
    let text_stage = dig_pinnacle_text_stage(progress);
    DigPinnaclePhaseState {
        linear_progress,
        progress,
        player_top,
        glow_center_y,
        title_stage: text_stage,
        subtitle_stage: text_stage,
    }
}

fn staged_text_color(progress: f64, full: u8, middle: u8, dim: u8) -> Option<u8> {
    match dig_pinnacle_text_stage(progress) {
        DigPinnacleTextStage::Hidden => None,
        DigPinnacleTextStage::Dim => Some(dim),
        DigPinnacleTextStage::Mid => Some(middle),
        DigPinnacleTextStage::Full => Some(full),
    }
}

fn dig_pinnacle_glow_band_count(progress: f64) -> usize {
    if progress <= 0.0 {
        0
    } else {
        (progress * 8.0).ceil() as usize
    }
    .min(8)
}

fn draw_dig_pinnacle_glow(
    canvas: &mut NeonCanvas,
    center_x: i32,
    center_y: i32,
    radius: i32,
    progress: f64,
    prestige: bool,
) {
    let radius = radius.max(0);
    let active_bands = dig_pinnacle_glow_band_count(progress);
    let color_start = if prestige {
        DIG_PINNACLE_PRESTIGE_GLOW_START
    } else {
        DIG_PINNACLE_GLOW_START
    };
    for band in (0..active_bands.min(8)).rev() {
        let band_radius = radius.saturating_mul((band + 1) as i32) / 8;
        let color = color_start + u8::try_from(7 - band).unwrap_or(0);
        canvas.circle(center_x, center_y, band_radius, color);
    }
}

fn draw_dig_pinnacle_player(canvas: &mut NeonCanvas, center_x: i32, top: i32) {
    let left = center_x - 16;
    // Exact alpha mask of Python's authored 16x16 sprite, enlarged with
    // nearest-neighbour 2x2 blocks. `K` is the opaque black eye pixel and
    // `g` is the one-pixel pickaxe; the source point at (14,2) has its own
    // 200,200,200 color while the diagonal shaft is 180,180,180.
    const MASK: [&str; 16] = [
        "................",
        "......PPPP......",
        ".....PPPPPP...g.",
        "....PPPPPPPP..g.",
        "....PPKPPKPP.g..",
        "....PPPPPPPPg...",
        "....PPPPPPPg....",
        ".....PPPPPP.....",
        ".....PPPPPP.....",
        ".....PPPPPP.....",
        ".....PPPPPP.....",
        ".....PPPPPP.....",
        ".....PPPPPP.....",
        ".....PPPPPP.....",
        ".....PPPPPP.....",
        "................",
    ];
    for (source_y, row) in MASK.iter().enumerate() {
        for (source_x, marker) in row.chars().enumerate() {
            let color = match marker {
                'P' => DIG_PINNACLE_PLAYER,
                'K' => DIG_PINNACLE_PLAYER_EYE,
                'g' if source_y == 2 && source_x == 14 => DIG_PINNACLE_PICKAXE_HEAD,
                'g' => DIG_PINNACLE_PICKAXE,
                _ => continue,
            };
            let x = left + i32::try_from(source_x * 2).unwrap_or(0);
            let y = top + i32::try_from(source_y * 2).unwrap_or(0);
            canvas.fill_rect(x, y, x + 1, y + 1, color);
        }
    }
}

#[must_use]
pub fn animate_pinnacle(prestige: bool) -> GifAsset {
    let kind = if prestige {
        "dig_prestige"
    } else {
        "dig_pinnacle"
    };
    // The final hold is intentionally part of the legacy attachment
    // contract. Pillow may coalesce the first duplicate logical frame when
    // decoding, but the authored timeline is 17x90ms + 12x130ms + 60s.
    let mut durations = vec![90; 17];
    durations.extend([130; 12]);
    durations.push(DIG_ANIMATION_HOLD_MS);
    let frame_count = durations.len();
    render_sized_neon_animation(
        kind,
        DIG_PINNACLE_WIDTH,
        DIG_PINNACLE_HEIGHT,
        DIG_PINNACLE_PALETTE,
        &durations,
        move |frame, canvas| {
            let phase = dig_pinnacle_phase_state(frame, frame_count, prestige);
            canvas.fill(if prestige {
                DIG_PINNACLE_BG_PRESTIGE_START
                    + u8::try_from((phase.progress * 15.0).round() as usize)
                        .unwrap_or(15)
                        .min(15)
            } else {
                DIG_PINNACLE_BG_TERMINAL
            });
            let radius = if prestige {
                40 + (130.0 * phase.progress) as i32
            } else {
                20 + (80.0 * phase.progress) as i32
            };
            draw_dig_pinnacle_glow(
                canvas,
                160,
                phase.glow_center_y,
                radius,
                phase.progress,
                prestige,
            );
            draw_dig_pinnacle_player(canvas, 160, phase.player_top);
            let title_color = if prestige {
                staged_text_color(
                    phase.progress,
                    DIG_PINNACLE_PRESTIGE_TITLE,
                    DIG_PINNACLE_PRESTIGE_TITLE_MID,
                    DIG_PINNACLE_PRESTIGE_TITLE_DIM,
                )
            } else {
                staged_text_color(
                    phase.progress,
                    DIG_PINNACLE_TERMINAL_TITLE,
                    DIG_PINNACLE_TERMINAL_TITLE_MID,
                    DIG_PINNACLE_TERMINAL_TITLE_DIM,
                )
            };
            if let Some(color) = title_color {
                canvas.text_centered_dejavu(
                    if prestige {
                        "ASCENSION"
                    } else {
                        "THE PINNACLE"
                    },
                    i32::from(DIG_PINNACLE_HEIGHT) - 46,
                    color,
                    18.0,
                    true,
                );
            }
            let subtitle_color = if prestige {
                staged_text_color(
                    phase.progress,
                    DIG_PINNACLE_PRESTIGE_SUBTITLE,
                    DIG_PINNACLE_PRESTIGE_SUBTITLE_MID,
                    DIG_PINNACLE_PRESTIGE_SUBTITLE_DIM,
                )
            } else {
                staged_text_color(
                    phase.progress,
                    DIG_PINNACLE_TERMINAL_SUBTITLE,
                    DIG_PINNACLE_TERMINAL_SUBTITLE_MID,
                    DIG_PINNACLE_TERMINAL_SUBTITLE_DIM,
                )
            };
            if let Some(color) = subtitle_color {
                canvas.text_centered_dejavu(
                    if prestige { "PRESTIGE" } else { "DEPTH 350" },
                    i32::from(DIG_PINNACLE_HEIGHT) - 26,
                    color,
                    12.0,
                    false,
                );
            }
        },
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BossVictory<'a> {
    pub boss_name: &'a str,
    pub boundary: i64,
    pub layer_name: &'a str,
    pub jc_delta: i64,
    pub gear_drop: bool,
    pub trophy_relic_drop: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RelicFound<'a> {
    pub relic_name: &'a str,
    pub rarity: &'a str,
    pub layer_name: &'a str,
}

impl NeonDegenService {
    pub fn on_dig_boss_victory(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        event: BossVictory<'_>,
    ) -> Option<NeonResult> {
        if !self.ready(discord_id, guild_id) {
            return None;
        }
        let (gif, event_key) = if event.boundary >= 350 {
            if !self.rolls.roll(0.95) {
                return None;
            }
            (animate_pinnacle(false), "pinnacle")
        } else {
            let mut chance =
                scaled_chance(event.boundary as f64, self.config.dig_chance, 0.30, 350.0);
            if event.gear_drop || event.trophy_relic_drop {
                chance = (chance + 0.10).min(0.45);
            }
            if !self.rolls.roll(chance) {
                return None;
            }
            let title = if event.boss_name.is_empty() {
                "THE GUARDIAN".to_owned()
            } else {
                event.boss_name.to_uppercase()
            };
            let payout = (event.jc_delta != 0).then(|| format!("+{} jc", event.jc_delta));
            let sub_lines = payout.as_deref().into_iter().collect::<Vec<_>>();
            (
                animate_dig_reveal(
                    event.layer_name,
                    DigRevealMotion::Victory,
                    &title,
                    &sub_lines,
                    None,
                ),
                "boss_victory",
            )
        };
        let text = dig_caption(event_key, &mut self.rolls);
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(text).with_gif(gif))
    }

    pub fn on_dig_relic_found(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        event: RelicFound<'_>,
    ) -> Option<NeonResult> {
        if !self.ready(discord_id, guild_id) {
            return None;
        }
        let rarity = event.rarity.to_ascii_lowercase();
        let (gif, event_key) = if rarity == "legendary" {
            if !self.rolls.roll(0.95) {
                return None;
            }
            (animate_legendary_relic(event.relic_name), "legendary_relic")
        } else if rarity == "rare" {
            if !self.rolls.roll(self.config.dig_chance) {
                return None;
            }
            (
                animate_dig_reveal(
                    event.layer_name,
                    DigRevealMotion::Unearth,
                    event.relic_name,
                    &[],
                    Some("crystal"),
                ),
                "rare_relic",
            )
        } else {
            return None;
        };
        let text = dig_caption(event_key, &mut self.rolls);
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(text).with_gif(gif))
    }

    pub fn on_dig_cave_in(
        &mut self,
        discord_id: i64,
        guild_id: i64,
        depth_before: i64,
        depth_after: i64,
        layer_name: &str,
    ) -> Option<NeonResult> {
        let lost = depth_before - depth_after;
        if lost <= 0 || !self.ready(discord_id, guild_id) {
            return None;
        }
        let chance = scaled_chance(lost as f64, self.config.dig_chance, 0.40, 40.0);
        if !self.rolls.roll(chance) {
            return None;
        }
        let gif = animate_cave_in(layer_name, depth_before, depth_after);
        let text = dig_caption("cave_in", &mut self.rolls);
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(text).with_gif(gif))
    }

    pub fn on_dig_prestige(&mut self, discord_id: i64, guild_id: i64) -> Option<NeonResult> {
        if !self.ready(discord_id, guild_id) || !self.rolls.roll(0.95) {
            return None;
        }
        let gif = animate_pinnacle(true);
        let text = dig_caption("prestige", &mut self.rolls);
        self.mark_fired(discord_id, guild_id);
        Some(NeonResult::text(text).with_gif(gif))
    }
}

#[must_use]
fn scaled_chance(score: f64, floor: f64, cap: f64, full_at: f64) -> f64 {
    if full_at <= 0.0 {
        return cap;
    }
    let fraction = (score / full_at).clamp(0.0, 1.0);
    floor + (cap - floor) * fraction
}

#[cfg(test)]
#[path = "dig_neon/tests.rs"]
mod tests;
