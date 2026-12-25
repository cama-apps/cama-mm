//! Bundled illustrations and per-player game art. External avatar data never
//! reaches this trusted-asset path.
use super::stage::{HEIGHT, PlacedArt, PreparedArt, Stage, WIDTH};
use super::*;

/// The largest box an illustration or game scene is drawn into.
const SPOTLIGHT_FRAME: (usize, usize) = (640, 320);
const CHARACTER_FRAME: (usize, usize) = (300, 300);
const COVER_ART_HEIGHT: usize = 480;
/// Hero portraits beside ranked rows: half of Steam's 256x144 portrait.
pub(super) const ROW_FRAME: (usize, usize) = (128, 72);
pub(super) const RECAP_ROW_FRAME: (usize, usize) = (80, 45);
/// The hero inside a two-beat setup's frame, 16:9 like Steam's portraits.
pub(super) const BEAT_FRAME: (usize, usize) = (384, 216);
/// The available letterbox for a Cinema punchline.
pub(super) const CINEMA_FRAME: (usize, usize) = (720, 332);
/// Space for the main hero beside the top-heroes heading.
pub(super) const TOP_HERO_FRAME: (usize, usize) = (220, 220);

fn battlefield() -> Option<&'static DecodedPng> {
    static IMAGE: OnceLock<Option<DecodedPng>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            decode_png(include_bytes!(
                "../../../../../assets/wrapped/battlefield.png"
            ))
        })
        .as_ref()
}

fn patch_courier() -> Option<&'static DecodedPng> {
    static IMAGE: OnceLock<Option<DecodedPng>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            decode_png(include_bytes!(
                "../../../../../assets/wrapped/patch-courier.png"
            ))
        })
        .as_ref()
}

fn character(kind: WrappedArtwork) -> Option<&'static DecodedPng> {
    static WARD: OnceLock<Option<DecodedPng>> = OnceLock::new();
    static COURIER: OnceLock<Option<DecodedPng>> = OnceLock::new();
    match kind {
        WrappedArtwork::Ward => WARD
            .get_or_init(|| decode_png(include_bytes!("../../../../../assets/wrapped/ward.png")))
            .as_ref(),
        WrappedArtwork::Courier => COURIER
            .get_or_init(|| decode_png(include_bytes!("../../../../../assets/wrapped/courier.png")))
            .as_ref(),
        WrappedArtwork::None => None,
    }
}

fn patch_courier_art() -> Option<PreparedArt> {
    static ART: OnceLock<Option<PreparedArt>> = OnceLock::new();
    ART.get_or_init(|| {
        patch_courier().map(|image| resample(image, WIDTH as usize, COVER_ART_HEIGHT))
    })
    .clone()
}

fn battlefield_art() -> Option<PreparedArt> {
    static ART: OnceLock<Option<PreparedArt>> = OnceLock::new();
    ART.get_or_init(|| {
        battlefield().map(|image| {
            let scale = WIDTH as f32 / image.width as f32;
            let height = ((image.height as f32 * scale) as usize).max(COVER_ART_HEIGHT);
            resample(image, WIDTH as usize, height)
        })
    })
    .clone()
}

fn character_art(kind: WrappedArtwork) -> Option<PreparedArt> {
    static WARD_ART: OnceLock<Option<PreparedArt>> = OnceLock::new();
    static COURIER_ART: OnceLock<Option<PreparedArt>> = OnceLock::new();
    match kind {
        WrappedArtwork::Ward => WARD_ART
            .get_or_init(|| {
                character(kind).map(|image| resample(image, CHARACTER_FRAME.0, CHARACTER_FRAME.1))
            })
            .clone(),
        WrappedArtwork::Courier => COURIER_ART
            .get_or_init(|| {
                character(kind).map(|image| resample(image, CHARACTER_FRAME.0, CHARACTER_FRAME.1))
            })
            .clone(),
        WrappedArtwork::None => None,
    }
}

