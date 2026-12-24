//! Disk-backed cache for the images attached to classic Dota trivia questions.
//!
//! The path mapping, ten-second HTTP timeout, eager warm, and remote-image
//! fallback mirror `services/trivia_image_cache.py`. Callers perform these
//! blocking operations on a worker thread.
//!
//! Only PNG bodies that decode and complete JPEG bodies are cached, none
//! larger than `MAX_CACHED_IMAGE_BYTES`, and hero renders are shrunk to
//! `MAX_RENDER_SIDE` first. They land through a temporary file and a rename,
//! so a reader never sees a partial image. A cached file that is unreadable
//! or not a complete image counts as a miss and is downloaded again.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use reqwest::blocking::Client;
use thiserror::Error;

use crate::pet_assets::decode_png_raster;
use crate::png_codec::{PNG_SIGNATURE, encode_rgba_png};
use crate::trivia_questions::TriviaCatalog;

pub const STEAM_IMAGE_CACHE_ROOT_ENV: &str = "STEAM_IMAGE_CACHE_ROOT";
pub const DEFAULT_STEAM_IMAGE_CACHE_ROOT: &str = ".cache";

/// Resolve the shared root for Steam-hosted static images. Deployments can
/// point this at a durable volume while local runs retain the historical
/// `.cache` location.
#[must_use]
pub fn steam_image_cache_root_from(value: Option<OsString>) -> PathBuf {
    value
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_STEAM_IMAGE_CACHE_ROOT))
}

#[must_use]
pub fn production_steam_image_cache_root() -> PathBuf {
    steam_image_cache_root_from(std::env::var_os(STEAM_IMAGE_CACHE_ROOT_ENV))
}

#[must_use]
pub fn production_trivia_cache_path() -> PathBuf {
    production_steam_image_cache_root().join("trivia")
}

