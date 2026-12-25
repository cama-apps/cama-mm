//! Production Rust renderer for Neon big-win terminal animations.
//!
//! This is the native counterpart of Python's
//! utils.neon_drawing.create_bigwin_gif. It deliberately uses a fixed indexed
//! palette and a bundled terminal glyph set: the runtime neither shells out to
//! Python nor depends on font discovery to render a Discord attachment.

use cama_domain::pixel_font;
use thiserror::Error;

use crate::neon_degen::{GifAsset, NeonCanvas, TinyRandom, apply_glitch, try_render_indexed_gif};

pub const BIG_WIN_WIDTH: u16 = 400;
pub const BIG_WIN_HEIGHT: u16 = 300;
pub const BIG_WIN_FRAME_COUNT: usize = 40;
pub const BIG_WIN_FINAL_HOLD_MS: u32 = 60_000;

const CRT_BLACK: u8 = 0;
const NEON_GREEN: u8 = 1;
const NEON_CYAN: u8 = 2;
const NEON_YELLOW: u8 = 5;
const DIM_GREEN: u8 = 6;
const DIM_CYAN: u8 = 7;
const SCANLINE_BLACK: u8 = 8;
const SCANLINE_GREEN: u8 = 9;
const SCANLINE_CYAN: u8 = 10;
const GREEN_GLOW: u8 = 12;
const SCANLINE_YELLOW: u8 = 13;
const SCANLINE_DIM_GREEN: u8 = 14;
const SCANLINE_DIM_CYAN: u8 = 15;

