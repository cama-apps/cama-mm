//! The RGBA image that charts and reports are drawn on.

use cama_domain::pixel_font;
use fontdue::Font;

use crate::font_assets::{DejaVuFace, dejavu_font};
use crate::png_codec::encode_rgba_png;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Rgba(pub [u8; 4]);

impl Rgba {
    pub const fn rgb(red: u8, green: u8, blue: u8) -> Self {
        Self([red, green, blue, 0xff])
    }

    pub(crate) const fn with_alpha(self, alpha: u8) -> Self {
        Self([self.0[0], self.0[1], self.0[2], alpha])
    }

    pub(crate) fn scaled_alpha(self, coverage: f32) -> Self {
        let alpha = (f32::from(self.0[3]) * coverage.clamp(0.0, 1.0)).round() as u8;
        self.with_alpha(alpha)
    }
}

/// Premultiplied-alpha bilinear resampling avoids dark fringes on transparent cutouts.
pub(crate) fn resample_rgba(
    src_width: usize,
    src_height: usize,
    src_pixels: &[u8],
    width: usize,
    height: usize,
) -> Vec<u8> {
    if src_width == 0 || src_height == 0 || width == 0 || height == 0 {
        return vec![0_u8; width * height * 4];
    }
    let mut pixels = vec![0_u8; width * height * 4];
    for dy in 0..height {
        let y = ((dy as f32 + 0.5) * src_height as f32 / height as f32 - 0.5)
            .clamp(0.0, (src_height - 1) as f32);
        let y0 = y.floor() as usize;
        let y1 = (y0 + 1).min(src_height - 1);
        let fy = y - y0 as f32;
        for dx in 0..width {
            let x = ((dx as f32 + 0.5) * src_width as f32 / width as f32 - 0.5)
                .clamp(0.0, (src_width - 1) as f32);
            let x0 = x.floor() as usize;
            let x1 = (x0 + 1).min(src_width - 1);
            let fx = x - x0 as f32;
            let mut alpha = 0.0;
            let mut rgb = [0.0; 3];
            for (sx, sy, weight) in [
                (x0, y0, (1.0 - fx) * (1.0 - fy)),
                (x1, y0, fx * (1.0 - fy)),
                (x0, y1, (1.0 - fx) * fy),
                (x1, y1, fx * fy),
            ] {
                let pixel = &src_pixels[(sy * src_width + sx) * 4..][..4];
                let a = f32::from(pixel[3]) * weight;
                alpha += a;
                for channel in 0..3 {
                    rgb[channel] += f32::from(pixel[channel]) * a;
                }
            }
            if alpha > 0.0 {
                let output = &mut pixels[(dy * width + dx) * 4..][..4];
                for channel in 0..3 {
                    output[channel] = (rgb[channel] / alpha).round() as u8;
                }
                output[3] = alpha.round() as u8;
            }
        }
    }
    pixels
}

/// A DejaVu face at a pixel size. Without the font files, text is drawn in
/// bitmap letters of about that size.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TextStyle {
    face: DejaVuFace,
    size: f32,
}

impl TextStyle {
    pub(crate) const fn regular(size: f32) -> Self {
        Self {
            face: DejaVuFace::Sans,
            size,
        }
    }

    pub(crate) const fn bold(size: f32) -> Self {
        Self {
            face: DejaVuFace::SansBold,
            size,
        }
    }

    pub(crate) fn width(self, text: &str) -> i32 {
        match dejavu_font(self.face) {
            Some(font) => text_width(font, text, self.size).ceil() as i32,
            None => pixel_font::text_width(text, self.bitmap_scale()),
        }
    }

    const fn bitmap_scale(self) -> i32 {
        if self.size < 16.0 { 1 } else { 2 }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Raster {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) pixels: Vec<u8>,
}

impl Raster {
    pub(crate) fn new(width: usize, height: usize, color: Rgba) -> Self {
        let count = width
            .checked_mul(height)
            .expect("raster pixel dimensions overflow usize");
        Self {
            width,
            height,
            pixels: color.0.repeat(count),
        }
    }

    /// Blend `color` over a pixel; points outside the image are ignored.
    pub(crate) fn set_pixel(&mut self, x: i32, y: i32, color: Rgba) {
        let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
            return;
        };
        if x >= self.width || y >= self.height {
            return;
        }
        let offset = (y * self.width + x) * 4;
        if color.0[3] == 0xff {
            self.pixels[offset..offset + 4].copy_from_slice(&color.0);
            return;
        }
        let alpha = u16::from(color.0[3]);
        let inverse = 255_u16 - alpha;
        for channel in 0..3 {
            let blended = (u16::from(color.0[channel]) * alpha
                + u16::from(self.pixels[offset + channel]) * inverse
                + 127)
                / 255;
            self.pixels[offset + channel] = u8::try_from(blended).unwrap_or(255);
        }
        self.pixels[offset + 3] = 0xff;
    }

    /// Fill up to, but not including, `right` and `bottom`.
    pub(crate) fn fill_rect(&mut self, left: i32, top: i32, right: i32, bottom: i32, color: Rgba) {
        for y in top.min(bottom)..top.max(bottom) {
            for x in left.min(right)..left.max(right) {
                self.set_pixel(x, y, color);
            }
        }
    }

    /// Outline a rectangle that includes `right` and `bottom`; extra `width`
    /// grows outwards.
    pub(crate) fn outline_rect(
        &mut self,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        color: Rgba,
        width: i32,
    ) {
        for offset in 0..width {
            self.line(
                (left - offset, top - offset),
                (right + offset, top - offset),
                color,
                1,
            );
            self.line((right + offset, top), (right + offset, bottom), color, 1);
            self.line((right, bottom + offset), (left, bottom + offset), color, 1);
            self.line((left - offset, bottom), (left - offset, top), color, 1);
        }
    }

