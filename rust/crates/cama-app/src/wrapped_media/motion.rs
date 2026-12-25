//! GIF encoding for card reveals.
//!
//! Cards are mostly flat color, so one shared palette fits every frame. Each
//! frame stores only the region that changed since the one before it, and
//! pixels that did not change inside that region are transparent.

use std::borrow::Cow;

use super::stage::Stage;
use super::*;

pub(super) const FRAMES: usize = 30;
/// Hundredths of a second. Twenty-five frames a second is near the fastest pace
/// that clients honor rather than slow down.
const FRAME_DELAY: u16 = 4;
/// Seconds into a two-beat card at which its timeline reaches each mark: the
/// setup is in by 1 s and holds to 5.6 s so a person can read it, the wipe
/// takes about half a second, and the punchline settles by 7.2 s. Marks sit
/// on frame boundaries. Unchanged frames merge, so holds are cheap.
const TWO_BEAT_PACE: [(f32, f32); 6] = [
    (0.0, 0.0),
    (1.0, 0.30),
    (5.6, 0.48),
    (6.08, 0.56),
    (7.2, 0.92),
    (7.52, 1.0),
];
/// One frame every `FRAME_DELAY`, start to end of the paced timeline.
const TWO_BEAT_FRAMES: usize = 189;
/// The patch cover downloads its update for about two seconds, then resolves
/// into the title: five seconds in all.
const PATCH_COVER_FRAMES: usize = 126;
/// The patch chapters reveal row by row, slowly enough to read along: about
/// four and a half seconds for a full card.
const HERO_PATCH_FRAMES: usize = 116;
const ITEM_PATCH_FRAMES: usize = 112;
const TALENT_FRAMES: usize = 116;
const BUG_FIX_FRAMES: usize = 116;
/// No loop extension: one reveal, then the finished card. If a client replays it
/// anyway, a long hold keeps the card readable between plays.
const FINAL_HOLD: u16 = 600;
const WIDTH: usize = WRAPPED_SLIDE_WIDTH;
const HEIGHT: usize = WRAPPED_SLIDE_HEIGHT;
/// Colors available to the image; the last palette slot means "unchanged".
const COLORS: usize = 255;

pub(super) fn frame_count(layout: WrappedLayout) -> usize {
    match layout {
        WrappedLayout::TwoBeat => TWO_BEAT_FRAMES,
        WrappedLayout::HeroPatch => HERO_PATCH_FRAMES,
        WrappedLayout::ItemPatch => ITEM_PATCH_FRAMES,
        WrappedLayout::Talents => TALENT_FRAMES,
        WrappedLayout::BugFixes => BUG_FIX_FRAMES,
        _ => FRAMES,
    }
}

/// A card's frame count and the delay of each frame.
pub(super) fn pace(slide: &WrappedSlideData) -> (usize, u16) {
    match slide.layout {
        WrappedLayout::Cover if slide.theme == WrappedTheme::Patch => {
            (PATCH_COVER_FRAMES, FRAME_DELAY)
        }
        // Award setups need a beat before the prize is named. Keep the same
        // timeline and final frame, but give that reveal twice the reading time.
        WrappedLayout::Award | WrappedLayout::PatchNotes => (FRAMES, FRAME_DELAY * 2),
        layout => (frame_count(layout), FRAME_DELAY),
    }
}

/// Where frame `index` of `frames` falls on the card's timeline, from 0 to 1.
pub(super) fn frame_time(layout: WrappedLayout, index: usize, frames: usize) -> f32 {
    if layout != WrappedLayout::TwoBeat {
        return index as f32 / (frames - 1).max(1) as f32;
    }
    let seconds = index as f32 * f32::from(FRAME_DELAY) / 100.0;
    let mut marks = TWO_BEAT_PACE.windows(2);
    marks.find(|pair| seconds <= pair[1].0).map_or(1.0, |pair| {
        let ((from, start), (to, end)) = (pair[0], pair[1]);
        start + (end - start) * (seconds - from) / (to - from)
    })
}