/// Resample whichever art this card shows, once, before its frames are painted.
pub(super) fn prepare(slide: &WrappedSlideData) -> Option<PreparedArt> {
    match slide.layout {
        WrappedLayout::Cover if slide.theme == WrappedTheme::Patch => patch_courier_art(),
        WrappedLayout::Cover => battlefield_art().map(|art| duotone(art, slide)),
        WrappedLayout::Spotlight => slide.art_png.as_deref().and_then(decode_png).map(|image| {
            let (width, height) = fit_within(&image, SPOTLIGHT_FRAME);
            resample(&image, width, height)
        }),
        WrappedLayout::TopList => slide
            .rows
            .first()
            .and_then(|row| row.image_png.as_deref())
            .and_then(decode_png)
            .or_else(|| slide.art_png.as_deref().and_then(decode_art_png))
            .map(|image| fitted(&image, TOP_HERO_FRAME)),
        WrappedLayout::BigNumber => character_art(slide.artwork),
        // A patch superlative's medal shows the item it is named for.
        WrappedLayout::Award if super::patches::is_patch_award(slide) => slide
            .art_png
            .as_deref()
            .and_then(decode_png)
            .map(|image| fitted(&image, super::patches::MEDAL_ICON)),
        _ => None,
    }
}

/// Resample each row's picture once. Rows without one stay `None`.
pub(super) fn prepare_rows(slide: &WrappedSlideData) -> Vec<Option<PreparedArt>> {
    let frame = match slide.layout {
        WrappedLayout::TopList => ROW_FRAME,
        WrappedLayout::Recap => RECAP_ROW_FRAME,
        WrappedLayout::HeroPatch => super::updates::hero_portrait(slide),
        WrappedLayout::ItemPatch => super::updates::item_icon(slide),
        WrappedLayout::BugFixes => super::updates::FIX_PORTRAIT,
        _ => return Vec::new(),
    };
    let ranked = matches!(slide.layout, WrappedLayout::TopList | WrappedLayout::Recap);
    slide
        .rows
        .iter()
        .map(|row| {
            let image = decode_png(row.image_png.as_deref()?)?;
            if !ranked {
                return Some(fitted(&image, frame));
            }
            let (width, height) = fit_within(&image, frame);
            Some(resample(&image, width, height))
        })
        .collect()
}

/// The most ability icons a hero block shows.
const MOST_ROW_ICONS: usize = 4;

/// Resample each hero block's ability icons once. Icons that do not decode
/// are skipped, so the rest close up.
pub(super) fn prepare_row_icons(slide: &WrappedSlideData) -> Vec<Vec<PreparedArt>> {
    if slide.layout != WrappedLayout::HeroPatch {
        return Vec::new();
    }
    let side = super::updates::hero_icon(slide);
    slide
        .rows
        .iter()
        .map(|row| {
            row.icons
                .iter()
                .filter_map(|bytes| decode_png(bytes))
                .take(MOST_ROW_ICONS)
                .map(|image| fitted(&image, (side, side)))
                .collect()
        })
        .collect()
}

/// The whole of `image`, as large as fits `frame`. Small game icons are
/// enlarged; portraits shrink without shimmering.
fn fitted(image: &DecodedPng, frame: (usize, usize)) -> PreparedArt {
    let region = (0.0, 0.0, image.width as f32, image.height as f32);
    resample_region(image, region, fit_within(image, frame))
}

/// Framed shots use the Steam portrait. The full-body render stands beside
/// a Plain punchline. If only one image decodes, it serves both roles.
pub(super) fn prepare_beat(
    slide: &WrappedSlideData,
) -> (Option<PreparedArt>, Option<PreparedArt>, Option<PlacedArt>) {
    let portrait = slide.hero_portrait_png.as_deref().and_then(decode_png);
    let treatment = slide.beat.as_ref().map(|beat| beat.treatment);
    let render = if portrait.is_none() || treatment == Some(WrappedPunch::Plain) {
        slide.art_png.as_deref().and_then(decode_art_png)
    } else {
        None
    };
    let Some(framed) = portrait.as_ref().or(render.as_ref()) else {
        return (None, None, None);
    };
    let still =
        (treatment == Some(WrappedPunch::Cinema)).then(|| vignette(fitted(framed, CINEMA_FRAME)));
    let beside = super::beats::punch_art_clearance(slide).and_then(|taken| {
        super::placement::place_beside(render.as_ref().unwrap_or(framed), &taken)
    });
    (Some(fitted(framed, BEAT_FRAME)), still, beside)
}