    pub(crate) fn line(&mut self, start: (i32, i32), end: (i32, i32), color: Rgba, width: i32) {
        let radius = width.saturating_sub(1) / 2;
        let max_x = i64::try_from(self.width).unwrap_or(i64::MAX);
        let max_y = i64::try_from(self.height).unwrap_or(i64::MAX);
        let margin = i64::from(radius).saturating_add(1);
        let (x0_raw, y0_raw) = (i64::from(start.0), i64::from(start.1));
        let (x1_raw, y1_raw) = (i64::from(end.0), i64::from(end.1));
        if (x0_raw < -margin && x1_raw < -margin)
            || (x0_raw >= max_x + margin && x1_raw >= max_x + margin)
            || (y0_raw < -margin && y1_raw < -margin)
            || (y0_raw >= max_y + margin && y1_raw >= max_y + margin)
        {
            return;
        }
        let clamp_coord = |v: i64, limit: i64| {
            let bound = limit.saturating_add(margin);
            i32::try_from(v.clamp(-bound, bound)).unwrap_or(0)
        };
        let (mut x0, mut y0) = (clamp_coord(x0_raw, max_x), clamp_coord(y0_raw, max_y));
        let (x1, y1) = (clamp_coord(x1_raw, max_x), clamp_coord(y1_raw, max_y));
        let dx = i64::from(x1).saturating_sub(i64::from(x0)).abs();
        let step_x = if x0 < x1 { 1 } else { -1 };
        let dy = -i64::from(y1).saturating_sub(i64::from(y0)).abs();
        let step_y = if y0 < y1 { 1 } else { -1 };
        let mut error = dx + dy;
        let max_steps = dx.saturating_sub(dy).saturating_add(1);
        let mut steps = 0_i64;
        loop {
            for offset_y in -radius..=radius {
                for offset_x in -radius..=radius {
                    self.set_pixel(x0 + offset_x, y0 + offset_y, color);
                }
            }
            if (x0 == x1 && y0 == y1) || steps >= max_steps {
                break;
            }
            steps += 1;
            let twice_error = error.saturating_mul(2);
            if twice_error >= dy {
                error += dy;
                x0 = x0.saturating_add(step_x);
            }
            if twice_error <= dx {
                error += dx;
                y0 = y0.saturating_add(step_y);
            }
        }
    }

    pub(crate) fn circle(&mut self, center: (i32, i32), radius: i32, color: Rgba) {
        let squared = radius * radius;
        for y in -radius..=radius {
            for x in -radius..=radius {
                if x * x + y * y <= squared {
                    self.set_pixel(center.0 + x, center.1 + y, color);
                }
            }
        }
    }

    /// Draw `text` with its top-left corner at `x`, `y`.
    pub(crate) fn styled_text(
        &mut self,
        x: i32,
        y: i32,
        text: &str,
        color: Rgba,
        style: TextStyle,
    ) {
        let Some(font) = dejavu_font(style.face) else {
            return self.bitmap_text(x, y, text, color, style.bitmap_scale());
        };
        rasterize_text(font, text, style.size, (x as f32, y), |x, y, coverage| {
            let alpha = u16::from(coverage) * u16::from(color.0[3]) / 255;
            self.set_pixel(x, y, color.with_alpha(alpha as u8));
        });
    }

    /// Draw `text` in bitmap letters.
    pub(crate) fn bitmap_text(&mut self, x: i32, y: i32, text: &str, color: Rgba, scale: i32) {
        for (left, top) in pixel_font::cells(text, x, y, scale) {
            self.fill_rect(left, top, left + scale, top + scale, color);
        }
    }

    pub(crate) fn encode_png(&self) -> Vec<u8> {
        encode_rgba_png(self.width, self.height, &self.pixels)
    }
}

/// How far `text` reaches, with kerning.
pub(crate) fn text_width(font: &Font, text: &str, size: f32) -> f32 {
    let mut width = 0.0;
    let mut previous = None;
    for character in text.chars() {
        width += kerning(font, previous, character, size);
        width += font.metrics(character, size).advance_width;
        previous = Some(character);
    }
    width
}

/// Call `draw(x, y, coverage)` for every pixel that `text` touches when its
/// top-left corner is at `origin`.
pub(crate) fn rasterize_text(
    font: &Font,
    text: &str,
    size: f32,
    origin: (f32, i32),
    mut draw: impl FnMut(i32, i32, u8),
) {
    let ascent = font
        .horizontal_line_metrics(size)
        .map_or(size, |metrics| metrics.ascent);
    let baseline = (origin.1 as f32 + ascent).round() as i32;
    let mut pen_x = origin.0;
    let mut previous = None;
    for character in text.chars() {
        pen_x += kerning(font, previous, character, size);
        let (metrics, bitmap) = font.rasterize(character, size);
        let left = pen_x.round() as i32 + metrics.xmin;
        let top = baseline - metrics.ymin - metrics.height as i32;
        for (index, coverage) in bitmap.into_iter().enumerate() {
            if coverage > 0 {
                let (row, column) = (index / metrics.width, index % metrics.width);
                draw(left + column as i32, top + row as i32, coverage);
            }
        }
        pen_x += metrics.advance_width;
        previous = Some(character);
    }
}

fn kerning(font: &Font, previous: Option<char>, character: char, size: f32) -> f32 {
    previous
        .and_then(|previous| font.horizontal_kern(previous, character, size))
        .unwrap_or_default()
}