pub(super) fn animate(slide: &WrappedSlideData) -> Result<Vec<u8>, gif::EncodingError> {
    let (frames, frame_delay) = pace(slide);
    let mut stage = Stage::new(slide);
    let colors = shared_palette(&mut stage, frames);
    let transparent = (colors.len() / 3) as u8;
    let mut table = colors.clone();
    table.extend_from_slice(&[0, 0, 0]);
    let mut mapper = ColorMapper::new(&colors);
    let mut bytes = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut bytes, WIDTH as u16, HEIGHT as u16, &table)?;
        let mut previous_pixels = vec![0; WIDTH * HEIGHT * 4];
        let mut previous = vec![0; WIDTH * HEIGHT];
        let mut indexed = vec![0; WIDTH * HEIGHT];
        let mut pending: Option<gif::Frame<'static>> = None;
        for index in 0..frames {
            let t = frame_time(slide.layout, index, frames);
            let pixels = &stage.paint(t).pixels;
            for (y, row) in pixels.chunks_exact(WIDTH * 4).enumerate() {
                let range = y * WIDTH..(y + 1) * WIDTH;
                if index > 0 && row == &previous_pixels[range.start * 4..range.end * 4] {
                    indexed[range.clone()].copy_from_slice(&previous[range]);
                } else {
                    mapper.map(row, &mut indexed[range]);
                }
            }
            let frame = if index == 0 {
                Some(sub_frame(
                    None,
                    &indexed,
                    (0, 0, WIDTH, HEIGHT),
                    transparent,
                    frame_delay,
                ))
            } else {
                changed_region(&previous, &indexed).map(|region| {
                    sub_frame(Some(&previous), &indexed, region, transparent, frame_delay)
                })
            };
            if let Some(frame) = frame {
                if let Some(ready) = pending.replace(frame) {
                    encoder.write_frame(&ready)?;
                }
            } else if let Some(frame) = &mut pending {
                frame.delay = frame.delay.saturating_add(frame_delay);
            }
            std::mem::swap(&mut previous_pixels, &mut stage.canvas.pixels);
            std::mem::swap(&mut previous, &mut indexed);
        }
        if let Some(mut frame) = pending {
            frame.delay = FINAL_HOLD;
            encoder.write_frame(&frame)?;
        }
    }
    Ok(bytes)
}

