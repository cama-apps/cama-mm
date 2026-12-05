//! Recent Dota 2 match parsing, Discord-native Markdown formatting, and
//! high-craft PNG match card rendering using Steam CDN hero portraits and
//! item icons.

use std::collections::BTreeMap;
use std::io::Write;

use cama_domain::hero_catalog::hero_name;
use chrono::{TimeZone, Utc};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use fontdue::Font;
use serde_json::Value;

use crate::dota_icon_lookup::DotaIconLookup;
use crate::font_assets::{DejaVuFace, dejavu_font};
use crate::hero_lookup::{HeroImageSize, HeroLookup};
use crate::trivia_image_cache::TriviaImageCache;
use crate::wrapped_media::{DecodedPng, decode_png};

pub const DEFAULT_RECENT_MATCH_COUNT: usize = 10;
pub const MAX_RECENT_MATCH_COUNT: usize = 50;
pub const RECENT_MATCHES_PAGE_SIZE: usize = 10;
const STEAM64_OFFSET: i64 = 76_561_197_960_265_728;

// Modern Discord dark palette
const BG_CANVAS: Rgba = Rgba::rgb(0x1e, 0x1f, 0x22);
const BG_CARD: Rgba = Rgba::rgb(0x2b, 0x2d, 0x31);
const BG_CARD_ALT: Rgba = Rgba::rgb(0x26, 0x28, 0x2c);
const BG_SLOT: Rgba = Rgba::rgb(0x1a, 0x1b, 0x1e);
const BORDER_SUBTLE: Rgba = Rgba::rgb(0x3a, 0x3d, 0x44);
const TEXT_PRIMARY: Rgba = Rgba::rgb(0xf2, 0xf3, 0xf5);
const TEXT_SECONDARY: Rgba = Rgba::rgb(0xb5, 0xba, 0xc1);
const TEXT_MUTED: Rgba = Rgba::rgb(0x80, 0x84, 0x8e);
const GREEN_ACCENT: Rgba = Rgba::rgb(0x23, 0xa5, 0x5a);
const GREEN_TEXT: Rgba = Rgba::rgb(0x57, 0xf2, 0x87);
const GREEN_BG: Rgba = Rgba::rgb(0x1f, 0x38, 0x2b);
const RED_ACCENT: Rgba = Rgba::rgb(0xf2, 0x3f, 0x43);
const RED_TEXT: Rgba = Rgba::rgb(0xf6, 0x6b, 0x6e);
const RED_BG: Rgba = Rgba::rgb(0x3b, 0x23, 0x26);
const BLURPLE_ACCENT: Rgba = Rgba::rgb(0x58, 0x65, 0xf2);
const GOLD_TEXT: Rgba = Rgba::rgb(0xf0, 0xb2, 0x32);

/// Parse a Steam32 ID, Steam64 ID, `STEAM_0:Y:Z`, `[U:1:X]`, or
/// Dotabuff/OpenDota/STRATZ/Steam `/profiles/` URL into a 32-bit account ID.
#[must_use]
pub fn parse_steam_identifier(raw: &str) -> Option<i64> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    // Bare integer (Steam32 or Steam64)
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return normalize_numeric_steam_id(trimmed.parse::<i64>().ok()?);
    }

    // [U:1:69576061]
    if let Some(inner) = trimmed
        .strip_prefix("[U:1:")
        .and_then(|rest| rest.strip_suffix(']'))
        && inner.bytes().all(|b| b.is_ascii_digit())
    {
        return normalize_numeric_steam_id(inner.parse::<i64>().ok()?);
    }

    // STEAM_0:1:34788030 or STEAM_1:0:12345
    let upper = trimmed.to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix("STEAM_") {
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() == 3 {
            let y = parts[1].parse::<i64>().ok()?;
            let z = parts[2].parse::<i64>().ok()?;
            if (y == 0 || y == 1) && z >= 0 {
                return z.checked_mul(2)?.checked_add(y).filter(|id| *id > 0);
            }
        }
        return None;
    }

    // URL forms: strip query/fragment, then look for `/players/<id>` or `/profiles/<id>`
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let segments: Vec<&str> = without_query.split('/').filter(|s| !s.is_empty()).collect();
    for pair in segments.windows(2) {
        let marker = pair[0].to_ascii_lowercase();
        if (marker == "players" || marker == "profiles")
            && pair[1].bytes().all(|b| b.is_ascii_digit())
            && let Ok(parsed) = pair[1].parse::<i64>()
        {
            return normalize_numeric_steam_id(parsed);
        }
    }

    None
}

