//! Discord message content limits and natural-boundary chunking.

use std::error::Error;
use std::fmt::{Display, Formatter};

pub const DISCORD_MESSAGE_MAX_CHARS: usize = 2_000;

/// Shown when no live or last-seen readable name exists for a player.
pub const UNKNOWN_PLAYER: &str = "Unknown player";

/// Names are text, never Discord mention markup or a serialized identifier.
/// Apply this at rendering boundaries too: historical stored names may contain
/// the ID/mention/`User <id>` fallbacks used by older versions of the bot.
#[must_use]
pub fn readable_player_name(name: &str) -> Option<&str> {
    let name = name.trim();
    let identifier = name.trim_start_matches('@').trim_start_matches('!');
    let identifier = identifier.strip_prefix("User ").unwrap_or(identifier);
    (!name.is_empty()
        && !name.contains("<@")
        && !identifier.chars().all(|character| character.is_numeric()))
    .then_some(name)
}

/// Map full-width forms to their ordinary characters.
#[must_use]
pub fn compatibility_fold(character: char) -> char {
    match character {
        '\u{3000}' => ' ',
        '\u{ff01}'..='\u{ff5e}' => {
            char::from_u32(u32::from(character) - 0xfee0).unwrap_or(character)
        }
        _ => character,
    }
}

/// Invisible formatting characters, which can hide or reorder text.
#[must_use]
pub fn is_unicode_format(character: char) -> bool {
    matches!(
        character,
        '\u{00ad}'
            | '\u{061c}'
            | '\u{06dd}'
            | '\u{070f}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{0600}'..='\u{0605}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08e2}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidMaxChars;

impl Display for InvalidMaxChars {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("max_chars must be positive")
    }
}

impl Error for InvalidMaxChars {}

/// Split Discord content on newlines, then spaces, then hard character limits.
///
/// Character counts use Unicode scalar values, matching Python's `len(str)` for
/// valid Unicode text instead of Rust's UTF-8 byte length.
pub fn chunk_discord_content(
    content: &str,
    max_chars: usize,
) -> Result<Vec<String>, InvalidMaxChars> {
    if max_chars == 0 {
        return Err(InvalidMaxChars);
    }

    let mut remaining = content.trim().to_owned();
    let mut chunks = Vec::new();

    while remaining.chars().count() > max_chars {
        // Python searches the half-open slice ending at `max_chars + 1`, so a
        // separator exactly on the limit is still a preferred boundary.
        let prefix: String = remaining.chars().take(max_chars + 1).collect();
        let newline = prefix.rfind('\n');
        let space = prefix.rfind(' ');
        let (split_at_chars, separator_chars) = if let Some(byte_index) = newline.filter(|i| *i > 0)
        {
            (remaining[..byte_index].chars().count(), 1)
        } else if let Some(byte_index) = space.filter(|i| *i > 0) {
            (remaining[..byte_index].chars().count(), 1)
        } else {
            (max_chars, 0)
        };

        let split_at_bytes = byte_index_at_char(&remaining, split_at_chars);
        chunks.push(remaining[..split_at_bytes].trim_end().to_owned());

        let rest_start_chars = split_at_chars + separator_chars;
        let rest_start_bytes = byte_index_at_char(&remaining, rest_start_chars);
        remaining = remaining[rest_start_bytes..].trim_start().to_owned();
    }

    if !remaining.is_empty() {
        chunks.push(remaining);
    }
    Ok(chunks)
}

/// Chunk with Discord's normal 2,000-character content limit.
pub fn chunk_default_discord_content(content: &str) -> Vec<String> {
    chunk_discord_content(content, DISCORD_MESSAGE_MAX_CHARS)
        .expect("the Discord content limit is positive")
}

fn byte_index_at_char(value: &str, char_index: usize) -> usize {
    value
        .char_indices()
        .nth(char_index)
        .map_or(value.len(), |(byte_index, _)| byte_index)
}

#[cfg(test)]
mod tests {
    use super::{DISCORD_MESSAGE_MAX_CHARS, chunk_default_discord_content};

    #[test]
    fn player_names_reject_legacy_identifiers_but_allow_unicode_and_digits_in_names() {
        for invalid in [
            "",
            "  ",
            "123456789",
            "@123456789",
            "<@123456789>",
            "<@!123456789>",
            "name <@123>",
            "User 123456789012345678",
        ] {
            assert_eq!(super::readable_player_name(invalid), None, "{invalid:?}");
        }
        for name in ["Player 2", "玩家", "🎮", "7up"] {
            assert_eq!(super::readable_player_name(name), Some(name));
        }
        assert_eq!(super::readable_player_name(" Name "), Some("Name"));
    }

    #[test]
    fn test_chunk_discord_content_prefers_newlines() {
        let first_line = "a".repeat(1_500);
        let second_line = "b".repeat(600);
        let chunks = chunk_default_discord_content(&format!("{first_line}\n{second_line}"));
        assert_eq!(chunks, vec![first_line, second_line]);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.chars().count() <= DISCORD_MESSAGE_MAX_CHARS)
        );
    }

    #[test]
    fn test_chunk_discord_content_hard_splits_oversized_line() {
        let content = "x".repeat(DISCORD_MESSAGE_MAX_CHARS * 2 + 1);
        let chunks = chunk_default_discord_content(&content);
        assert_eq!(
            chunks.iter().map(|chunk| chunk.len()).collect::<Vec<_>>(),
            vec![2_000, 2_000, 1]
        );
        assert_eq!(chunks.concat(), content);
    }
}