#[inline]
fn rgb_key(r: u8, g: u8, b: u8) -> u32 {
    (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

#[inline]
fn rgb_slot(key: u32, mask: usize) -> usize {
    (key.wrapping_mul(0x9E37_79B1) >> 18) as usize & mask
}

/// Exact colors when a card has few enough, otherwise a quantized palette drawn
/// from across the timeline so transient colors still have a home. A longer
/// timeline is sampled more often, so both beats of a two-beat card count.
fn shared_palette(stage: &mut Stage<'_>, frames: usize) -> Vec<u8> {
    let count = if frames > FRAMES { 6 } else { 4 };
    let samples = (0..count).map(|index| 1.0 - index as f32 / count as f32);
    let mut stacked = Vec::with_capacity(WIDTH * HEIGHT * 4 * count);
    for t in samples {
        stacked.extend_from_slice(&stage.paint(t).pixels);
    }
    // Open-addressed RGB24 table (`u32::MAX` empty sentinel) for up to 256 colors.
    const TABLE_SIZE: usize = 1024;
    const TABLE_MASK: usize = TABLE_SIZE - 1;
    let mut seen = [u32::MAX; TABLE_SIZE];
    let mut unique = Vec::with_capacity(257);
    let mut last = [0_u8; 4];
    for pixel in stacked.chunks_exact(4) {
        if pixel != last {
            last.copy_from_slice(pixel);
            let key = rgb_key(pixel[0], pixel[1], pixel[2]);
            let mut slot = rgb_slot(key, TABLE_MASK);
            loop {
                let existing = seen[slot];
                if existing == key {
                    break;
                }
                if existing == u32::MAX {
                    seen[slot] = key;
                    unique.push([pixel[0], pixel[1], pixel[2]]);
                    break;
                }
                slot = (slot + 1) & TABLE_MASK;
            }
            if unique.len() > 256 {
                break;
            }
        }
    }
    let mut palette = if unique.len() <= 256 {
        // Sorting keeps output reproducible.
        unique.sort_unstable();
        unique.concat()
    } else {
        // Only the RGB table is needed here. Indexing the sample as a GIF
        // frame would remap every pixel before the animation even starts.
        color_quant::NeuQuant::new(10, 256, &stacked).color_map_rgb()
    };
    // Free one slot for transparency by retiring the least-used color.
    if palette.len() / 3 > COLORS {
        let mut uses = vec![0_usize; palette.len() / 3];
        let mut final_frame = vec![0; WIDTH * HEIGHT];
        ColorMapper::new(&palette).map(&stacked[..WIDTH * HEIGHT * 4], &mut final_frame);
        for index in final_frame {
            uses[index as usize] += 1;
        }
        let rarest = (0..uses.len())
            .min_by_key(|index| uses[*index])
            .unwrap_or(0);
        palette.drain(rarest * 3..rarest * 3 + 3);
    }
    palette
}

const CACHE_SIZE: usize = 16_384;
const CACHE_MASK: usize = CACHE_SIZE - 1;

#[derive(Clone, Copy)]
struct PaletteEntry {
    sum: i32,
    r: i32,
    g: i32,
    b: i32,
    orig_idx: u8,
}

pub(super) struct ColorMapper {
    entries: Vec<PaletteEntry>,
    cache_key: Box<[u32; CACHE_SIZE]>,
    cache_val: Box<[u8; CACHE_SIZE]>,
}

impl ColorMapper {
    pub(super) fn new(palette: &[u8]) -> Self {
        let mut cache_key = Box::new([u32::MAX; CACHE_SIZE]);
        let mut cache_val = Box::new([0_u8; CACHE_SIZE]);
        let mut entries = Vec::with_capacity(palette.len() / 3);
        for (idx, chunk) in palette.chunks_exact(3).enumerate() {
            let (r, g, b) = (
                i32::from(chunk[0]),
                i32::from(chunk[1]),
                i32::from(chunk[2]),
            );
            let orig_idx = idx as u8;
            entries.push(PaletteEntry {
                sum: r + g + b,
                r,
                g,
                b,
                orig_idx,
            });
            let key = rgb_key(chunk[0], chunk[1], chunk[2]);
            let slot = rgb_slot(key, CACHE_MASK);
            // First occurrence wins for duplicate palette entries, matching `min_by_key`.
            if cache_key[slot] != key {
                cache_key[slot] = key;
                cache_val[slot] = orig_idx;
            }
        }
        entries.sort_unstable_by_key(|e| (e.sum, e.orig_idx));
        Self {
            entries,
            cache_key,
            cache_val,
        }
    }

    pub(super) fn map(&mut self, pixels: &[u8], output: &mut [u8]) {
        if pixels.is_empty() {
            return;
        }
        // Flat cards are long runs of one color; remembering the last pixel
        // skips almost every lookup.
        let mut last = rgb_key(pixels[0], pixels[1], pixels[2]);
        let mut last_index = self.lookup(pixels[0], pixels[1], pixels[2], last);
        for (pixel, index) in pixels.chunks_exact(4).zip(output) {
            let key = rgb_key(pixel[0], pixel[1], pixel[2]);
            if key != last {
                last = key;
                last_index = self.lookup(pixel[0], pixel[1], pixel[2], key);
            }
            *index = last_index;
        }
    }

    #[inline]
    fn lookup(&mut self, r: u8, g: u8, b: u8, key: u32) -> u8 {
        let slot = rgb_slot(key, CACHE_MASK);
        if self.cache_key[slot] == key {
            return self.cache_val[slot];
        }
        let idx = self.search(i32::from(r), i32::from(g), i32::from(b));
        self.cache_key[slot] = key;
        self.cache_val[slot] = idx;
        idx
    }

    fn search(&self, r: i32, g: i32, b: i32) -> u8 {
        let entries = &self.entries;
        if entries.is_empty() {
            return 0;
        }
        let target_sum = r + g + b;
        let mid = entries.partition_point(|e| e.sum < target_sum);
        let mut best_dist = 3 * 255 * 255 + 1;
        let mut best_idx = u8::MAX;

        // Expand outward from `target_sum`; Cauchy-Schwarz gives `(Δsum)^2 <= 3 * Δrgb^2`.
        let mut left = mid;
        while left > 0 {
            left -= 1;
            let e = entries[left];
            let ds = target_sum - e.sum;
            if ds * ds > 3 * best_dist {
                break;
            }
            let dr = e.r - r;
            let dg = e.g - g;
            let db = e.b - b;
            let dist = dr * dr + dg * dg + db * db;
            if dist < best_dist || (dist == best_dist && e.orig_idx < best_idx) {
                best_dist = dist;
                best_idx = e.orig_idx;
            }
        }
        let mut right = mid;
        while right < entries.len() {
            let e = entries[right];
            let ds = e.sum - target_sum;
            if ds * ds > 3 * best_dist {
                break;
            }
            let dr = e.r - r;
            let dg = e.g - g;
            let db = e.b - b;
            let dist = dr * dr + dg * dg + db * db;
            if dist < best_dist || (dist == best_dist && e.orig_idx < best_idx) {
                best_dist = dist;
                best_idx = e.orig_idx;
            }
            right += 1;
        }
        best_idx
    }
}

/// `(left, top, right, bottom)` around every differing pixel.
fn changed_region(before: &[u8], after: &[u8]) -> Option<(usize, usize, usize, usize)> {
    let row = |y: usize| y * WIDTH..(y + 1) * WIDTH;
    let top = (0..HEIGHT).find(|y| before[row(*y)] != after[row(*y)])?;
    let bottom = (top..HEIGHT)
        .rev()
        .find(|y| before[row(*y)] != after[row(*y)])?
        + 1;
    let (mut left, mut right) = (WIDTH, 0);
    for y in top..bottom {
        let range = row(y);
        let (old, new) = (&before[range.clone()], &after[range]);
        if old == new {
            continue;
        }
        if let Some(first) = (0..WIDTH).find(|x| old[*x] != new[*x]) {
            left = left.min(first);
            let last = (first..WIDTH)
                .rev()
                .find(|x| old[*x] != new[*x])
                .unwrap_or(first);
            right = right.max(last + 1);
        }
    }
    Some((left, top, right, bottom))
}

fn sub_frame(
    before: Option<&[u8]>,
    indexed: &[u8],
    region: (usize, usize, usize, usize),
    transparent: u8,
    frame_delay: u16,
) -> gif::Frame<'static> {
    let (left, top, right, bottom) = region;
    let mut buffer = Vec::with_capacity((right - left) * (bottom - top));
    for y in top..bottom {
        let range = y * WIDTH + left..y * WIDTH + right;
        match before {
            Some(before) => buffer.extend(
                before[range.clone()]
                    .iter()
                    .zip(&indexed[range])
                    .map(|(old, new)| if old == new { transparent } else { *new }),
            ),
            None => buffer.extend_from_slice(&indexed[range]),
        }
    }
    gif::Frame {
        left: left as u16,
        top: top as u16,
        width: (right - left) as u16,
        height: (bottom - top) as u16,
        delay: frame_delay,
        dispose: gif::DisposalMethod::Keep,
        transparent: before.map(|_| transparent),
        buffer: Cow::Owned(buffer),
        ..gif::Frame::default()
    }
}

#[cfg(test)]
mod tests {
    use super::ColorMapper;

    #[test]
    fn color_mapper_matches_brute_force_including_ties_and_duplicates() {
        let mut palette = Vec::new();
        // Deliberately include duplicate entries and symmetric tie candidates.
        for rgb in [
            [0, 0, 0],
            [255, 255, 255],
            [100, 100, 100],
            [100, 100, 100],
            [80, 120, 100],
            [120, 80, 100],
            [100, 80, 120],
            [15, 200, 45],
            [210, 30, 190],
        ] {
            palette.extend_from_slice(&rgb);
        }
        let mut state = 0x1234_5678_u32;
        for _ in 0..200 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = (state >> 16) as u8;
            let g = (state >> 8) as u8;
            let b = state as u8;
            palette.extend_from_slice(&[r, g, b]);
        }
        let mut pixels = Vec::with_capacity(4 * 400);
        for rgb in [
            [100, 100, 100],
            [90, 90, 90],
            [100, 90, 110],
            [0, 0, 0],
            [255, 255, 255],
        ] {
            pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        for _ in 0..395 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            pixels.extend_from_slice(&[(state >> 16) as u8, (state >> 8) as u8, state as u8, 255]);
        }
        let mut got = vec![0_u8; pixels.len() / 4];
        ColorMapper::new(&palette).map(&pixels, &mut got);
        for (px, got_idx) in pixels.chunks_exact(4).zip(got) {
            let expected = palette
                .chunks_exact(3)
                .enumerate()
                .min_by_key(|(_, entry)| {
                    (0..3)
                        .map(|c| (i32::from(entry[c]) - i32::from(px[c])).pow(2))
                        .sum::<i32>()
                })
                .map_or(0, |(idx, _)| idx as u8);
            assert_eq!(got_idx, expected, "rgb={:?}", &px[..3]);
        }
    }
}