// One animation-wide palette. It contains the Python scene's exact headline
// colors plus dim scanline/glow variants. Every frame references this global
// table and carries no local palette.
const PALETTE: &[u8] = &[
    10, 10, 15, // CRT black
    0, 255, 65, // neon green
    0, 255, 255, // neon cyan
    255, 0, 128, // neon pink
    255, 30, 30, // neon red
    255, 220, 0, // neon yellow
    0, 120, 30, // dim green
    0, 100, 100, // dim cyan
    5, 5, 8, // dark scanline
    0, 200, 50, // scanline green
    0, 200, 200, // scanline cyan
    220, 230, 225, // terminal white
    0, 45, 12, // green phosphor glow
    200, 175, 0, // scanline yellow
    0, 90, 22, // scanline dim green
    0, 75, 75, // scanline dim cyan
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BigWinSource {
    Match,
    Prediction,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BigWinFlavor {
    TopDog,
    Underdog,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BigWinScene {
    pub source_line: &'static str,
    pub source_progress_line: String,
    pub banner: &'static str,
    pub reconcile_client_line: String,
    pub client_line: String,
    pub kind: &'static str,
    accent: u8,
}

impl BigWinScene {
    #[must_use]
    pub fn new(name: &str, source: BigWinSource, flavor: BigWinFlavor) -> Self {
        let source_line = match source {
            BigWinSource::Match => "MATCH SETTLED",
            BigWinSource::Prediction => "MARKET RESOLVED",
        };
        let (banner, accent) = match flavor {
            BigWinFlavor::TopDog => ("TOP OF THE BOOK", NEON_CYAN),
            BigWinFlavor::Underdog => ("FADE THE PUBLIC", NEON_YELLOW),
        };
        let kind = match source {
            BigWinSource::Match => "bigwin",
            BigWinSource::Prediction => "bigwin_prediction",
        };
        Self {
            source_line,
            source_progress_line: format!("> {}...", source_line.to_ascii_lowercase()),
            banner,
            reconcile_client_line: format!("> client: {name}"),
            client_line: format!("client {name}"),
            kind,
            accent,
        }
    }
}

#[derive(Debug, Error)]
pub enum BigWinRenderError {
    #[error("GIF encoding failed: {0}")]
    Gif(#[from] gif::EncodingError),
}

/// Render the full Python-equivalent Neon big-win animation in memory.
pub fn render_big_win(
    name: &str,
    payout: i64,
    source: BigWinSource,
    flavor: BigWinFlavor,
) -> Result<GifAsset, BigWinRenderError> {
    let scene = BigWinScene::new(name, source, flavor);
    let durations = frame_durations_ms();
    let entropy = scene_entropy(name, payout, source, flavor);
    try_render_indexed_gif(
        scene.kind,
        BIG_WIN_WIDTH,
        BIG_WIN_HEIGHT,
        PALETTE,
        &durations,
        |frame_index| {
            let mut pixels = render_frame(&scene, payout, frame_index, entropy);
            apply_scanlines(&mut pixels);
            if frame_index == 26 {
                apply_glitch(
                    &mut pixels,
                    BIG_WIN_WIDTH,
                    BIG_WIN_HEIGHT,
                    entropy ^ 0xa11c_e5ed_5eed,
                    7,
                );
            }
            pixels
        },
    )
    .map_err(BigWinRenderError::from)
}

#[must_use]
pub fn frame_durations_ms() -> Vec<u32> {
    let mut durations = Vec::with_capacity(BIG_WIN_FRAME_COUNT);
    durations.extend([110; 8]);
    // Pillow stores GIF delays in centiseconds: the source 55ms/95ms values
    // therefore round down to the observed production 50ms/90ms stream.
    durations.extend([50; 16]);
    durations.extend([90; 2]);
    durations.extend([110; 13]);
    durations.push(BIG_WIN_FINAL_HOLD_MS);
    durations
}

fn render_frame(scene: &BigWinScene, payout: i64, frame_index: usize, entropy: u64) -> Vec<u8> {
    let mut canvas = NeonCanvas::with_size(BIG_WIN_WIDTH, BIG_WIN_HEIGHT);
    match frame_index {
        0..=7 => render_reconciling(&mut canvas, scene, frame_index),
        8..=25 => render_count_up(&mut canvas, scene, payout, frame_index - 8),
        26..=39 => render_banner(&mut canvas, scene, payout, frame_index - 26, entropy),
        _ => unreachable!("frame index is bounded by BIG_WIN_FRAME_COUNT"),
    }
    canvas.into_pixels()
}

fn render_reconciling(canvas: &mut NeonCanvas, scene: &BigWinScene, frame: usize) {
    draw_glow_text_centered(canvas, "JOPA-T/v3.7 LEDGER", 24, NEON_GREEN, 2, true);
    draw_glow_text(
        canvas,
        &scene.source_progress_line,
        24,
        70,
        DIM_GREEN,
        2,
        false,
    );
    draw_glow_text(
        canvas,
        &scene.reconcile_client_line,
        24,
        92,
        DIM_GREEN,
        2,
        false,
    );
    if frame.is_multiple_of(2) {
        draw_glow_text(canvas, "> reconciling _", 24, 114, NEON_GREEN, 2, false);
    }
}

fn render_count_up(canvas: &mut NeonCanvas, scene: &BigWinScene, payout: i64, frame: usize) {
    draw_glow_text_centered(canvas, scene.source_line, 32, DIM_GREEN, 2, false);
    let shown = payout.saturating_mul(i64::try_from(frame + 1).unwrap_or(18)) / 18;
    draw_glow_text_centered(
        canvas,
        &cama_domain::formatting::format_grouped_signed(shown),
        128,
        scene.accent,
        4,
        true,
    );
    draw_glow_text_centered(canvas, "JOPACOIN", 166, DIM_CYAN, 2, false);
}

fn render_banner(
    canvas: &mut NeonCanvas,
    scene: &BigWinScene,
    payout: i64,
    frame: usize,
    entropy: u64,
) {
    let flash = frame.is_multiple_of(2);
    draw_glow_text_centered(
        canvas,
        "==============================",
        40,
        DIM_GREEN,
        1,
        false,
    );
    draw_glow_text_centered(
        canvas,
        scene.banner,
        68,
        if flash { scene.accent } else { NEON_YELLOW },
        3,
        true,
    );
    draw_glow_text_centered(
        canvas,
        "==============================",
        104,
        DIM_GREEN,
        1,
        false,
    );
    draw_glow_text_centered(
        canvas,
        &format!(
            "{} jc",
            cama_domain::formatting::format_grouped_signed(payout)
        ),
        135,
        NEON_GREEN,
        2,
        true,
    );
    draw_glow_text_centered(canvas, &scene.client_line, 165, DIM_GREEN, 2, false);
    if flash {
        let mut random = TinyRandom::new(entropy ^ (frame as u64).wrapping_mul(0x9e37_79b9));
        for _ in 0..30 {
            let x = 20 + random.bounded(u32::from(BIG_WIN_WIDTH) - 40) as i32;
            let y = 20 + random.bounded(u32::from(BIG_WIN_HEIGHT) - 40) as i32;
            let color = match random.bounded(3) {
                0 => NEON_GREEN,
                1 => NEON_CYAN,
                _ => NEON_YELLOW,
            };
            canvas.pixel(x, y, color);
        }
    }
    draw_glow_text_centered(canvas, "JOPA-T/v3.7", 276, DIM_GREEN, 2, false);
}

fn draw_glow_text_centered(
    canvas: &mut NeonCanvas,
    text: &str,
    y: i32,
    color: u8,
    scale: i32,
    bold: bool,
) {
    let width = pixel_font::text_width(text, scale);
    let x = (i32::from(BIG_WIN_WIDTH) - width) / 2;
    draw_glow_text(canvas, text, x, y, color, scale, bold);
}

fn draw_glow_text(
    canvas: &mut NeonCanvas,
    text: &str,
    x: i32,
    y: i32,
    color: u8,
    scale: i32,
    bold: bool,
) {
    let glow = match color {
        NEON_GREEN | NEON_YELLOW => Some(GREEN_GLOW),
        NEON_CYAN => Some(DIM_CYAN),
        _ => None,
    };
    if let Some(glow) = glow {
        for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
            canvas.flat_text(text, x + dx, y + dy, glow, scale, bold);
        }
    }
    canvas.flat_text(text, x, y, color, scale, bold);
}

fn apply_scanlines(pixels: &mut [u8]) {
    for y in (0..BIG_WIN_HEIGHT as usize).step_by(2) {
        let row = &mut pixels[y * BIG_WIN_WIDTH as usize..(y + 1) * BIG_WIN_WIDTH as usize];
        for pixel in row {
            *pixel = match *pixel {
                CRT_BLACK => SCANLINE_BLACK,
                NEON_GREEN => SCANLINE_GREEN,
                NEON_CYAN => SCANLINE_CYAN,
                NEON_YELLOW => SCANLINE_YELLOW,
                DIM_GREEN => SCANLINE_DIM_GREEN,
                DIM_CYAN => SCANLINE_DIM_CYAN,
                other => other,
            };
        }
    }
}

fn scene_entropy(name: &str, payout: i64, source: BigWinSource, flavor: BigWinFlavor) -> u64 {
    let hash = cama_domain::digest::fnv1a_64(name.as_bytes());
    let hash = cama_domain::digest::fnv1a_64_update(hash, &payout.to_le_bytes());
    cama_domain::digest::fnv1a_64_update(hash, &[source as u8, flavor as u8])
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use gif::{ColorOutput, DecodeOptions};

    use super::*;

    fn decoded_frames(asset: &GifAsset) -> (Vec<Vec<u8>>, Vec<u32>) {
        let mut options = DecodeOptions::new();
        options.set_color_output(ColorOutput::Indexed);
        let mut decoder = options
            .read_info(Cursor::new(&asset.bytes))
            .expect("decode rendered big-win GIF");
        assert_eq!((decoder.width(), decoder.height()), (400, 300));
        assert_eq!(decoder.global_palette(), Some(PALETTE));
        let mut frames = Vec::new();
        let mut durations = Vec::new();
        while let Some(frame) = decoder.read_next_frame().expect("read GIF frame") {
            assert!(frame.palette.is_none(), "all frames use the global palette");
            frames.push(frame.buffer.to_vec());
            durations.push(u32::from(frame.delay) * 10);
        }
        (frames, durations)
    }

    #[test]
    fn prediction_top_dog_is_a_real_400x300_40_frame_shared_palette_gif() {
        let asset = render_big_win("pf", 3_200, BigWinSource::Prediction, BigWinFlavor::TopDog)
            .expect("render prediction big-win GIF");
        let (frames, durations) = decoded_frames(&asset);
        assert_eq!(frames.len(), BIG_WIN_FRAME_COUNT);
        assert_eq!(durations, frame_durations_ms());
        assert_eq!(durations.iter().sum::<u32>(), 63_290);
        assert_eq!(durations.last(), Some(&BIG_WIN_FINAL_HOLD_MS));
        assert!(asset.bytes.len() < 4 * 1_024 * 1_024);
        assert!(
            asset
                .bytes
                .windows(11)
                .any(|window| window == b"NETSCAPE2.0")
        );
    }

    #[test]
    fn decoded_frames_contain_each_visual_phase_and_top_dog_accent() {
        let asset = render_big_win(
            "Client-1234",
            3_200,
            BigWinSource::Prediction,
            BigWinFlavor::TopDog,
        )
        .expect("render prediction big-win GIF");
        let (frames, _) = decoded_frames(&asset);

        // Reconciling cursor blinks between the first two otherwise-identical
        // terminal frames.
        assert_ne!(frames[0], frames[1]);
        let cursor_region = |frame: &[u8]| {
            frame[114 * 400..129 * 400]
                .iter()
                .filter(|pixel| matches!(**pixel, NEON_GREEN | SCANLINE_GREEN))
                .count()
        };
        assert!(cursor_region(&frames[0]) > cursor_region(&frames[1]));

        // The count-up and banner phases use cyan for prediction/top-dog.
        let cyan_pixels = |frame: &[u8], start_y: usize, end_y: usize| {
            frame[start_y * 400..end_y * 400]
                .iter()
                .filter(|pixel| matches!(**pixel, NEON_CYAN | SCANLINE_CYAN))
                .count()
        };
        assert!(cyan_pixels(&frames[25], 125, 165) > 100);
        assert!(cyan_pixels(&frames[26], 65, 95) > 100);

        // The final frame is a clean, readable hold rather than the phase-3
        // glitch/spray frame. Python alternates the headline and deliberately
        // leaves its last (odd) frame yellow for the 60-second hold.
        assert_ne!(frames[26], frames[39]);
        let final_yellow = frames[39][65 * 400..95 * 400]
            .iter()
            .filter(|pixel| matches!(**pixel, NEON_YELLOW | SCANLINE_YELLOW))
            .count();
        assert!(final_yellow > 100);
        let final_green = frames[39][130 * 400..295 * 400]
            .iter()
            .filter(|pixel| matches!(**pixel, NEON_GREEN | SCANLINE_GREEN))
            .count();
        assert!(final_green > 100);
    }

    #[test]
    fn renderer_is_deterministic_and_input_sensitive() {
        let first = render_big_win("pf", 3_200, BigWinSource::Prediction, BigWinFlavor::TopDog)
            .expect("first render");
        let second = render_big_win("pf", 3_200, BigWinSource::Prediction, BigWinFlavor::TopDog)
            .expect("second render");
        let changed = render_big_win(
            "another-player",
            3_201,
            BigWinSource::Prediction,
            BigWinFlavor::TopDog,
        )
        .expect("changed render");
        assert_eq!(first.bytes, second.bytes);
        assert_ne!(first.bytes, changed.bytes);
    }
}
