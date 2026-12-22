use super::*;

fn template(name: &str) -> EventTemplate {
    EVENT_CATALOG
        .into_iter()
        .find(|template| template.name == name)
        .expect("catalog event")
}

fn instant(text: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(text)
        .expect("valid RFC 3339 instant")
        .timestamp()
}

#[test]
fn every_event_has_an_ability_icon() {
    for template in EVENT_CATALOG {
        assert!(!template.ability_icon_slug.is_empty(), "{}", template.name);
        assert!(template.ability_icon_url().ends_with(".png"));
    }
}

#[test]
fn every_direction_has_events_to_pick_from() {
    for direction in [
        EventDirection::Deflationary,
        EventDirection::Neutral,
        EventDirection::Boon,
    ] {
        assert!(
            EVENT_CATALOG
                .iter()
                .any(|template| template.direction == direction),
            "{direction:?}"
        );
    }
}

#[test]
fn only_nonfinite_annual_targets_fall_back_to_the_default() {
    let default = EconomyEventConfig::default().normal_annual_rate;
    for (rate, expected) in [
        (f64::NAN, default),
        (f64::INFINITY, default),
        (f64::NEG_INFINITY, default),
        (-1.0, -0.99),
        (f64::MAX, f64::MAX),
    ] {
        let config = EconomyEventConfig {
            normal_annual_rate: rate,
            ..EconomyEventConfig::default()
        };
        assert_eq!(config.normalized().normal_annual_rate, expected);
    }
}

#[test]
fn daily_correction_handles_weekly_changes_beyond_i64() {
    // A large but representable daily correction follows a stock decline.
    assert_eq!(
        daily_target_correction(1 << 62, 2.0, -(1 << 61), 4.0),
        5 << 59
    );
    assert_eq!(
        daily_target_correction(i64::MAX, f64::MAX, -1, 7.0),
        i64::MAX
    );
}

#[test]
fn weekly_deviation_selects_direction_and_severity() {
    use EventDirection::{Boon, Deflationary, Neutral};
    for (deviation, expected) in [
        (-0.800_001, (Boon, 5)),
        (-0.80, (Boon, 4)),
        (-0.40, (Boon, 3)),
        (-0.20, (Boon, 2)),
        (-0.10, (Boon, 1)),
        (-0.05, (Neutral, 1)),
        (0.0, (Neutral, 1)),
        (0.05, (Neutral, 1)),
        (0.050_001, (Deflationary, 1)),
        (0.10, (Deflationary, 1)),
        (0.100_001, (Deflationary, 2)),
        (0.20, (Deflationary, 2)),
        (0.200_001, (Deflationary, 3)),
        (0.40, (Deflationary, 3)),
        (0.400_001, (Deflationary, 4)),
        (0.80, (Deflationary, 4)),
        (0.800_001, (Deflationary, 5)),
    ] {
        assert_eq!(
            band_for_weekly_deviation(deviation),
            expected,
            "{deviation}"
        );
    }
}

#[test]
fn severity_scales_effects_and_severe_deflation_stops_reserve_voting() {
    let config = EconomyEventConfig::default();
    for (severity, reward_multiplier, reserve_voting_disabled) in [
        (1, 0.925, false),
        (2, 0.85, false),
        (3, 0.775, true),
        (4, 0.6625, true),
        (5, 0.55, true),
    ] {
        let effects = config.effects_for(template("Doom"), severity, &BalanceSheet::default());
        assert_eq!(effects.reward_multiplier, reward_multiplier, "{severity}");
        assert_eq!(
            effects.reserve_voting_disabled, reserve_voting_disabled,
            "{severity}"
        );
    }
}

#[test]
fn moving_coins_between_wallets_and_reserve_is_not_a_supply_effect() {
    let effects = EventEffects {
        reserve_release_jc: 250,
        wallet_burn_rate: 0.02,
        ..EventEffects::default()
    };
    assert_eq!(estimate_effect(&effects, &SurfaceVolumes::default()), 0);
}