/// Resample `region` of `image` into `frame`, averaging several premultiplied
/// bilinear taps per pixel so large renders shrink without shimmering edges.
pub(super) fn resample_region(
    image: &DecodedPng,
    region: (f32, f32, f32, f32),
    frame: (usize, usize),
) -> PreparedArt {
    let (left, top, region_width, region_height) = region;
    let (width, height) = frame;
    let step = (region_width / width as f32, region_height / height as f32);
    let taps = (step.0.max(step.1).ceil() as usize).clamp(1, 4);
    let tap = |x: f32, y: f32| {
        let x = x.clamp(0.0, (image.width - 1) as f32);
        let y = y.clamp(0.0, (image.height - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = (
            (x0 + 1).min(image.width - 1),
            (y0 + 1).min(image.height - 1),
        );
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let mut sample = [0.0_f32; 4];
        for (x, y, weight) in [
            (x0, y0, (1.0 - fx) * (1.0 - fy)),
            (x1, y0, fx * (1.0 - fy)),
            (x0, y1, (1.0 - fx) * fy),
            (x1, y1, fx * fy),
        ] {
            let pixel = &image.pixels[(y * image.width + x) * 4..][..4];
            let alpha = f32::from(pixel[3]) * weight;
            for channel in 0..3 {
                sample[channel] += f32::from(pixel[channel]) * alpha;
            }
            sample[3] += alpha;
        }
        sample
    };
    let mut pixels = vec![0_u8; width * height * 4];
    for dy in 0..height {
        for dx in 0..width {
            let mut total = [0.0_f32; 4];
            for j in 0..taps {
                for i in 0..taps {
                    let x = left + (dx as f32 + (i as f32 + 0.5) / taps as f32) * step.0 - 0.5;
                    let y = top + (dy as f32 + (j as f32 + 0.5) / taps as f32) * step.1 - 0.5;
                    for (sum, value) in total.iter_mut().zip(tap(x, y)) {
                        *sum += value;
                    }
                }
            }
            if total[3] > 0.0 {
                let output = &mut pixels[(dy * width + dx) * 4..][..4];
                for channel in 0..3 {
                    output[channel] = (total[channel] / total[3]).round() as u8;
                }
                output[3] = (total[3] / (taps * taps) as f32).round() as u8;
            }
        }
    }
    PreparedArt {
        width,
        height,
        pixels,
    }
}

/// Settle the still onto the black screen and darken its edges, as a film
/// frame falls off toward its corners.
fn vignette(mut art: PreparedArt) -> PreparedArt {
    let (half_width, half_height) = (
        (art.width as f32 / 2.0).max(1.0),
        (art.height as f32 / 2.0).max(1.0),
    );
    for y in 0..art.height {
        for x in 0..art.width {
            let dx = (x as f32 + 0.5 - half_width) / half_width;
            let dy = (y as f32 + 0.5 - art.height as f32 / 2.0) / half_height;
            let reach = (dx.hypot(dy) / std::f32::consts::SQRT_2 - 0.55) / 0.45;
            let shade = 1.0 - 0.6 * reach.clamp(0.0, 1.0);
            let pixel = &mut art.pixels[(y * art.width + x) * 4..][..4];
            let cover = f32::from(pixel[3]) / 255.0 * shade;
            for channel in &mut pixel[..3] {
                *channel = (f32::from(*channel) * cover).round() as u8;
            }
            pixel[3] = 255;
        }
    }
    art
}

fn fit_within(image: &DecodedPng, frame: (usize, usize)) -> (usize, usize) {
    let scale = (frame.0 as f32 / image.width.max(1) as f32)
        .min(frame.1 as f32 / image.height.max(1) as f32);
    (
        ((image.width as f32 * scale) as usize).max(1),
        ((image.height as f32 * scale) as usize).max(1),
    )
}

/// Premultiplied-alpha bilinear sampling avoids dark fringes around feathers,
/// ink strokes, and cloth on the transparent cutouts.
fn resample(image: &DecodedPng, width: usize, height: usize) -> PreparedArt {
    PreparedArt {
        width,
        height,
        pixels: crate::raster::resample_rgba(
            image.width,
            image.height,
            &image.pixels,
            width,
            height,
        ),
    }
}

/// Recolor an illustration from its luminance so it belongs to the card's
/// palette, as print posters do with two inks.
fn duotone(mut art: PreparedArt, slide: &WrappedSlideData) -> PreparedArt {
    let palette = stage::palette(slide.theme);
    let (dark, light) = (palette.bg.0, palette.accent.0);
    for pixel in art.pixels.chunks_exact_mut(4) {
        let value =
            (0.3 * f32::from(pixel[0]) + 0.59 * f32::from(pixel[1]) + 0.11 * f32::from(pixel[2]))
                / 255.0;
        // Quantized steps keep the woodcut look and a small GIF palette.
        let level = ((value * 4.0).round() / 4.0).clamp(0.0, 1.0);
        for channel in 0..3 {
            pixel[channel] = (f32::from(dark[channel])
                + (f32::from(light[channel]) - f32::from(dark[channel])) * level * 0.85)
                as u8;
        }
    }
    art
}

/// Copy prepared art to `(left, top)`, keeping only `reveal` rows and columns and
/// rounding the visible corners to `radius`.
pub(super) fn draw(
    stage: &mut Stage<'_>,
    left: i32,
    top: i32,
    reveal: (i32, i32, i32, i32),
    radius: f32,
) {
    let Some(art) = stage.art.take() else {
        return;
    };
    paint(&mut stage.canvas, &art, left, top, reveal, radius);
    stage.art = Some(art);
}

#[inline]
fn blend_art_pixel(dst: &mut [u8], src: &[u8], alpha: u8) {
    if alpha == 0 {
        return;
    }
    if alpha == 0xff {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
        dst[3] = 0xff;
        return;
    }
    let a = u16::from(alpha);
    let inverse = 255_u16 - a;
    dst[0] = ((u16::from(src[0]) * a + u16::from(dst[0]) * inverse + 127) / 255) as u8;
    dst[1] = ((u16::from(src[1]) * a + u16::from(dst[1]) * inverse + 127) / 255) as u8;
    dst[2] = ((u16::from(src[2]) * a + u16::from(dst[2]) * inverse + 127) / 255) as u8;
    dst[3] = 0xff;
}

/// Copy prepared art onto the canvas inside `reveal`, rounding its corners.
pub(super) fn paint(
    canvas: &mut Canvas,
    art: &PreparedArt,
    left: i32,
    top: i32,
    reveal: (i32, i32, i32, i32),
    radius: f32,
) {
    let (reveal_left, reveal_top, reveal_right, reveal_bottom) = reveal;
    let (art_width, art_height) = (art.width as i32, art.height as i32);
    let y_start = reveal_top.max(top).max(0);
    let y_end = reveal_bottom.min(top + art_height).min(HEIGHT);
    let x_start = reveal_left.max(left).max(0);
    let x_end = reveal_right.min(left + art_width).min(WIDTH);
    if y_start >= y_end || x_start >= x_end {
        return;
    }
    let canvas_width = canvas.width;
    let art_row_width = art.width;
    let rounded = radius > 0.0;
    let (solid_x_start, solid_x_end, solid_y_start, solid_y_end) = if radius >= 0.5 {
        (
            (reveal_left as f32 + radius - 0.5)
                .ceil()
                .max(x_start as f32) as i32,
            (reveal_right as f32 - radius - 0.5)
                .floor()
                .min(x_end as f32) as i32,
            (reveal_top as f32 + radius - 0.5)
                .ceil()
                .max(y_start as f32) as i32,
            (reveal_bottom as f32 - radius - 0.5)
                .floor()
                .min(y_end as f32) as i32,
        )
    } else if rounded {
        (x_end, x_start, y_end, y_start)
    } else {
        (x_start, x_end, y_start, y_end)
    };
    let corner_pixel = |x: i32, y: i32, src: &[u8], dst: &mut [u8]| {
        let mut alpha = f32::from(src[3]) / 255.0;
        if alpha <= 0.0 {
            return;
        }
        let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
        let dx = (reveal_left as f32 + radius - fx)
            .max(fx - (reveal_right as f32 - radius))
            .max(0.0);
        let dy = (reveal_top as f32 + radius - fy)
            .max(fy - (reveal_bottom as f32 - radius))
            .max(0.0);
        alpha *= (radius - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
        let a = (255.0 * alpha.clamp(0.0, 1.0)).round() as u8;
        blend_art_pixel(dst, src, a);
    };
    for y in y_start..y_end {
        let row = (y - top) as usize;
        let dst_row_base = y as usize * canvas_width;
        let src_row_base = row * art_row_width;
        let in_solid_y = !rounded || (y >= solid_y_start && y < solid_y_end);
        if in_solid_y || solid_x_start >= solid_x_end {
            if in_solid_y {
                for x in x_start..x_end {
                    let src_off = (src_row_base + (x - left) as usize) * 4;
                    let dst_off = (dst_row_base + x as usize) * 4;
                    let src = &art.pixels[src_off..src_off + 4];
                    let dst = &mut canvas.pixels[dst_off..dst_off + 4];
                    blend_art_pixel(dst, src, src[3]);
                }
            } else {
                for x in x_start..x_end {
                    let src_off = (src_row_base + (x - left) as usize) * 4;
                    let dst_off = (dst_row_base + x as usize) * 4;
                    corner_pixel(
                        x,
                        y,
                        &art.pixels[src_off..src_off + 4],
                        &mut canvas.pixels[dst_off..dst_off + 4],
                    );
                }
            }
        } else {
            for x in x_start..solid_x_start {
                let src_off = (src_row_base + (x - left) as usize) * 4;
                let dst_off = (dst_row_base + x as usize) * 4;
                corner_pixel(
                    x,
                    y,
                    &art.pixels[src_off..src_off + 4],
                    &mut canvas.pixels[dst_off..dst_off + 4],
                );
            }
            for x in solid_x_start..solid_x_end {
                let src_off = (src_row_base + (x - left) as usize) * 4;
                let dst_off = (dst_row_base + x as usize) * 4;
                let src = &art.pixels[src_off..src_off + 4];
                let dst = &mut canvas.pixels[dst_off..dst_off + 4];
                blend_art_pixel(dst, src, src[3]);
            }
            for x in solid_x_end..x_end {
                let src_off = (src_row_base + (x - left) as usize) * 4;
                let dst_off = (dst_row_base + x as usize) * 4;
                corner_pixel(
                    x,
                    y,
                    &art.pixels[src_off..src_off + 4],
                    &mut canvas.pixels[dst_off..dst_off + 4],
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_art_preserves_background_and_adds_detailed_pixels() {
        let mut slide = WrappedSlideData::new("story_moment", "Wards");
        slide.artwork = WrappedArtwork::Ward;
        let mut stage = Stage::new(&slide);
        let base = Rgba::rgb(12, 34, 56);
        stage.canvas.clear(base);
        draw(&mut stage, 200, 200, (0, 0, WIDTH, HEIGHT), 0.0);
        assert_eq!(&stage.canvas.pixels[..4], base.0);
        // A narrow ink silhouette deliberately leaves most of its tile empty.
        assert!(
            stage
                .canvas
                .pixels
                .chunks_exact(4)
                .filter(|pixel| *pixel != base.0)
                .count()
                > 10_000
        );
        assert!(
            stage
                .canvas
                .pixels
                .chunks_exact(4)
                .all(|pixel| pixel[3] == 255)
        );
    }

    #[test]
    fn missing_or_malformed_player_art_is_fail_soft() {
        let mut slide = WrappedSlideData::new("story_pet", "Your pet");
        slide.layout = WrappedLayout::Spotlight;
        assert!(prepare(&slide).is_none());
        slide.art_png = Some(b"not png".to_vec());
        assert!(prepare(&slide).is_none());
        assert!(render_wrapped_slide(&slide).is_ok());
    }

    #[test]
    fn wide_game_scenes_keep_their_shape_inside_the_frame() {
        let image = DecodedPng {
            width: 512,
            height: 288,
            pixels: vec![255; 512 * 288 * 4],
        };
        assert_eq!(fit_within(&image, SPOTLIGHT_FRAME), (568, 320));
        let tall = DecodedPng {
            width: 100,
            height: 400,
            pixels: vec![255; 100 * 400 * 4],
        };
        assert_eq!(fit_within(&tall, SPOTLIGHT_FRAME), (80, 320));
    }
}