/// The largest image the cache stores, and the largest cached file a reader
/// accepts. A hero render is about 1 MB.
pub const MAX_CACHED_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// The longest side a cached hero render keeps. Steam serves them at 1440 px.
pub const MAX_RENDER_SIDE: usize = 900;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedTriviaImage {
    pub filename: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TriviaCacheWarmReport {
    pub newly_cached: usize,
    pub total_urls: usize,
}

#[derive(Debug, Error)]
pub enum TriviaImageCacheError {
    #[error("could not construct trivia image HTTP client: {0}")]
    Client(#[source] reqwest::Error),
    #[error("trivia image cache lock was poisoned")]
    Lock,
    #[error("trivia image URL {url:?} could not be downloaded: {source}")]
    Download {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("trivia image URL {url:?} did not return a complete PNG or JPEG")]
    InvalidImage { url: String },
    #[error("trivia image URL {url:?} body could not be read: {source}")]
    Read {
        url: String,
        #[source]
        source: std::io::Error,
    },
    #[error("trivia image URL {url:?} returned more than {limit} bytes")]
    TooLarge { url: String, limit: usize },
    #[error("trivia image cache I/O failed at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// A process-wide cache instance. The mutex closes the same-file race between
/// READY warming and an action-time fallback download.
#[derive(Debug)]
pub struct TriviaImageCache {
    root: PathBuf,
    writes: Mutex<()>,
}

impl TriviaImageCache {
    pub fn production() -> Result<Self, TriviaImageCacheError> {
        Self::new(production_trivia_cache_path())
    }

    pub fn new(root: impl AsRef<Path>) -> Result<Self, TriviaImageCacheError> {
        Ok(Self {
            root: root.as_ref().to_path_buf(),
            writes: Mutex::new(()),
        })
    }

    #[must_use]
    pub fn path_for_url(&self, url: &str) -> PathBuf {
        let path = url
            .split_once("://")
            .map_or(url, |(_, remainder)| remainder)
            .split_once('/')
            .map_or("", |(_, path)| path)
            .split(['?', '#'])
            .next()
            .unwrap_or_default();
        let parts = path.split('/').collect::<Vec<_>>();
        if let Some(index) = parts.iter().position(|part| *part == "dota_react") {
            let relative = parts[index + 1..]
                .iter()
                .filter(|part| !part.is_empty() && **part != "." && **part != "..")
                .collect::<PathBuf>();
            if relative.file_name().is_some() {
                return self.root.join(relative);
            }
        }

        let hash = md5_hex(url.as_bytes());
        let extension = Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .filter(|extension| !extension.is_empty())
            .map_or_else(|| ".png".to_owned(), |extension| format!(".{extension}"));
        self.root.join("other").join(format!("{hash}{extension}"))
    }

    /// Return an attachment, downloading once when the warm has not populated
    /// this URL yet. A caller may deliberately swallow an error and retain the
    /// question's remote thumbnail URL, matching Python.
    pub fn get_or_download(&self, url: &str) -> Result<CachedTriviaImage, TriviaImageCacheError> {
        let path = self.path_for_url(url);
        let bytes = match read_cached_image(&path) {
            Some(bytes) => bytes,
            None => self.ensure_cached(url, &path, &http_client()?)?,
        };
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("trivia.png")
            .to_owned();
        Ok(CachedTriviaImage { filename, bytes })
    }

    pub fn warm_catalog(
        &self,
        catalog: &TriviaCatalog,
    ) -> Result<TriviaCacheWarmReport, TriviaImageCacheError> {
        let urls = catalog
            .heroes
            .iter()
            .filter_map(|hero| hero.image_url.as_deref())
            .chain(
                catalog
                    .abilities
                    .iter()
                    .filter_map(|ability| ability.icon_url.as_deref()),
            )
            .chain(
                catalog
                    .items
                    .iter()
                    .filter_map(|item| item.icon_url.as_deref()),
            )
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        self.warm_urls(urls)
    }

    /// Download every URL that is not cached yet. Failures are skipped.
    pub fn warm_urls(
        &self,
        urls: BTreeSet<String>,
    ) -> Result<TriviaCacheWarmReport, TriviaImageCacheError> {
        let mut newly_cached = 0;
        let client = http_client()?;
        for url in &urls {
            let path = self.path_for_url(url);
            if read_cached_image(&path).is_none() && self.ensure_cached(url, &path, &client).is_ok()
            {
                newly_cached += 1;
            }
        }
        Ok(TriviaCacheWarmReport {
            newly_cached,
            total_urls: urls.len(),
        })
    }

    /// Download `url` into `path` unless another caller cached a complete
    /// image there first, and return the cached bytes.
    fn ensure_cached(
        &self,
        url: &str,
        path: &Path,
        client: &Client,
    ) -> Result<Vec<u8>, TriviaImageCacheError> {
        if let Some(bytes) = read_cached_image(path) {
            return Ok(bytes);
        }
        let Some(bytes) = cacheable(url, download_capped(client, url)?) else {
            return Err(TriviaImageCacheError::InvalidImage {
                url: url.to_owned(),
            });
        };
        let _write = self
            .writes
            .lock()
            .map_err(|_| TriviaImageCacheError::Lock)?;
        if let Some(existing) = read_cached_image(path) {
            return Ok(existing);
        }
        let io_error = |path: &Path| {
            let path = path.to_path_buf();
            move |source| TriviaImageCacheError::Io { path, source }
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_error(parent))?;
        }
        let mut partial = path.as_os_str().to_owned();
        partial.push(".partial");
        let partial = PathBuf::from(partial);
        fs::write(&partial, &bytes).map_err(io_error(&partial))?;
        if let Err(source) = fs::rename(&partial, path) {
            let _ = fs::remove_file(&partial);
            return Err(TriviaImageCacheError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
        Ok(bytes)
    }
}

/// What the cache stores for `url`'s downloaded `bytes`: a complete JPEG as
/// served, or a PNG that decodes, a hero render shrunk to `MAX_RENDER_SIDE`
/// on its long side with its alpha kept. `None` for anything else, so a
/// corrupt image is never cached.
fn cacheable(url: &str, bytes: Vec<u8>) -> Option<Vec<u8>> {
    if !is_complete_image(&bytes) {
        return None;
    }
    if !bytes.starts_with(PNG_SIGNATURE) {
        // There is no JPEG decoder here; its framing is the check.
        return Some(bytes);
    }
    let image = decode_png_raster(&bytes)?;
    let longest = image.width.max(image.height);
    if !url.contains("/dota_react/heroes/renders/") || longest <= MAX_RENDER_SIDE {
        return Some(bytes);
    }
    let scaled = |side: usize| ((side * MAX_RENDER_SIDE + longest / 2) / longest).max(1);
    let (width, height) = (scaled(image.width), scaled(image.height));
    let shrunk = image.resized_lanczos(width, height);
    let encoded = encode_rgba_png(width, height, &shrunk.pixels);
    (encoded.len() <= MAX_CACHED_IMAGE_BYTES).then_some(encoded)
}

/// The body at `url`, refused once it passes `MAX_CACHED_IMAGE_BYTES`, so
/// the cache never stores a file its readers would drop.
fn download_capped(client: &Client, url: &str) -> Result<Vec<u8>, TriviaImageCacheError> {
    let too_large = || TriviaImageCacheError::TooLarge {
        url: url.to_owned(),
        limit: MAX_CACHED_IMAGE_BYTES,
    };
    let response = client
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|source| TriviaImageCacheError::Download {
            url: url.to_owned(),
            source,
        })?;
    if response
        .content_length()
        .is_some_and(|length| length > MAX_CACHED_IMAGE_BYTES as u64)
    {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_CACHED_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| TriviaImageCacheError::Read {
            url: url.to_owned(),
            source,
        })?;
    if bytes.len() > MAX_CACHED_IMAGE_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

/// The cached bytes at `path`, or `None` when the file is missing,
/// unreadable, larger than `MAX_CACHED_IMAGE_BYTES`, or not a complete image.
fn read_cached_image(path: &Path) -> Option<Vec<u8>> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.len() > MAX_CACHED_IMAGE_BYTES as u64 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    (bytes.len() <= MAX_CACHED_IMAGE_BYTES && is_complete_image(&bytes)).then_some(bytes)
}

/// Whether `bytes` holds a whole PNG (signature through the `IEND` chunk) or
/// JPEG (start-of-image through end-of-image marker). Checking both ends
/// rejects error pages served with a 200 and files cut short mid-write.
fn is_complete_image(bytes: &[u8]) -> bool {
    // The `IEND` chunk type followed by its fixed CRC-32.
    const PNG_END: &[u8] = &[b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82];
    let png = bytes.starts_with(PNG_SIGNATURE)
        && bytes.len() >= PNG_SIGNATURE.len() + 12
        && bytes.ends_with(PNG_END);
    let jpeg = bytes.len() >= 4
        && bytes.starts_with(&[0xff, 0xd8, 0xff])
        && bytes.ends_with(&[0xff, 0xd9]);
    png || jpeg
}

fn http_client() -> Result<Client, TriviaImageCacheError> {
    Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(TriviaImageCacheError::Client)
}

/// Python uses MD5 solely as a deterministic filename for non-Steam URLs.
/// Keeping a tiny implementation here avoids broadening the runtime dependency
/// surface for a non-cryptographic cache key.
fn md5_hex(input: &[u8]) -> String {
    const SHIFTS: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const CONSTANTS: [u32; 64] = [
        0xd76a_a478,
        0xe8c7_b756,
        0x2420_70db,
        0xc1bd_ceee,
        0xf57c_0faf,
        0x4787_c62a,
        0xa830_4613,
        0xfd46_9501,
        0x6980_98d8,
        0x8b44_f7af,
        0xffff_5bb1,
        0x895c_d7be,
        0x6b90_1122,
        0xfd98_7193,
        0xa679_438e,
        0x49b4_0821,
        0xf61e_2562,
        0xc040_b340,
        0x265e_5a51,
        0xe9b6_c7aa,
        0xd62f_105d,
        0x0244_1453,
        0xd8a1_e681,
        0xe7d3_fbc8,
        0x21e1_cde6,
        0xc337_07d6,
        0xf4d5_0d87,
        0x455a_14ed,
        0xa9e3_e905,
        0xfcef_a3f8,
        0x676f_02d9,
        0x8d2a_4c8a,
        0xfffa_3942,
        0x8771_f681,
        0x6d9d_6122,
        0xfde5_380c,
        0xa4be_ea44,
        0x4bde_cfa9,
        0xf6bb_4b60,
        0xbebf_bc70,
        0x289b_7ec6,
        0xeaa1_27fa,
        0xd4ef_3085,
        0x0488_1d05,
        0xd9d4_d039,
        0xe6db_99e5,
        0x1fa2_7cf8,
        0xc4ac_5665,
        0xf429_2244,
        0x432a_ff97,
        0xab94_23a7,
        0xfc93_a039,
        0x655b_59c3,
        0x8f0c_cc92,
        0xffef_f47d,
        0x8584_5dd1,
        0x6fa8_7e4f,
        0xfe2c_e6e0,
        0xa301_4314,
        0x4e08_11a1,
        0xf753_7e82,
        0xbd3a_f235,
        0x2ad7_d2bb,
        0xeb86_d391,
    ];

    let bit_length = (input.len() as u64).wrapping_mul(8);
    let mut message = input.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_length.to_le_bytes());

    let mut digest = [0x6745_2301_u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for chunk in message.chunks_exact(64) {
        let mut words = [0_u32; 16];
        for (word, bytes) in words.iter_mut().zip(chunk.chunks_exact(4)) {
            *word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }
        let [mut a, mut b, mut c, mut d] = digest;
        for index in 0..64 {
            let (function, word_index) = match index {
                0..=15 => ((b & c) | (!b & d), index),
                16..=31 => ((d & b) | (!d & c), (5 * index + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * index + 5) % 16),
                _ => (c ^ (b | !d), (7 * index) % 16),
            };
            let rotated = a
                .wrapping_add(function)
                .wrapping_add(CONSTANTS[index])
                .wrapping_add(words[word_index])
                .rotate_left(SHIFTS[index]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(rotated);
        }
        digest[0] = digest[0].wrapping_add(a);
        digest[1] = digest[1].wrapping_add(b);
        digest[2] = digest[2].wrapping_add(c);
        digest[3] = digest[3].wrapping_add(d);
    }

    let bytes = digest.into_iter().flat_map(u32::to_le_bytes);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    bytes
        .flat_map(|byte| {
            [
                char::from(HEX[usize::from(byte >> 4)]),
                char::from(HEX[usize::from(byte & 0x0f)]),
            ]
        })
        .collect()
}

#[cfg(test)]
#[path = "trivia_image_cache/tests.rs"]
mod tests;
