use super::*;

#[test]
fn wheel_reset_timestamp_is_fixed_across_the_year() {
    // 2026-01-15 and 2026-07-15 are on opposite sides of US daylight saving.
    // Both reset at 12:00 UTC because the game clock is fixed UTC-8.
    for reset in [1_768_478_400, 1_784_116_800] {
        assert_eq!(wheel_window_start_at(reset), reset);
        assert_eq!(next_wheel_reset_at(reset - 1), reset);
        assert_eq!(next_wheel_reset_at(reset), reset + GAME_DAY_SECONDS);
    }
}

#[test]
fn test_wheel_expected_value_matches_config() {
    let policy = WheelEconomyPolicy::default();
    let wedges = wheel_catalog(WheelKind::Regular, policy);
    let actual = wheel_expected_value(WheelKind::Regular, &wedges, policy);
    let target = scale_minigame_jc_delta(policy.regular_target_ev, policy.minigame_scale) as f64;

    assert!((actual - target).abs() <= 1.0);
    assert!((-50.0..=5.0).contains(&actual));
    assert_eq!(
        wedges
            .iter()
            .filter_map(|wedge| match wedge.value {
                WheelValue::Numeric(value) if value < 0 => Some(value),
                _ => None,
            })
            .collect::<Vec<_>>(),
        vec![-595, -595]
    );
}

#[test]
fn test_bankrupt_wheel_ev_maintained() {
    let policy = WheelEconomyPolicy::default();
    let bankrupt = wheel_catalog(WheelKind::Bankrupt, policy);
    let actual = wheel_expected_value(WheelKind::Bankrupt, &bankrupt, policy);
    let target = scale_minigame_jc_delta(policy.bankrupt_target_ev, policy.minigame_scale) as f64;

    assert!((actual - target).abs() <= 1.0);
}

#[test]
fn regular_and_lose_turn_cooldowns_share_the_fixed_daily_reset() {
    let reset = 20 * GAME_DAY_SECONDS + 12 * 3_600;
    let now = reset + 23 * 3_600;

    let regular = cooldown_after_resolution(now, false, None, CooldownOutcome::Other);
    assert_eq!(regular.next_spin_at, reset + GAME_DAY_SECONDS);
    assert_eq!(regular.replacement_last_spin, None);
    assert!(regular.schedule_reminder);

    let lose_turn = cooldown_after_resolution(now, false, None, CooldownOutcome::LoseTurn);
    assert_eq!(
        lose_turn.next_spin_at,
        reset + WHEEL_LOSE_PENALTY_DAYS * GAME_DAY_SECONDS
    );
    assert_eq!(
        lose_turn.replacement_last_spin,
        Some(lose_turn.next_spin_at - 1)
    );
    assert!(wheel_spin_is_available(
        lose_turn.next_spin_at,
        lose_turn.replacement_last_spin
    ));
    assert!(!wheel_spin_is_available(
        lose_turn.next_spin_at - 1,
        lose_turn.replacement_last_spin
    ));
}

#[test]
fn test_wheel_negative_balance_uses_bankrupt_wheel() {
    assert_eq!(
        select_wheel_kind(1_099, -50, false, &[1_099]),
        WheelKind::Bankrupt
    );
}

#[test]
fn test_canonical_codes_preserve_dynamic_wedge_identity() {
    let bankrupt = WheelWedge {
        label: "-92".to_owned(),
        value: WheelValue::Numeric(-92),
        color: "#1a1a1a",
    };
    assert_eq!(
        canonical_outcome_code(&bankrupt, WheelValue::Numeric(-92), WheelKind::Regular),
        "BANKRUPT"
    );

    let overextended = WheelWedge {
        label: "-390".to_owned(),
        value: WheelValue::Numeric(-390),
        color: "#4a3000",
    };
    assert_eq!(
        canonical_outcome_code(&overextended, WheelValue::Numeric(-390), WheelKind::Golden,),
        "OVEREXTENDED"
    );

    let crown = WheelWedge {
        label: "200".to_owned(),
        value: WheelValue::Numeric(200),
        color: "#fffacd",
    };
    assert_eq!(
        canonical_outcome_code(&crown, WheelValue::Numeric(200), WheelKind::Golden),
        "CROWN"
    );
}

#[test]
fn test_wheels_in_rainbow_order() {
    for kind in [WheelKind::Regular, WheelKind::Bankrupt, WheelKind::Golden] {
        let wedges = wheel_catalog(kind, WheelEconomyPolicy::default());
        assert!(wedges.windows(2).all(|pair| {
            let left = hue_sort_key(pair[0].color);
            let right = hue_sort_key(pair[1].color);
            left.0.cmp(&right.0).then(left.1.total_cmp(&right.1)) != std::cmp::Ordering::Greater
        }));
    }

    let regular = wheel_catalog(WheelKind::Regular, WheelEconomyPolicy::default());
    let position = |color| {
        regular
            .iter()
            .position(|wedge| wedge.color == color)
            .unwrap()
    };
    assert!(position("#e74c3c") < position("#228b22"));
    assert!(position("#228b22") < position("#3498db"));
}

#[test]
fn wheel_resets_at_fixed_four_am_utc_minus_eight_boundary() {
    // Every fixed-PST 4 AM boundary is 12:00 UTC. A spin one second before
    // this boundary is available again one second later, not 24 hours later.
    let reset = 20 * GAME_DAY_SECONDS + 12 * 3_600;
    assert!(wheel_spin_is_available(reset, Some(reset - 1)));
    assert!(!wheel_spin_is_available(
        reset + GAME_DAY_SECONDS - 1,
        Some(reset)
    ));
    assert!(wheel_spin_is_available(
        reset + GAME_DAY_SECONDS,
        Some(reset)
    ));
    assert_eq!(next_wheel_reset_at(reset - 1), reset);
}

#[test]
fn test_dig_bonus_wheel_spin_preserves_regular_cooldown() {
    let now = 1_700_000_000;
    let concurrent_spin = now - 10;
    let cooldown =
        cooldown_after_resolution(now, true, Some(concurrent_spin), CooldownOutcome::Other);

    assert_eq!(
        select_wheel_kind(1_001, 50, true, &[1_001]),
        WheelKind::Regular
    );
    assert_eq!(cooldown.replacement_last_spin, None);
    assert!(!cooldown.schedule_reminder);
    assert_eq!(cooldown.next_spin_at, next_wheel_reset_at(concurrent_spin));
}

#[test]
fn test_dig_bonus_wheel_explosion_preserves_regular_cooldown() {
    let now = 1_700_000_000;
    let previous_spin = now - 300;
    let explosion = resolve_explosion(true, 50, 1.0, 1.0);
    let cooldown =
        cooldown_after_resolution(now, true, Some(previous_spin), CooldownOutcome::Other);

    assert_eq!(explosion.gross_reward, WHEEL_EXPLOSION_REWARD);
    assert_eq!(explosion.credited_reward, scale_positive_dig_jc(67));
    assert_eq!(explosion.log_result, 67);
    assert_eq!(explosion.wheel_kind, WheelKind::Regular);
    assert!(explosion.is_bonus);
    assert_eq!(cooldown.next_spin_at, next_wheel_reset_at(previous_spin));
    assert!(!cooldown.schedule_reminder);
}

#[test]
fn test_lose_turn_wedge_has_lose_outcome_code() {
    let wedge = WheelWedge {
        label: "0".to_owned(),
        value: WheelValue::Numeric(0),
        color: "#4a4a4a",
    };
    assert_eq!(
        canonical_outcome_code(&wedge, wedge.value, WheelKind::Regular),
        "LOSE"
    );
}
