//! Native Scout report rendering, including cached Steam hero portraits.

use std::collections::BTreeMap;

use thiserror::Error;

use super::ScoutReportInput;
use crate::png_codec::{DecodedPng, decode_png};
use crate::raster::{Raster, Rgba};

const WIDTH: usize = 360;
const PADDING: i32 = 12;
const HEADER_HEIGHT: i32 = 50;
const ROW_HEIGHT: i32 = 32;
const PORTRAIT_WIDTH: usize = 48;
const PORTRAIT_HEIGHT: usize = 27;
const MAX_SOURCE_PIXELS: usize = 16_777_216;

const BG: Rgba = Rgba([0x36, 0x39, 0x3f, 0xff]);
const DARKER: Rgba = Rgba([0x2f, 0x31, 0x36, 0xff]);
const WHITE: Rgba = Rgba([0xff, 0xff, 0xff, 0xff]);
const GREY: Rgba = Rgba([0x99, 0xa0, 0xaa, 0xff]);
const ACCENT: Rgba = Rgba([0x58, 0x65, 0xf2, 0xff]);
const GREEN: Rgba = Rgba([0x57, 0xf2, 0x87, 0xff]);
const LIGHT_GREEN: Rgba = Rgba([0x9c, 0xe6, 0x82, 0xff]);
const YELLOW: Rgba = Rgba([0xfe, 0xd1, 0x4b, 0xff]);
const RED: Rgba = Rgba([0xed, 0x42, 0x45, 0xff]);

#[derive(Clone, Debug, Default)]
pub struct NativeScoutImageRenderer {
    portraits: BTreeMap<i64, Vec<u8>>,
}

impl NativeScoutImageRenderer {
    #[must_use]
    pub fn new(portraits: BTreeMap<i64, Vec<u8>>) -> Self {
        Self { portraits }
    }

