//! Shared PNG encoder and decoder for the native image renderers.
//!
//! Every renderer keeps row-major 8-bit pixels; the encoder writes them as one
//! zlib-compressed `IDAT` (filter type None) with table-driven CRC-32s.

use std::io::{Read as _, Write as _};

use flate2::{Compression, Crc, read::ZlibDecoder, write::ZlibEncoder};

pub const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Encode `rgba` (`width * height` straight RGBA8 pixels) as a PNG.
#[must_use]
pub fn encode_rgba_png(width: usize, height: usize, rgba: &[u8]) -> Vec<u8> {
    encode(width, height, 6, 4, rgba)
}

/// Encode `rgb` (`width * height` RGB8 pixels) as an opaque PNG.
#[must_use]
pub fn encode_rgb_png(width: usize, height: usize, rgb: &[u8]) -> Vec<u8> {
    encode(width, height, 2, 3, rgb)
}

/// The PNG chunk CRC-32 of `bytes`.
#[must_use]
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc::new();
    crc.update(bytes);
    crc.sum()
}

fn encode(width: usize, height: usize, color_type: u8, channels: usize, pixels: &[u8]) -> Vec<u8> {
    let row_bytes = width * channels;
    debug_assert_eq!(pixels.len(), row_bytes * height, "PNG pixel buffer size");
    let mut filtered = Vec::with_capacity((row_bytes + 1) * height);
    if row_bytes > 0 {
        for row in pixels.chunks_exact(row_bytes) {
            filtered.push(0);
            filtered.extend_from_slice(row);
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder
        .write_all(&filtered)
        .expect("in-memory PNG compression cannot fail");
    let zlib = encoder
        .finish()
        .expect("in-memory PNG compression cannot fail");

    let mut png = Vec::with_capacity(PNG_SIGNATURE.len() + 25 + zlib.len() + 24);
    png.extend_from_slice(PNG_SIGNATURE);
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&(width as u32).to_be_bytes());
    header.extend_from_slice(&(height as u32).to_be_bytes());
    header.extend_from_slice(&[8, color_type, 0, 0, 0]);
    append_chunk(&mut png, b"IHDR", &header);
    append_chunk(&mut png, b"IDAT", &zlib);
    append_chunk(&mut png, b"IEND", &[]);
    png
}

fn append_chunk(output: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    output.extend_from_slice(&(data.len() as u32).to_be_bytes());
    output.extend_from_slice(kind);
    output.extend_from_slice(data);
    let mut crc = Crc::new();
    crc.update(kind);
    crc.update(data);
    output.extend_from_slice(&crc.sum().to_be_bytes());
}

/// An image decoded to 8-bit RGBA.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedPng {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

/// Decode a non-interlaced 8-bit PNG of at most `max_pixels`. `None` for
/// anything else, before its pixels are unpacked when it is too large.
#[must_use]
pub fn decode_png(bytes: &[u8], max_pixels: usize) -> Option<DecodedPng> {
    let mut chunks = bytes.strip_prefix(PNG_SIGNATURE)?;
    let mut header = [0; 13];
    let mut palette = Vec::new();
    let mut transparency = Vec::new();
    let mut compressed = Vec::new();
    while let Some((length, rest)) = chunks.split_first_chunk() {
        let length = usize::try_from(u32::from_be_bytes(*length)).ok()?;
        let (kind, rest) = rest.split_first_chunk::<4>()?;
        let (data, rest) = rest.split_at_checked(length)?;
        match kind {
            b"IHDR" => header = data.try_into().ok()?,
            b"PLTE" => palette.extend_from_slice(data),
            b"tRNS" => transparency.extend_from_slice(data),
            b"IDAT" => compressed.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        let (_crc, rest) = rest.split_at_checked(4)?;
        chunks = rest;
    }
    let side = |at: usize| {
        let bytes = [header[at], header[at + 1], header[at + 2], header[at + 3]];
        usize::try_from(u32::from_be_bytes(bytes)).ok()
    };
    let (width, height) = (side(0)?, side(4)?);
    let [bit_depth, color_type, compression, filtering, interlace] = header[8..] else {
        return None;
    };
    if width.checked_mul(height)? > max_pixels
        || width == 0
        || height == 0
        || (bit_depth, compression, filtering, interlace) != (8, 0, 0, 0)
    {
        return None;
    }
    let channels = match color_type {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    let row_bytes = width.checked_mul(channels)?;
    let expected = height.checked_mul(row_bytes.checked_add(1)?)?;
    let mut filtered = Vec::with_capacity(expected);
    ZlibDecoder::new(compressed.as_slice())
        .take(u64::try_from(expected).ok()?.saturating_add(1))
        .read_to_end(&mut filtered)
        .ok()?;
    if filtered.len() != expected {
        return None;
    }
    let mut pixels = Vec::with_capacity(width * height * 4);
    let mut above = vec![0; row_bytes];
    for line in filtered.chunks_exact_mut(row_bytes + 1) {
        let (filter, row) = line.split_first_mut()?;
        unfilter(*filter, row, &above, channels)?;
        for pixel in row.chunks_exact(channels) {
            pixels.extend_from_slice(&match *pixel {
                [index] if color_type == 3 => {
                    let index = usize::from(index);
                    let color = palette.get(index * 3..index * 3 + 3)?;
                    let alpha = transparency.get(index).copied().unwrap_or(u8::MAX);
                    [color[0], color[1], color[2], alpha]
                }
                [grey] => [grey, grey, grey, u8::MAX],
                [grey, alpha] => [grey, grey, grey, alpha],
                [red, green, blue] => [red, green, blue, u8::MAX],
                [red, green, blue, alpha] => [red, green, blue, alpha],
                _ => return None,
            });
        }
        above.copy_from_slice(row);
    }
    Some(DecodedPng {
        width,
        height,
        pixels,
    })
}

/// Undo one scanline's filter in place, given the finished line above it.
fn unfilter(filter: u8, row: &mut [u8], above: &[u8], channels: usize) -> Option<()> {
    for x in 0..row.len() {
        let up = above[x];
        let (left, up_left) = x
            .checked_sub(channels)
            .map_or((0, 0), |at| (row[at], above[at]));
        let predicted = match filter {
            0 => 0,
            1 => left,
            2 => up,
            3 => left.midpoint(up),
            4 => paeth(left, up, up_left),
            _ => return None,
        };
        row[x] = row[x].wrapping_add(predicted);
    }
    Some(())
}

/// The neighbour closest to `left + up - up_left`, as PNG filter 4 defines it.
fn paeth(left: u8, up: u8, up_left: u8) -> u8 {
    let prediction = i16::from(left) + i16::from(up) - i16::from(up_left);
    let distance = |neighbour: u8| (prediction - i16::from(neighbour)).abs();
    if distance(left) <= distance(up) && distance(left) <= distance(up_left) {
        left
    } else if distance(up) <= distance(up_left) {
        up
    } else {
        up_left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal decoder for the encoder's own output: checks every chunk CRC
    /// and returns the dimensions, colour type, and unfiltered pixels.
    fn decode(png: &[u8]) -> (u32, u32, u8, Vec<u8>) {
        assert!(png.starts_with(PNG_SIGNATURE));
        let mut cursor = PNG_SIGNATURE.len();
        let (mut width, mut height, mut color_type) = (0, 0, 0);
        let mut idat = Vec::new();
        while cursor < png.len() {
            let length = u32::from_be_bytes(png[cursor..cursor + 4].try_into().unwrap()) as usize;
            let kind = &png[cursor + 4..cursor + 8];
            let data = &png[cursor + 8..cursor + 8 + length];
            let expected = u32::from_be_bytes(
                png[cursor + 8 + length..cursor + 12 + length]
                    .try_into()
                    .unwrap(),
            );
            assert_eq!(crc32(&png[cursor + 4..cursor + 8 + length]), expected);
            match kind {
                b"IHDR" => {
                    width = u32::from_be_bytes(data[..4].try_into().unwrap());
                    height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                    color_type = data[9];
                }
                b"IDAT" => idat.extend_from_slice(data),
                _ => {}
            }
            cursor += length + 12;
        }
        let mut filtered = Vec::new();
        ZlibDecoder::new(idat.as_slice())
            .read_to_end(&mut filtered)
            .unwrap();
        let channels = if color_type == 6 { 4 } else { 3 };
        let row_bytes = width as usize * channels;
        let pixels = filtered
            .chunks_exact(row_bytes + 1)
            .flat_map(|row| {
                assert_eq!(row[0], 0, "filter type None");
                row[1..].to_vec()
            })
            .collect();
        (width, height, color_type, pixels)
    }

    #[test]
    fn rgba_round_trips_losslessly() {
        let (width, height) = (5, 3);
        let pixels: Vec<u8> = (0..width * height * 4)
            .map(|value| (value * 37) as u8)
            .collect();
        let png = encode_rgba_png(width, height, &pixels);
        assert_eq!(decode(&png), (5, 3, 6, pixels.clone()));
        assert_eq!(decode_png(&png, 15).unwrap().pixels, pixels);
    }

    #[test]
    fn rgb_round_trips_losslessly() {
        let pixels: Vec<u8> = (0..4 * 2 * 3).map(|value| (value * 11) as u8).collect();
        let png = encode_rgb_png(4, 2, &pixels);
        assert_eq!(decode(&png), (4, 2, 2, pixels));
    }

    #[test]
    fn flat_images_compress_far_below_raw_size() {
        let pixels = [24_u8, 26, 33, 255].repeat(700 * 400);
        let png = encode_rgba_png(700, 400, &pixels);
        assert!(
            png.len() < 100 * 1024,
            "flat 700x400 PNG is {} bytes",
            png.len()
        );
        assert_eq!(decode(&png).3, pixels);
    }

    /// A PNG with the given scanlines (each led by its filter byte).
    fn png(size: (u32, u32), color_type: u8, extra: &[(&[u8; 4], &[u8])], lines: &[u8]) -> Vec<u8> {
        let mut png = PNG_SIGNATURE.to_vec();
        let mut header = [size.0.to_be_bytes(), size.1.to_be_bytes()].concat();
        header.extend_from_slice(&[8, color_type, 0, 0, 0]);
        append_chunk(&mut png, b"IHDR", &header);
        for (kind, data) in extra {
            append_chunk(&mut png, kind, data);
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(lines).unwrap();
        append_chunk(&mut png, b"IDAT", &encoder.finish().unwrap());
        append_chunk(&mut png, b"IEND", &[]);
        png
    }

    #[test]
    fn decoding_undoes_every_scanline_filter() {
        // Five rows of two grey pixels, one row for each filter.
        let lines = [0, 10, 20, 1, 5, 5, 2, 1, 1, 3, 2, 3, 4, 1, 1];
        let decoded = decode_png(&png((2, 5), 0, &[], &lines), 10).unwrap();
        let grey: Vec<u8> = decoded.pixels.chunks_exact(4).map(|rgba| rgba[0]).collect();
        assert_eq!(grey, [10, 20, 5, 10, 6, 11, 5, 11, 6, 12]);
        assert!(
            decode_png(&png((1, 1), 0, &[], &[5, 0]), 1).is_none(),
            "unknown filter"
        );
    }

    #[test]
    fn decoding_expands_palettes_and_grey_to_rgba() {
        let palette: [(&[u8; 4], &[u8]); 2] = [(b"PLTE", &[1, 2, 3, 4, 5, 6]), (b"tRNS", &[7])];
        let decoded = decode_png(&png((2, 1), 3, &palette, &[0, 0, 1]), 2).unwrap();
        assert_eq!(decoded.pixels, [1, 2, 3, 7, 4, 5, 6, 255]);
        assert!(
            decode_png(&png((1, 1), 3, &palette, &[0, 2]), 1).is_none(),
            "missing color"
        );
        let decoded = decode_png(&png((1, 1), 4, &[], &[0, 9, 8]), 1).unwrap();
        assert_eq!(decoded.pixels, [9, 9, 9, 8]);
    }

    #[test]
    fn decoding_refuses_oversized_cut_short_and_foreign_input() {
        let image = encode_rgb_png(4, 2, &[7; 24]);
        assert!(decode_png(&image, 8).is_some());
        assert!(decode_png(&image, 7).is_none(), "over the pixel limit");
        for length in 0..image.len() - 12 {
            assert!(decode_png(&image[..length], 8).is_none(), "cut at {length}");
        }
        assert!(
            decode_png(&png((4, 2), 2, &[], &[0; 25]), 8).is_none(),
            "missing rows"
        );
        assert!(decode_png(b"\xff\xd8\xff not a png", 8).is_none());
    }

    #[test]
    fn crc32_matches_the_png_reference_value() {
        // CRC of the bare IEND chunk type, fixed by the PNG specification.
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
    }
}
