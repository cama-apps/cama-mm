use super::*;

#[test]
fn test_streak_bonus_tiers() {
    for (streak, expected) in [
        (0, 0),
        (1, 0),
        (2, 0),
        (3, 1),
        (6, 1),
        (7, 3),
        (13, 3),
        (14, 6),
        (29, 6),
        (30, 10),
        (55, 10),
    ] {
        assert_eq!(dota_streak_bonus(streak), expected, "streak={streak}");
    }
}

#[test]
fn test_yesterday_of_basic() {
    assert_eq!(
        previous_game_date("2026-05-07").expect("valid date"),
        "2026-05-06"
    );
    assert_eq!(
        previous_game_date("2026-01-01").expect("valid date"),
        "2025-12-31"
    );
}