    pub fn render(&self, report: &ScoutReportInput) -> Result<Vec<u8>, ScoutMediaError> {
        render_report(report, &self.portraits)
    }
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum ScoutMediaError {
    #[error("Scout raster dimensions overflow")]
    DimensionOverflow,
}

/// Whether bytes can be decoded by the native production portrait path.
/// Scout's disk cache uses this to discard partial/corrupt downloads before
/// falling back to a fresh Steam CDN copy, matching the Python cache policy.
#[must_use]
pub fn portrait_png_is_supported(bytes: &[u8]) -> bool {
    decode_png(bytes, MAX_SOURCE_PIXELS).is_some()
}

fn render_report(
    report: &ScoutReportInput,
    portraits: &BTreeMap<i64, Vec<u8>>,
) -> Result<Vec<u8>, ScoutMediaError> {
    if report.scout_data.heroes.is_empty() {
        let mut raster = Raster::new(WIDTH, 100, BG);
        raster.bitmap_text(20, 40, "No hero data available", GREY, 1);
        return Ok(raster.encode_png());
    }
    const MAX_RENDER_HEIGHT: usize = 16_384;
    let fixed = usize::try_from(PADDING * 2 + HEADER_HEIGHT)
        .map_err(|_| ScoutMediaError::DimensionOverflow)?;
    let max_rows = MAX_RENDER_HEIGHT.saturating_sub(fixed) / (ROW_HEIGHT as usize);
    let shown_heroes = report.scout_data.heroes.len().min(max_rows);
    let height = shown_heroes
        .checked_mul(ROW_HEIGHT as usize)
        .and_then(|rows| fixed.checked_add(rows))
        .filter(|&h| h <= MAX_RENDER_HEIGHT)
        .ok_or(ScoutMediaError::DimensionOverflow)?;
    let mut raster = Raster::new(WIDTH, height, BG);
    let title = truncate(&report.title, 38);
    raster.center_text(PADDING, &title, WHITE, 1);
    if !report.player_names.is_empty() {
        let shown = report
            .player_names
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>();
        let mut names = shown.join(", ");
        if report.player_names.len() > 5 {
            names.push_str(&format!(" +{}", report.player_names.len() - 5));
        }
        raster.center_text(PADDING + 22, &truncate(&names, 38), GREY, 1);
    }

    const HERO_X: i32 = 16;
    const TOTAL_X: i32 = 72;
    const CR_X: i32 = 106;
    const W_X: i32 = 146;
    const L_X: i32 = 174;
    const B_X: i32 = 202;
    const WR_X: i32 = 230;
    let header_y = PADDING + HEADER_HEIGHT - 18;
    for (x, label) in [
        (TOTAL_X, "Tot"),
        (CR_X, "CR"),
        (W_X, "W"),
        (L_X, "L"),
        (B_X, "B"),
        (WR_X, "WR"),
    ] {
        raster.bitmap_text(x, header_y, label, GREY, 1);
    }
    raster.fill_rect(
        PADDING,
        PADDING + HEADER_HEIGHT - 5,
        WIDTH as i32 - PADDING,
        PADDING + HEADER_HEIGHT - 4,
        ACCENT,
    );

    let total_matches = report.scout_data.total_matches.unwrap_or_default();
    let mut y = PADDING + HEADER_HEIGHT;
    for (index, hero) in report
        .scout_data
        .heroes
        .iter()
        .take(shown_heroes)
        .enumerate()
    {
        if index % 2 == 1 {
            raster.fill_rect(PADDING, y, WIDTH as i32 - PADDING, y + ROW_HEIGHT, DARKER);
        }
        let image_y = y + (ROW_HEIGHT - PORTRAIT_HEIGHT as i32) / 2;
        let pasted = portraits
            .get(&hero.hero_id)
            .and_then(|bytes| decode_png(bytes, MAX_SOURCE_PIXELS))
            .is_some_and(|portrait| {
                raster.paste_scaled(HERO_X, image_y, PORTRAIT_WIDTH, PORTRAIT_HEIGHT, &portrait);
                true
            });
        if !pasted {
            raster.fill_rect(
                HERO_X,
                image_y,
                HERO_X + PORTRAIT_WIDTH as i32 + 1,
                image_y + PORTRAIT_HEIGHT as i32 + 1,
                DARKER,
            );
            raster.outline_rect(
                HERO_X,
                image_y,
                HERO_X + PORTRAIT_WIDTH as i32,
                image_y + PORTRAIT_HEIGHT as i32,
                GREY,
                1,
            );
        }
        let games = hero.wins.saturating_add(hero.losses);
        let total = games.saturating_add(hero.bans);
        let contest_rate = if total_matches > 0 {
            total as f64 / total_matches as f64
        } else {
            0.0
        };
        let win_rate = if games > 0 {
            hero.wins as f64 / games as f64
        } else {
            0.0
        };
        let stat_y = y + (ROW_HEIGHT - 7) / 2;
        raster.right_text(TOTAL_X, 25, stat_y, &total.to_string(), WHITE);
        raster.right_text(
            CR_X,
            32,
            stat_y,
            &format!("{:.0}%", contest_rate * 100.0),
            contest_color(contest_rate),
        );
        raster.right_text(W_X, 20, stat_y, &hero.wins.to_string(), GREEN);
        raster.right_text(L_X, 20, stat_y, &hero.losses.to_string(), RED);
        raster.right_text(
            B_X,
            20,
            stat_y,
            &hero.bans.to_string(),
            if hero.bans > 0 { RED } else { GREY },
        );
        let (wr, color) = if games > 0 {
            (format!("{:.0}%", win_rate * 100.0), winrate_color(win_rate))
        } else {
            ("-".to_owned(), GREY)
        };
        raster.right_text(WR_X, 32, stat_y, &wr, color);
        y += ROW_HEIGHT;
    }
    Ok(raster.encode_png())
}

fn truncate(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_owned();
    }
    format!(
        "{}..",
        value
            .chars()
            .take(limit.saturating_sub(2))
            .collect::<String>()
    )
}

fn contest_color(rate: f64) -> Rgba {
    if rate >= 0.75 {
        RED
    } else if rate >= 0.5 {
        YELLOW
    } else if rate >= 0.25 {
        LIGHT_GREEN
    } else {
        GREY
    }
}

fn winrate_color(rate: f64) -> Rgba {
    if rate >= 0.6 {
        GREEN
    } else if rate >= 0.5 {
        LIGHT_GREEN
    } else if rate >= 0.4 {
        YELLOW
    } else {
        RED
    }
}

