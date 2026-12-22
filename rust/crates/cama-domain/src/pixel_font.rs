//! The 5×7 bitmap letters used on generated images.

/// Columns from one character to the next, including the gap.
pub const ADVANCE: i32 = 6;

/// The rows of a character, top first; bit 4 is the left column. Letters have
/// one case, and a character without a shape is a question mark.
#[must_use]
pub fn glyph(character: char) -> [u8; 7] {
    match character.to_ascii_uppercase() {
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [31, 4, 4, 4, 4, 4, 31],
        'J' => [7, 2, 2, 2, 18, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 25, 21, 19, 17, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 21, 10],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 10, 4, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [30, 1, 1, 14, 1, 1, 30],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 16, 30, 1, 1, 30],
        '6' => [14, 16, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 1, 14],
        '-' => [0, 0, 0, 31, 0, 0, 0],
        '+' => [0, 4, 4, 31, 4, 4, 0],
        '.' => [0, 0, 0, 0, 0, 12, 12],
        ',' => [0, 0, 0, 0, 4, 4, 8],
        ':' => [0, 12, 12, 0, 12, 12, 0],
        '|' => [4, 4, 4, 4, 4, 4, 4],
        '%' => [25, 25, 2, 4, 8, 19, 19],
        '/' => [1, 2, 2, 4, 8, 8, 16],
        '(' => [2, 4, 8, 8, 8, 4, 2],
        ')' => [8, 4, 2, 2, 2, 4, 8],
        '#' => [10, 31, 10, 10, 31, 10, 0],
        '\'' => [4, 4, 2, 0, 0, 0, 0],
        '·' => [0, 0, 0, 4, 0, 0, 0],
        'μ' => [0, 0, 17, 17, 17, 27, 21],
        'σ' => [0, 0, 14, 17, 17, 17, 14],
        '—' => [0, 0, 0, 31, 0, 0, 0],
        '=' => [0, 0, 31, 0, 31, 0, 0],
        '<' => [2, 4, 8, 16, 8, 4, 2],
        '>' => [8, 4, 2, 1, 2, 4, 8],
        '\\' => [16, 8, 8, 4, 2, 2, 1],
        '_' => [0, 0, 0, 0, 0, 0, 31],
        '!' => [4, 4, 4, 4, 4, 0, 4],
        '$' => [4, 15, 20, 14, 5, 30, 4],
        '@' => [14, 17, 23, 21, 23, 16, 15],
        '~' => [0, 0, 9, 22, 0, 0, 0],
        ' ' => [0; 7],
        _ => [14, 17, 1, 2, 4, 0, 4],
    }
}

/// The width of `text`, without the gap after its last character.
#[must_use]
pub fn text_width(text: &str, scale: i32) -> i32 {
    let characters = i32::try_from(text.chars().count()).unwrap_or(i32::MAX);
    characters
        .saturating_mul(ADVANCE * scale)
        .saturating_sub(scale)
        .max(0)
}

/// The top-left corner of every filled cell of `text`, each `scale` pixels
/// wide and high, with the first character's corner at `x`, `y`.
pub fn cells(text: &str, x: i32, y: i32, scale: i32) -> impl Iterator<Item = (i32, i32)> + '_ {
    (0..).zip(text.chars()).flat_map(move |(index, character)| {
        (0..).zip(glyph(character)).flat_map(move |(row, bits)| {
            (0..5)
                .filter(move |column| bits & (0b1_0000 >> column) != 0)
                .map(move |column| (x + (index * ADVANCE + column) * scale, y + row * scale))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_place_each_filled_square() {
        assert_eq!(
            cells(".-", 10, 20, 2).collect::<Vec<_>>(),
            [
                (12, 30),
                (14, 30),
                (12, 32),
                (14, 32),
                (22, 26),
                (24, 26),
                (26, 26),
                (28, 26),
                (30, 26),
            ]
        );
    }

    #[test]
    fn letters_have_one_case_and_unknown_characters_a_question_mark() {
        for character in "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+-=<>/\\:.,%_|()#!$@~'·μσ—".chars()
        {
            assert_ne!(glyph(character), glyph('?'), "missing {character:?}");
        }
        assert_eq!(glyph('a'), glyph('A'));
        assert_eq!(glyph('λ'), glyph('?'));
        assert_ne!(glyph('λ'), glyph(' '));
    }

    #[test]
    fn text_width_excludes_the_last_gap() {
        assert_eq!(text_width("AB", 3), 33);
        assert_eq!(text_width("", 3), 0);
    }
}