#[test]
fn announcement_reports_the_prediction_terms_in_force() {
    let effects = EventEffects {
        prediction_payout_multiplier: 0.99,
        prediction_spread_ticks_delta: 2,
        ..EventEffects::default()
    };
    let announcement = announcement_text(template("Ravage"), 2, &effects, -100, 100);
    assert!(announcement.contains("resolution **-1.0%**"));
    assert!(announcement.contains("spread **+2 ticks**"));
    assert!(announcement.contains("Observed 7-day stock movement: **+100 JC/day**."));
    assert!(announcement.contains("Today's target correction: **-100 JC**."));
    assert!(!announcement.contains("depth"));
    assert!(!announcement.to_ascii_lowercase().contains("forecast"));
}

#[test]
fn pacific_wall_clock_hours_resolve_across_dst_transitions() {
    for (date, hour, expected) in [
        // Spring forward: the skipped 02:00 reads as 03:00 PDT.
        ("2026-03-08", 1, "2026-03-08T09:00:00Z"),
        ("2026-03-08", 2, "2026-03-08T10:00:00Z"),
        ("2026-03-08", 3, "2026-03-08T10:00:00Z"),
        // Fall back: the repeated 01:00 is its first, PDT occurrence.
        ("2026-11-01", 1, "2026-11-01T08:00:00Z"),
        ("2026-11-01", 2, "2026-11-01T10:00:00Z"),
    ] {
        assert_eq!(
            pacific_timestamp(parse_event_date(date).unwrap(), hour).unwrap(),
            instant(expected),
            "{date} {hour}:00"
        );
    }
    for (at, expected) in [
        ("2026-03-08T09:59:00Z", "2026-03-08T01:59"),
        ("2026-03-08T10:00:00Z", "2026-03-08T03:00"),
        ("2026-11-01T08:59:00Z", "2026-11-01T01:59"),
        ("2026-11-01T09:00:00Z", "2026-11-01T01:00"),
    ] {
        let local = pacific_local(instant(at)).unwrap();
        assert_eq!(local.format("%Y-%m-%dT%H:%M").to_string(), expected);
    }
}

#[test]
fn event_days_run_between_local_triggers_across_dst() {
    let config = EconomyEventConfig::default();
    for (date, hours) in [("2026-03-07", 23), ("2026-07-18", 24), ("2026-10-31", 25)] {
        let (starts_at, ends_at) = config.event_window(date).unwrap();
        assert_eq!(ends_at - starts_at, hours * 3_600, "{date}");
        for boundary in [starts_at, ends_at] {
            assert_eq!(pacific_local(boundary).unwrap().hour(), 10, "{date}");
        }
        for inside in [starts_at, ends_at - 1] {
            assert_eq!(config.event_date_for_timestamp(inside).unwrap(), date);
        }
        assert!(config.is_before_daily_trigger(starts_at - 1).unwrap());
        assert!(!config.is_before_daily_trigger(starts_at).unwrap());
        assert_eq!(config.seconds_until_next_trigger(starts_at - 1), Ok(1));
        assert_eq!(
            config.seconds_until_next_trigger(starts_at),
            Ok(hours * 3_600)
        );
    }
}

#[test]
fn shortlist_index_matches_python_seeded_choice() {
    // Pinned against CPython:
    //   seed = int.from_bytes(sha256(f"{guild}:{date}".encode()).digest()[:8], "big")
    //   random.Random(seed).choice(range(n))
    for (guild_id, date, upper, expected) in [
        (1_234_567_890_123_456_789, "2026-08-01", 3, 2),
        (1_234_567_890_123_456_789, "2026-08-03", 3, 2),
        (0, "2026-01-01", 3, 1),
        (987_654_321, "2026-12-31", 2, 1),
        (42, "2026-06-15", 1, 0),
    ] {
        assert_eq!(
            shortlist_index(guild_id, date, upper),
            expected,
            "guild {guild_id} date {date} upper {upper}"
        );
    }
}