impl Raster {
    fn center_text(&mut self, y: i32, value: &str, color: Rgba, scale: i32) {
        let width = i32::try_from(value.chars().count()).unwrap_or_default() * 6 * scale;
        self.bitmap_text((self.width as i32 - width) / 2, y, value, color, scale);
    }

    fn right_text(&mut self, left: i32, width: i32, y: i32, value: &str, color: Rgba) {
        let text_width = i32::try_from(value.chars().count()).unwrap_or_default() * 6;
        self.bitmap_text((left + width - text_width).max(left), y, value, color, 1);
    }

    fn paste_scaled(
        &mut self,
        left: i32,
        top: i32,
        width: usize,
        height: usize,
        source: &DecodedPng,
    ) {
        for y in 0..height {
            let source_y = y * source.height / height;
            for x in 0..width {
                let source_x = x * source.width / width;
                let offset = (source_y * source.width + source_x) * 4;
                let pixel = &source.pixels[offset..offset + 4];
                self.set_pixel(
                    left + x as i32,
                    top + y as i32,
                    Rgba([pixel[0], pixel[1], pixel[2], pixel[3]]),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scout::{ScoutData, ScoutHero};

    #[test]
    fn native_report_is_a_real_fixed_geometry_png_with_portrait_fallback() {
        let report = ScoutReportInput {
            scout_data: ScoutData {
                player_count: 2,
                total_matches: Some(20),
                heroes: vec![ScoutHero {
                    hero_id: 14,
                    games: 10,
                    wins: 6,
                    losses: 4,
                    bans: 2,
                    primary_role: 1,
                }],
            },
            player_names: vec!["Ada".to_owned(), "Linus".to_owned()],
            title: "SCOUT: Radiant".to_owned(),
        };
        let png = NativeScoutImageRenderer::default()
            .render(&report)
            .expect("render native scout report");
        let decoded = decode_png(&png, MAX_SOURCE_PIXELS).expect("decode generated png");
        assert_eq!((decoded.width, decoded.height), (360, 106));
        assert!(decoded.pixels.chunks_exact(4).any(|pixel| pixel == GREEN.0));
        assert!(decoded.pixels.chunks_exact(4).any(|pixel| pixel == RED.0));
    }

    #[test]
    fn png_decoder_accepts_the_native_output_and_rejects_non_png() {
        let report = ScoutReportInput {
            scout_data: ScoutData {
                player_count: 0,
                total_matches: Some(0),
                heroes: Vec::new(),
            },
            player_names: Vec::new(),
            title: "SCOUT".to_owned(),
        };
        let png = NativeScoutImageRenderer::default().render(&report).unwrap();
        assert_eq!(
            decode_png(&png, MAX_SOURCE_PIXELS).map(|image| (image.width, image.height)),
            Some((360, 100))
        );
        assert!(decode_png(b"not a png", MAX_SOURCE_PIXELS).is_none());
    }

    #[test]
    fn cached_rgba_portrait_is_decoded_scaled_and_pasted() {
        let source = Raster::new(2, 2, Rgba([0x12, 0x34, 0x56, 0xff]));
        let report = ScoutReportInput {
            scout_data: ScoutData {
                player_count: 1,
                total_matches: Some(1),
                heroes: vec![ScoutHero {
                    hero_id: 1,
                    games: 1,
                    wins: 1,
                    losses: 0,
                    bans: 0,
                    primary_role: 1,
                }],
            },
            player_names: vec!["Ada".to_owned()],
            title: "SCOUT".to_owned(),
        };
        let png = NativeScoutImageRenderer::new(BTreeMap::from([(1, source.encode_png())]))
            .render(&report)
            .unwrap();
        let decoded = decode_png(&png, MAX_SOURCE_PIXELS).unwrap();
        let portrait_y = usize::try_from(PADDING + HEADER_HEIGHT + 2).unwrap();
        let portrait_x = 16_usize;
        let offset = (portrait_y * decoded.width + portrait_x) * 4;
        assert_eq!(
            &decoded.pixels[offset..offset + 4],
            &[0x12, 0x34, 0x56, 0xff]
        );
    }
}
