use super::*;

#[test]
fn test_p4_ascension_scales_regular_boss_base_reward() {
    assert_eq!(boss_base_reward(25, 3), 15);
    assert_eq!(boss_base_reward(25, 4), 22);
    assert_eq!(boss_base_reward(275, 4), 97);
}