fn normalize_numeric_steam_id(value: i64) -> Option<i64> {
    if value <= 0 {
        return None;
    }
    if value >= STEAM64_OFFSET {
        let steam32 = value - STEAM64_OFFSET;
        (steam32 > 0 && steam32 <= i64::from(u32::MAX)).then_some(steam32)
    } else if value <= i64::from(u32::MAX) {
        Some(value)
    } else {
        None
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecentMatchEntry {
    pub match_id: i64,
    pub start_time: i64,
    pub hero_id: i64,
    pub hero_name: String,
    pub is_radiant: bool,
    pub won: bool,
    pub duration_secs: u64,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub gpm: Option<i64>,
    pub xpm: Option<i64>,
    pub hero_damage: Option<i64>,
    pub last_hits: Option<i64>,
    pub items: [Option<i64>; 6],
    pub neutral_item: Option<i64>,
}

impl RecentMatchEntry {
    #[must_use]
    pub fn dotabuff_url(&self) -> String {
        format!("https://www.dotabuff.com/matches/{}", self.match_id)
    }

    #[must_use]
    pub fn kda_ratio(&self) -> f64 {
        let denom = self.deaths.max(1) as f64;
        (self.kills + self.assists) as f64 / denom
    }

    #[must_use]
    pub fn side_label(&self) -> &'static str {
        if self.is_radiant { "Radiant" } else { "Dire" }
    }
}

#[must_use]
pub fn parse_opendota_matches(rows: &[Value]) -> Vec<RecentMatchEntry> {
    rows.iter()
        .filter_map(|row| {
            let match_id = row.get("match_id").and_then(Value::as_i64)?;
            let player_slot = row.get("player_slot").and_then(Value::as_i64)?;
            let radiant_win = row.get("radiant_win").and_then(Value::as_bool)?;
            let is_radiant = player_slot < 128;
            let hero_id = row.get("hero_id").and_then(Value::as_i64).unwrap_or(0);
            let start_time = row.get("start_time").and_then(Value::as_i64).unwrap_or(0);
            let duration_secs = row
                .get("duration")
                .and_then(Value::as_i64)
                .and_then(|d| u64::try_from(d).ok())
                .unwrap_or(0);
            let kills = row.get("kills").and_then(Value::as_i64).unwrap_or(0);
            let deaths = row.get("deaths").and_then(Value::as_i64).unwrap_or(0);
            let assists = row.get("assists").and_then(Value::as_i64).unwrap_or(0);
            let gpm = row.get("gold_per_min").and_then(Value::as_i64);
            let xpm = row.get("xp_per_min").and_then(Value::as_i64);
            let hero_damage = row.get("hero_damage").and_then(Value::as_i64);
            let last_hits = row.get("last_hits").and_then(Value::as_i64);
            let positive_item = |key: &str| {
                row.get(key)
                    .and_then(Value::as_i64)
                    .filter(|item_id| *item_id > 0)
            };
            let items = [
                positive_item("item_0"),
                positive_item("item_1"),
                positive_item("item_2"),
                positive_item("item_3"),
                positive_item("item_4"),
                positive_item("item_5"),
            ];
            let neutral_item = positive_item("item_neutral");
            Some(RecentMatchEntry {
                match_id,
                start_time,
                hero_id,
                hero_name: hero_name(hero_id),
                is_radiant,
                won: is_radiant == radiant_win,
                duration_secs,
                kills,
                deaths,
                assists,
                gpm,
                xpm,
                hero_damage,
                last_hits,
                items,
                neutral_item,
            })
        })
        .collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeroRecord {
    pub hero_name: String,
    pub wins: usize,
    pub losses: usize,
}

impl HeroRecord {
    #[must_use]
    pub fn total(&self) -> usize {
        self.wins + self.losses
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecentMatchesSummary {
    pub total: usize,
    pub wins: usize,
    pub losses: usize,
    pub win_rate_pct: f64,
    pub avg_kills: f64,
    pub avg_deaths: f64,
    pub avg_assists: f64,
    pub avg_gpm: Option<f64>,
    pub avg_xpm: Option<f64>,
    pub heroes: Vec<HeroRecord>,
}

impl RecentMatchesSummary {
    #[must_use]
    pub fn from_matches(matches: &[RecentMatchEntry]) -> Self {
        let total = matches.len();
        if total == 0 {
            return Self {
                total: 0,
                wins: 0,
                losses: 0,
                win_rate_pct: 0.0,
                avg_kills: 0.0,
                avg_deaths: 0.0,
                avg_assists: 0.0,
                avg_gpm: None,
                avg_xpm: None,
                heroes: Vec::new(),
            };
        }
        let wins = matches.iter().filter(|m| m.won).count();
        let losses = total - wins;
        let denom = total as f64;
        let avg_kills = matches.iter().map(|m| m.kills as f64).sum::<f64>() / denom;
        let avg_deaths = matches.iter().map(|m| m.deaths as f64).sum::<f64>() / denom;
        let avg_assists = matches.iter().map(|m| m.assists as f64).sum::<f64>() / denom;

        let gpms: Vec<f64> = matches
            .iter()
            .filter_map(|m| m.gpm.map(|v| v as f64))
            .collect();
        let avg_gpm = (!gpms.is_empty()).then(|| gpms.iter().sum::<f64>() / gpms.len() as f64);
        let xpms: Vec<f64> = matches
            .iter()
            .filter_map(|m| m.xpm.map(|v| v as f64))
            .collect();
        let avg_xpm = (!xpms.is_empty()).then(|| xpms.iter().sum::<f64>() / xpms.len() as f64);

        let mut by_hero: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for m in matches {
            let entry = by_hero.entry(m.hero_name.clone()).or_insert((0, 0));
            if m.won {
                entry.0 += 1;
            } else {
                entry.1 += 1;
            }
        }
        let mut heroes: Vec<HeroRecord> = by_hero
            .into_iter()
            .map(|(hero_name, (wins, losses))| HeroRecord {
                hero_name,
                wins,
                losses,
            })
            .collect();
        heroes.sort_by(|a, b| {
            b.total()
                .cmp(&a.total())
                .then_with(|| b.wins.cmp(&a.wins))
                .then_with(|| a.hero_name.cmp(&b.hero_name))
        });

        Self {
            total,
            wins,
            losses,
            win_rate_pct: (wins as f64 / denom) * 100.0,
            avg_kills,
            avg_deaths,
            avg_assists,
            avg_gpm,
            avg_xpm,
            heroes,
        }
    }
}

#[must_use]
pub fn page_count(total_matches: usize, page_size: usize) -> usize {
    if total_matches == 0 || page_size == 0 {
        return 1;
    }
    total_matches.div_ceil(page_size)
}

#[must_use]
pub fn page_slice(
    matches: &[RecentMatchEntry],
    page_index: usize,
    page_size: usize,
) -> (usize, &[RecentMatchEntry]) {
    let pages = page_count(matches.len(), page_size);
    let clamped_page = page_index.min(pages.saturating_sub(1));
    let start = clamped_page.saturating_mul(page_size).min(matches.len());
    let end = start.saturating_add(page_size).min(matches.len());
    (clamped_page, &matches[start..end])
}

/// Format the Discord-native Markdown description for a page of recent matches.
/// Shows the overall W-L and averages across all `n` games, top heroes, and
/// compact clickable Dotabuff links for the current page.
#[must_use]
pub fn format_recent_page_markdown(
    matches: &[RecentMatchEntry],
    summary: &RecentMatchesSummary,
    page_index: usize,
    page_size: usize,
) -> String {
    let (_, slice) = page_slice(matches, page_index, page_size);
    let mut lines = Vec::with_capacity(slice.len() + 4);

    // Summary line across all N games
    let mut header = format!(
        "**{}W-{}L ({:.0}%)** · Avg K/D/A **{:.1}/{:.1}/{:.1}**",
        summary.wins,
        summary.losses,
        summary.win_rate_pct,
        summary.avg_kills,
        summary.avg_deaths,
        summary.avg_assists,
    );
    if let Some(gpm) = summary.avg_gpm {
        header.push_str(&format!(" · GPM **{gpm:.0}**"));
    }
    if let Some(xpm) = summary.avg_xpm {
        header.push_str(&format!(" · XPM **{xpm:.0}**"));
    }
    lines.push(header);

    // Top heroes summary over all N games
    if !summary.heroes.is_empty() {
        let top: Vec<String> = summary
            .heroes
            .iter()
            .take(6)
            .map(|h| format!("{} {}-{}", h.hero_name, h.wins, h.losses))
            .collect();
        let mut hero_line = format!("**Heroes:** {}", top.join(" · "));
        if summary.heroes.len() > 6 {
            hero_line.push_str(&format!(" · +{} more", summary.heroes.len() - 6));
        }
        lines.push(hero_line);
    }

    lines.push(String::new());

    // Compact clickable match links for this page
    for m in slice {
        let icon = if m.won { "🟢" } else { "🔴" };
        let dur = format_duration(m.duration_secs);
        let date_tag = if m.start_time > 0 {
            format!("<t:{}:d>", m.start_time)
        } else {
            "-".to_owned()
        };
        let dmg_part = m
            .hero_damage
            .map(|d| format!(" · `{}` dmg", format_damage(d)))
            .unwrap_or_default();
        lines.push(format!(
            "{icon} **{}** · `{}/{}/{}` · `{dur}`{dmg_part} · {date_tag} · [Dotabuff](<{}>)",
            m.hero_name,
            m.kills,
            m.deaths,
            m.assists,
            m.dotabuff_url(),
        ));
    }

    lines.join("\n")
}

#[must_use]
pub fn embed_color_for_summary(summary: &RecentMatchesSummary) -> u32 {
    if summary.total == 0 {
        0x0058_65F2
    } else if summary.wins > summary.losses {
        0x0023_A55A
    } else if summary.losses > summary.wins {
        0x00F2_3F43
    } else {
        0x0058_65F2
    }
}

/// Pre-decoded hero portraits and item icons for a page of matches.
#[derive(Clone, Debug, Default)]
pub struct RecentMatchAssets {
    pub(crate) heroes: BTreeMap<i64, DecodedPng>,
    pub(crate) items: BTreeMap<i64, DecodedPng>,
}

impl RecentMatchAssets {
    /// Insert raw PNG bytes for a hero portrait (useful in tests and custom loaders).
    pub fn insert_hero_png(&mut self, hero_id: i64, bytes: &[u8]) {
        if let Some(decoded) = decode_png(bytes) {
            self.heroes.insert(hero_id, decoded);
        }
    }

    /// Insert raw PNG bytes for an item icon (useful in tests and custom loaders).
    pub fn insert_item_png(&mut self, item_id: i64, bytes: &[u8]) {
        if let Some(decoded) = decode_png(bytes) {
            self.items.insert(item_id, decoded);
        }
    }

    /// Fetch and decode hero portraits and item icons for `page_matches` using
    /// `HeroLookup`, `DotaIconLookup`, and the disk-backed `TriviaImageCache`.
    /// Missing or unreachable icons fall back cleanly without failing the render.
    #[must_use]
    pub fn load_for_page(
        page_matches: &[RecentMatchEntry],
        hero_lookup: &HeroLookup,
        icon_lookup: &DotaIconLookup,
        cache: Option<&TriviaImageCache>,
    ) -> Self {
        let mut assets = Self::default();
        let Some(cache) = cache else {
            return assets;
        };

        for m in page_matches {
            if !assets.heroes.contains_key(&m.hero_id)
                && let Some(url) = hero_lookup.image_url(m.hero_id, HeroImageSize::Full)
                && let Ok(cached) = cache.get_or_download(&url)
                && let Some(decoded) = decode_png(&cached.bytes)
            {
                assets.heroes.insert(m.hero_id, decoded);
            }
            for item_id in m.items.into_iter().flatten().chain(m.neutral_item) {
                if !assets.items.contains_key(&item_id)
                    && let Some(item) = icon_lookup.item_by_id(item_id)
                    && let Ok(cached) = cache.get_or_download(&item.icon_url)
                    && let Some(decoded) = decode_png(&cached.bytes)
                {
                    assets.items.insert(item_id, decoded);
                }
            }
        }
        assets
    }
}

/// Render a polished dark-theme PNG match card for a single page of recent matches.
#[must_use]
pub fn render_recent_matches_card(
    player_label: &str,
    steam_id: i64,
    matches: &[RecentMatchEntry],
    summary: &RecentMatchesSummary,
    page_index: usize,
    page_size: usize,
    assets: &RecentMatchAssets,
) -> Vec<u8> {
    let total_pages = page_count(matches.len(), page_size);
    let (clamped_page, slice) = page_slice(matches, page_index, page_size);
    let start_num = clamped_page * page_size + 1;
    let end_num = clamped_page * page_size + slice.len();

    let width = 940_usize;
    let margin = 18_i32;
    let header_h = 104_i32;
    let col_hdr_h = 26_i32;
    let row_h = 56_i32;
    let row_gap = 6_i32;
    let footer_h = if summary.heroes.is_empty() { 0 } else { 44_i32 };

    let rows_total_h = if slice.is_empty() {
        64
    } else {
        i32::try_from(slice.len()).unwrap_or(0) * (row_h + row_gap) - row_gap
    };
    let height = usize::try_from(
        margin
            + header_h
            + 10
            + col_hdr_h
            + 4
            + rows_total_h
            + if footer_h > 0 { 12 + footer_h } else { 0 }
            + margin,
    )
    .unwrap_or(240);

    let mut canvas = Canvas::new(width, height, BG_CANVAS);
    let font_regular = dejavu_font(DejaVuFace::Sans);
    let font_bold = dejavu_font(DejaVuFace::SansBold).or(font_regular);

    let card_x = margin;
    let card_w = i32::try_from(width).unwrap_or(940) - margin * 2;

    // ------------------------------------------------------------------ Header
    let header_y = margin;
    canvas.fill_rounded_rect(card_x, header_y, card_w, header_h, 10, BG_CARD);
    canvas.stroke_rounded_rect(card_x, header_y, card_w, header_h, 10, BORDER_SUBTLE);

    // Top-left: Player name + subtitle
    let display_name = truncate_chars(player_label, 28);
    canvas.draw_text(
        font_bold,
        21.0,
        card_x + 18,
        header_y + 14,
        &display_name,
        TEXT_PRIMARY,
    );
    let subtitle = format!("Steam32 {steam_id}  ·  Last {} Matches", summary.total);
    canvas.draw_text(
        font_regular,
        13.0,
        card_x + 18,
        header_y + 42,
        &subtitle,
        TEXT_MUTED,
    );

    // Top-right: Overall W-L + winrate bar
    let record_text = format!(
        "{}W - {}L ({:.0}%)",
        summary.wins, summary.losses, summary.win_rate_pct
    );
    let record_color = if summary.wins > summary.losses {
        GREEN_TEXT
    } else if summary.losses > summary.wins {
        RED_TEXT
    } else {
        TEXT_PRIMARY
    };
    let record_w = measure_text(font_bold, 19.0, &record_text);
    canvas.draw_text(
        font_bold,
        19.0,
        card_x + card_w - 18 - record_w,
        header_y + 14,
        &record_text,
        record_color,
    );

    let bar_w = 190_i32;
    let bar_h = 8_i32;
    let bar_x = card_x + card_w - 18 - bar_w;
    let bar_y = header_y + 44;
    canvas.fill_rounded_rect(bar_x, bar_y, bar_w, bar_h, 4, RED_ACCENT);
    if summary.total > 0 {
        let win_w = ((bar_w as f64) * (summary.wins as f64 / summary.total as f64)).round() as i32;
        if win_w > 0 {
            canvas.fill_rounded_rect(bar_x, bar_y, win_w.min(bar_w), bar_h, 4, GREEN_ACCENT);
        }
    }

    // Divider line inside header
    canvas.fill_rect(card_x + 18, header_y + 66, card_w - 36, 1, BORDER_SUBTLE);

    // Bottom strip of header: averages + page badge
    let mut avg_line = format!(
        "Avg K/D/A  {:.1} / {:.1} / {:.1}",
        summary.avg_kills, summary.avg_deaths, summary.avg_assists
    );
    if let Some(gpm) = summary.avg_gpm {
        avg_line.push_str(&format!("    ·    GPM {gpm:.0}"));
    }
    if let Some(xpm) = summary.avg_xpm {
        avg_line.push_str(&format!("    ·    XPM {xpm:.0}"));
    }
    canvas.draw_text(
        font_regular,
        13.0,
        card_x + 18,
        header_y + 77,
        &avg_line,
        TEXT_SECONDARY,
    );

    let page_text = if slice.is_empty() {
        "No matches".to_owned()
    } else {
        format!(
            "Page {}/{total_pages}  ·  {start_num}-{end_num} of {}",
            clamped_page + 1,
            summary.total
        )
    };
    let page_w = measure_text(font_regular, 12.5, &page_text);
    canvas.draw_text(
        font_regular,
        12.5,
        card_x + card_w - 18 - page_w,
        header_y + 78,
        &page_text,
        TEXT_MUTED,
    );

    // --------------------------------------------------------- Column headers
    let col_y = header_y + header_h + 14;
    let col_hero = card_x + 18;
    let col_result = card_x + 280;
    let col_kda = card_x + 358;
    let col_gpm = card_x + 462;
    let col_dmg = card_x + 566;
    let col_items = card_x + 632;

    for (x, label) in [
        (col_hero, "HERO"),
        (col_result, "RESULT"),
        (col_kda, "K / D / A"),
        (col_gpm, "GPM / XPM"),
        (col_dmg, "DMG"),
        (col_items, "ITEMS"),
    ] {
        canvas.draw_text(font_bold, 11.0, x, col_y, label, TEXT_MUTED);
    }

    // ------------------------------------------------------------- Match rows
    let mut y = col_y + col_hdr_h;
    for (idx, m) in slice.iter().enumerate() {
        let row_bg = if idx % 2 == 0 { BG_CARD } else { BG_CARD_ALT };
        let accent = if m.won { GREEN_ACCENT } else { RED_ACCENT };

        canvas.fill_rounded_rect(card_x, y, card_w, row_h, 8, row_bg);
        // Left win/loss accent stripe
        canvas.fill_rounded_rect(card_x, y, 5, row_h, 3, accent);

        // Hero portrait (68x38, 16:9)
        let portrait_x = col_hero;
        let portrait_y = y + (row_h - 38) / 2;
        if let Some(hero_img) = assets.heroes.get(&m.hero_id) {
            let scaled = resample_png(hero_img, 68, 38);
            canvas.blit(&scaled, portrait_x, portrait_y);
        } else {
            canvas.fill_rounded_rect(portrait_x, portrait_y, 68, 38, 4, BG_SLOT);
            let initials = hero_initials(&m.hero_name);
            let iw = measure_text(font_bold, 14.0, &initials);
            canvas.draw_text(
                font_bold,
                14.0,
                portrait_x + (68 - iw) / 2,
                portrait_y + 11,
                &initials,
                TEXT_SECONDARY,
            );
        }
        canvas.stroke_rect(portrait_x, portrait_y, 68, 38, BORDER_SUBTLE);

        // Hero name + Date / Duration / Side
        let text_x = portrait_x + 78;
        let h_name = truncate_chars(&m.hero_name, 19);
        canvas.draw_text(font_bold, 14.0, text_x, y + 11, &h_name, TEXT_PRIMARY);

        let date_str = format_utc_date(m.start_time);
        let dur_str = format_duration(m.duration_secs);
        let meta = format!("{date_str} · {dur_str} · {}", m.side_label());
        canvas.draw_text(font_regular, 11.0, text_x, y + 32, &meta, TEXT_MUTED);

        // Result pill
        let (pill_label, pill_fg, pill_bg) = if m.won {
            ("WIN", GREEN_TEXT, GREEN_BG)
        } else {
            ("LOSS", RED_TEXT, RED_BG)
        };
        let pill_w = 54_i32;
        let pill_h = 24_i32;
        let pill_y = y + (row_h - pill_h) / 2;
        canvas.fill_rounded_rect(col_result, pill_y, pill_w, pill_h, 6, pill_bg);
        let pl_w = measure_text(font_bold, 12.0, pill_label);
        canvas.draw_text(
            font_bold,
            12.0,
            col_result + (pill_w - pl_w) / 2,
            pill_y + 5,
            pill_label,
            pill_fg,
        );

        // K / D / A + ratio
        let kda_str = format!("{} / {} / {}", m.kills, m.deaths, m.assists);
        canvas.draw_text(font_bold, 13.5, col_kda, y + 11, &kda_str, TEXT_PRIMARY);
        let ratio_str = format!("{:.1} KDA", m.kda_ratio());
        canvas.draw_text(font_regular, 11.0, col_kda, y + 32, &ratio_str, TEXT_MUTED);

        // GPM / XPM + LH
        let gpm_xpm = match (m.gpm, m.xpm) {
            (Some(g), Some(x)) => format!("{g} / {x}"),
            (Some(g), None) => format!("{g} / -"),
            _ => "-".to_owned(),
        };
        canvas.draw_text(
            font_regular,
            13.0,
            col_gpm,
            y + 12,
            &gpm_xpm,
            TEXT_SECONDARY,
        );
        if let Some(lh) = m.last_hits {
            let lh_str = format!("{lh} LH");
            canvas.draw_text(font_regular, 11.0, col_gpm, y + 32, &lh_str, TEXT_MUTED);
        }

        // Hero Damage
        let dmg_str = m.hero_damage.map_or_else(|| "-".to_owned(), format_damage);
        canvas.draw_text(font_regular, 13.0, col_dmg, y + 20, &dmg_str, GOLD_TEXT);

        // Items: 6 main slots (34x25) + neutral slot (28x28 rounded)
        let slot_w = 34_i32;
        let slot_h = 25_i32;
        let slot_gap = 4_i32;
        let item_y = y + (row_h - slot_h) / 2;
        for (slot_idx, item_id) in m.items.iter().enumerate() {
            let sx = col_items + i32::try_from(slot_idx).unwrap_or(0) * (slot_w + slot_gap);
            canvas.fill_rounded_rect(sx, item_y, slot_w, slot_h, 3, BG_SLOT);
            if let Some(id) = item_id
                && let Some(item_img) = assets.items.get(id)
            {
                let scaled = resample_png(item_img, slot_w as usize, slot_h as usize);
                canvas.blit(&scaled, sx, item_y);
            }
            canvas.stroke_rect(sx, item_y, slot_w, slot_h, BORDER_SUBTLE);
        }

        // Neutral item (circle)
        let neutral_size = 28_i32;
        let neutral_x = col_items + 6 * (slot_w + slot_gap) + 6;
        let neutral_y = y + (row_h - neutral_size) / 2;
        canvas.fill_circle(
            neutral_x + neutral_size / 2,
            neutral_y + neutral_size / 2,
            neutral_size / 2,
            BG_SLOT,
        );
        if let Some(id) = m.neutral_item
            && let Some(item_img) = assets.items.get(&id)
        {
            let scaled = resample_png(item_img, neutral_size as usize, neutral_size as usize);
            canvas.blit_circle(&scaled, neutral_x, neutral_y);
        }
        canvas.stroke_circle(
            neutral_x + neutral_size / 2,
            neutral_y + neutral_size / 2,
            neutral_size / 2,
            BORDER_SUBTLE,
        );

        y += row_h + row_gap;
    }

    // --------------------------------------------------------- Footer summary
    if footer_h > 0 {
        let footer_y = y + 6;
        canvas.fill_rounded_rect(card_x, footer_y, card_w, footer_h, 8, BG_CARD_ALT);
        canvas.stroke_rounded_rect(card_x, footer_y, card_w, footer_h, 8, BORDER_SUBTLE);

        let prefix = format!("Top Heroes (Last {}):  ", summary.total);
        canvas.draw_text(
            font_bold,
            12.5,
            card_x + 16,
            footer_y + 14,
            &prefix,
            TEXT_SECONDARY,
        );
        let mut hx = card_x + 16 + measure_text(font_bold, 12.5, &prefix);
        let max_x = card_x + card_w - 20;
        for (i, h) in summary.heroes.iter().take(6).enumerate() {
            let chunk = if i == 0 {
                format!("{} {}-{}", h.hero_name, h.wins, h.losses)
            } else {
                format!("   ·   {} {}-{}", h.hero_name, h.wins, h.losses)
            };
            let cw = measure_text(font_regular, 12.5, &chunk);
            if hx + cw > max_x {
                break;
            }
            let color = if h.wins > h.losses {
                GREEN_TEXT
            } else if h.losses > h.wins {
                RED_TEXT
            } else {
                TEXT_PRIMARY
            };
            canvas.draw_text(font_regular, 12.5, hx, footer_y + 14, &chunk, color);
            hx += cw;
        }
    }

    canvas.encode_png()
}

fn format_duration(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn format_damage(dmg: i64) -> String {
    if dmg >= 1_000 {
        format!("{:.1}k", dmg as f64 / 1_000.0)
    } else {
        dmg.to_string()
    }
}

fn format_utc_date(unix: i64) -> String {
    if unix <= 0 {
        return "-".to_owned();
    }
    Utc.timestamp_opt(unix, 0)
        .single()
        .map_or_else(|| "-".to_owned(), |dt| dt.format("%m-%d %H:%M").to_string())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        format!(
            "{}…",
            text.chars()
                .take(max_chars.saturating_sub(1))
                .collect::<String>()
        )
    }
}

fn hero_initials(name: &str) -> String {
    let mut out = String::new();
    for word in name.split_whitespace().take(2) {
        if let Some(ch) = word.chars().next() {
            out.push(ch.to_ascii_uppercase());
        }
    }
    if out.is_empty() { "?".to_owned() } else { out }
}

// ------------------------------------------------------------------ Rasterizer

#[derive(Clone, Copy, Debug)]
struct Rgba([u8; 4]);

impl Rgba {
    const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self([r, g, b, 0xff])
    }
}

struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Canvas {
    fn new(width: usize, height: usize, bg: Rgba) -> Self {
        let mut pixels = vec![0_u8; width.saturating_mul(height).saturating_mul(4)];
        for px in pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&bg.0);
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    fn blend_pixel(&mut self, x: i32, y: i32, color: Rgba, alpha_scale: u8) {
        if x < 0 || y < 0 {
            return;
        }
        let (ux, uy) = (x as usize, y as usize);
        if ux >= self.width || uy >= self.height {
            return;
        }
        let src_a = (u32::from(color.0[3]) * u32::from(alpha_scale)) / 255;
        if src_a == 0 {
            return;
        }
        let idx = (uy * self.width + ux) * 4;
        if src_a == 255 {
            self.pixels[idx] = color.0[0];
            self.pixels[idx + 1] = color.0[1];
            self.pixels[idx + 2] = color.0[2];
            self.pixels[idx + 3] = 255;
            return;
        }
        let inv = 255 - src_a;
        for c in 0..3 {
            let dst = u32::from(self.pixels[idx + c]);
            let src = u32::from(color.0[c]);
            self.pixels[idx + c] = ((src * src_a + dst * inv + 127) / 255) as u8;
        }
        self.pixels[idx + 3] = 255;
    }

    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Rgba) {
        for py in y..(y + h) {
            for px in x..(x + w) {
                self.blend_pixel(px, py, color, 255);
            }
        }
    }

    fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Rgba) {
        self.fill_rect(x, y, w, 1, color);
        self.fill_rect(x, y + h - 1, w, 1, color);
        self.fill_rect(x, y, 1, h, color);
        self.fill_rect(x + w - 1, y, 1, h, color);
    }

    fn fill_rounded_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: Rgba) {
        let r = r.min(w / 2).min(h / 2).max(0);
        for dy in 0..h {
            for dx in 0..w {
                if inside_rounded_rect(dx, dy, w, h, r) {
                    self.blend_pixel(x + dx, y + dy, color, 255);
                }
            }
        }
    }

    fn stroke_rounded_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: Rgba) {
        let r = r.min(w / 2).min(h / 2).max(0);
        for dy in 0..h {
            for dx in 0..w {
                let inside_outer = inside_rounded_rect(dx, dy, w, h, r);
                let inside_inner = dx > 0
                    && dy > 0
                    && dx < w - 1
                    && dy < h - 1
                    && inside_rounded_rect(dx - 1, dy - 1, w - 2, h - 2, (r - 1).max(0));
                if inside_outer && !inside_inner {
                    self.blend_pixel(x + dx, y + dy, color, 255);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: i32, cy: i32, radius: i32, color: Rgba) {
        let r2 = radius * radius;
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if dx * dx + dy * dy <= r2 {
                    self.blend_pixel(cx + dx, cy + dy, color, 255);
                }
            }
        }
    }

    fn stroke_circle(&mut self, cx: i32, cy: i32, radius: i32, color: Rgba) {
        let outer2 = radius * radius;
        let inner = (radius - 1).max(0);
        let inner2 = inner * inner;
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                let d2 = dx * dx + dy * dy;
                if d2 <= outer2 && d2 >= inner2 {
                    self.blend_pixel(cx + dx, cy + dy, color, 255);
                }
            }
        }
    }

    fn blit(&mut self, image: &DecodedPng, dst_x: i32, dst_y: i32) {
        for sy in 0..image.height {
            for sx in 0..image.width {
                let idx = (sy * image.width + sx) * 4;
                let px = Rgba([
                    image.pixels[idx],
                    image.pixels[idx + 1],
                    image.pixels[idx + 2],
                    image.pixels[idx + 3],
                ]);
                self.blend_pixel(dst_x + sx as i32, dst_y + sy as i32, px, 255);
            }
        }
    }

    fn blit_circle(&mut self, image: &DecodedPng, dst_x: i32, dst_y: i32) {
        let cx = image.width as f32 / 2.0;
        let cy = image.height as f32 / 2.0;
        let r = cx.min(cy);
        let r2 = r * r;
        for sy in 0..image.height {
            for sx in 0..image.width {
                let dx = sx as f32 + 0.5 - cx;
                let dy = sy as f32 + 0.5 - cy;
                if dx * dx + dy * dy > r2 {
                    continue;
                }
                let idx = (sy * image.width + sx) * 4;
                let px = Rgba([
                    image.pixels[idx],
                    image.pixels[idx + 1],
                    image.pixels[idx + 2],
                    image.pixels[idx + 3],
                ]);
                self.blend_pixel(dst_x + sx as i32, dst_y + sy as i32, px, 255);
            }
        }
    }

    fn draw_text(
        &mut self,
        font: Option<&Font>,
        px_size: f32,
        x: i32,
        y: i32,
        text: &str,
        color: Rgba,
    ) {
        let Some(font) = font else {
            return;
        };
        let ascent = font
            .horizontal_line_metrics(px_size)
            .map_or(px_size * 0.8, |m| m.ascent);
        let baseline = y as f32 + ascent;
        let mut cursor = x as f32;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if let Some(p) = prev
                && let Some(kern) = font.horizontal_kern(p, ch, px_size)
            {
                cursor += kern;
            }
            let (metrics, bitmap) = font.rasterize(ch, px_size);
            let gx = (cursor + metrics.xmin as f32).round() as i32;
            let gy = (baseline - metrics.height as f32 - metrics.ymin as f32).round() as i32;
            for by in 0..metrics.height {
                for bx in 0..metrics.width {
                    let coverage = bitmap[by * metrics.width + bx];
                    if coverage > 0 {
                        self.blend_pixel(gx + bx as i32, gy + by as i32, color, coverage);
                    }
                }
            }
            cursor += metrics.advance_width;
            prev = Some(ch);
        }
    }

    fn encode_png(&self) -> Vec<u8> {
        let mut raw = Vec::with_capacity((self.width * 4 + 1) * self.height);
        for row in 0..self.height {
            raw.push(0); // filter type None
            let start = row * self.width * 4;
            raw.extend_from_slice(&self.pixels[start..start + self.width * 4]);
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        let _ = encoder.write_all(&raw);
        let compressed = encoder.finish().unwrap_or_default();

        let mut png = Vec::with_capacity(compressed.len() + 64);
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&(self.width as u32).to_be_bytes());
        ihdr.extend_from_slice(&(self.height as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        write_png_chunk(&mut png, b"IHDR", &ihdr);
        write_png_chunk(&mut png, b"IDAT", &compressed);
        write_png_chunk(&mut png, b"IEND", &[]);
        png
    }
}

fn inside_rounded_rect(dx: i32, dy: i32, w: i32, h: i32, r: i32) -> bool {
    if r <= 0 {
        return true;
    }
    let rx = if dx < r {
        r - 1 - dx
    } else if dx >= w - r {
        dx - (w - r)
    } else {
        0
    };
    let ry = if dy < r {
        r - 1 - dy
    } else if dy >= h - r {
        dy - (h - r)
    } else {
        0
    };
    rx * rx + ry * ry <= r * r
}

fn measure_text(font: Option<&Font>, px_size: f32, text: &str) -> i32 {
    let Some(font) = font else {
        return 0;
    };
    let mut width = 0.0_f32;
    let mut prev: Option<char> = None;
    for ch in text.chars() {
        if let Some(p) = prev
            && let Some(kern) = font.horizontal_kern(p, ch, px_size)
        {
            width += kern;
        }
        width += font.metrics(ch, px_size).advance_width;
        prev = Some(ch);
    }
    width.ceil() as i32
}

fn resample_png(image: &DecodedPng, width: usize, height: usize) -> DecodedPng {
    if image.width == 0 || image.height == 0 || width == 0 || height == 0 {
        return DecodedPng {
            width,
            height,
            pixels: vec![0_u8; width * height * 4],
        };
    }
    let mut pixels = vec![0_u8; width * height * 4];
    for dy in 0..height {
        let y = ((dy as f32 + 0.5) * image.height as f32 / height as f32 - 0.5)
            .clamp(0.0, (image.height - 1) as f32);
        let y0 = y.floor() as usize;
        let y1 = (y0 + 1).min(image.height - 1);
        let fy = y - y0 as f32;
        for dx in 0..width {
            let x = ((dx as f32 + 0.5) * image.width as f32 / width as f32 - 0.5)
                .clamp(0.0, (image.width - 1) as f32);
            let x0 = x.floor() as usize;
            let x1 = (x0 + 1).min(image.width - 1);
            let fx = x - x0 as f32;
            let mut alpha = 0.0;
            let mut rgb = [0.0; 3];
            for (sx, sy, weight) in [
                (x0, y0, (1.0 - fx) * (1.0 - fy)),
                (x1, y0, fx * (1.0 - fy)),
                (x0, y1, (1.0 - fx) * fy),
                (x1, y1, fx * fy),
            ] {
                let px = &image.pixels[(sy * image.width + sx) * 4..][..4];
                let a = f32::from(px[3]) * weight;
                alpha += a;
                for c in 0..3 {
                    rgb[c] += f32::from(px[c]) * a;
                }
            }
            if alpha > 0.0 {
                let out = &mut pixels[(dy * width + dx) * 4..][..4];
                for c in 0..3 {
                    out[c] = (rgb[c] / alpha).round() as u8;
                }
                out[3] = alpha.round() as u8;
            }
        }
    }
    DecodedPng {
        width,
        height,
        pixels,
    }
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = 0xffff_ffff_u32;
    for &byte in kind.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 == 1 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    out.extend_from_slice(&(!crc).to_be_bytes());
}

// Keep unused constant lint clean if BLURPLE_ACCENT is reserved for future accents.
const _: Rgba = BLURPLE_ACCENT;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sample_match(match_id: i64, hero_id: i64, won: bool) -> RecentMatchEntry {
        RecentMatchEntry {
            match_id,
            start_time: 1_796_495_085,
            hero_id,
            hero_name: hero_name(hero_id),
            is_radiant: true,
            won,
            duration_secs: 2154,
            kills: 13,
            deaths: 1,
            assists: 14,
            gpm: Some(560),
            xpm: Some(895),
            hero_damage: Some(35_956),
            last_hits: Some(197),
            items: [Some(96), Some(37), Some(77), None, None, None],
            neutral_item: Some(1873),
        }
    }

    #[test]
    fn parses_all_common_steam_identifier_formats() {
        assert_eq!(parse_steam_identifier("69576061"), Some(69_576_061));
        assert_eq!(
            parse_steam_identifier("76561198029841789"),
            Some(69_576_061)
        );
        assert_eq!(
            parse_steam_identifier("STEAM_0:1:34788030"),
            Some(69_576_061)
        );
        assert_eq!(parse_steam_identifier("[U:1:69576061]"), Some(69_576_061));
        assert_eq!(
            parse_steam_identifier("https://www.dotabuff.com/players/69576061"),
            Some(69_576_061)
        );
        assert_eq!(
            parse_steam_identifier("https://www.opendota.com/players/69576061/overview"),
            Some(69_576_061)
        );
        assert_eq!(
            parse_steam_identifier("https://steamcommunity.com/profiles/76561198029841789/"),
            Some(69_576_061)
        );
        assert_eq!(parse_steam_identifier("not-an-id"), None);
    }

    #[test]
    fn parses_opendota_match_rows_including_items_and_neutral() {
        let rows = vec![json!({
            "match_id": 9_121_966_647_i64,
            "player_slot": 129,
            "radiant_win": false,
            "duration": 2154,
            "hero_id": 101,
            "start_time": 1_796_495_085_i64,
            "kills": 13,
            "deaths": 1,
            "assists": 14,
            "gold_per_min": 560,
            "xp_per_min": 895,
            "hero_damage": 35_956,
            "last_hits": 197,
            "item_0": 96,
            "item_1": 37,
            "item_2": 0,
            "item_3": 0,
            "item_4": 273,
            "item_5": 220,
            "item_neutral": 1873
        })];
        let parsed = parse_opendota_matches(&rows);
        assert_eq!(parsed.len(), 1);
        let m = &parsed[0];
        assert_eq!(m.match_id, 9_121_966_647);
        assert!(!m.is_radiant);
        assert!(m.won);
        assert_eq!(
            m.items,
            [Some(96), Some(37), None, None, Some(273), Some(220)]
        );
        assert_eq!(m.neutral_item, Some(1873));
    }

    #[test]
    fn summary_and_markdown_cover_all_n_games_without_new_badge() {
        let matches = vec![
            sample_match(101, 101, true),
            sample_match(102, 45, false),
            sample_match(103, 45, true),
        ];
        let summary = RecentMatchesSummary::from_matches(&matches);
        assert_eq!(summary.wins, 2);
        assert_eq!(summary.losses, 1);
        let md = format_recent_page_markdown(&matches, &summary, 0, 2);
        assert!(md.contains("**2W-1L (67%)**"));
        assert!(md.contains("https://www.dotabuff.com/matches/101"));
        assert!(md.contains("https://www.dotabuff.com/matches/102"));
        assert!(!md.contains("https://www.dotabuff.com/matches/103"));
        assert!(!md.to_ascii_lowercase().contains("new since"));
    }

    #[test]
    fn renders_valid_png_card_with_hero_and_item_icons() {
        let matches = vec![sample_match(101, 101, true), sample_match(102, 45, false)];
        let summary = RecentMatchesSummary::from_matches(&matches);
        let tiny = Canvas::new(4, 4, GREEN_ACCENT).encode_png();
        let mut assets = RecentMatchAssets::default();
        assets.insert_hero_png(101, &tiny);
        assets.insert_item_png(96, &tiny);
        assets.insert_item_png(1873, &tiny);

        let png = render_recent_matches_card(
            "#1 stunna",
            69_576_061,
            &matches,
            &summary,
            0,
            RECENT_MATCHES_PAGE_SIZE,
            &assets,
        );
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = decode_png(&png).expect("rendered card must decode as PNG");
        assert_eq!(decoded.width, 940);
        assert!(decoded.height > 200);
    }
}
