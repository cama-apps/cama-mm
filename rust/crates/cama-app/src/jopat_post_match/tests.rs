use std::collections::BTreeSet;

use super::*;

fn selected_protocols(context: &JopatPostMatchContext) -> BTreeSet<JopatProtocol> {
    (0..30)
        .map(|seed| {
            let mut choice = SeededJopatChoice::new(seed);
            choose_protocol(context, &mut choice)
        })
        .collect()
}

fn render_with_seed(protocol: JopatProtocol, context: &JopatPostMatchContext, seed: u64) -> String {
    let mut choice = SeededJopatChoice::new(seed);
    render_fallback(protocol, context, &mut choice)
}

#[test]
fn test_choose_protocol_uses_contextual_candidate_pool_rating_ascension() {
    let context = JopatPostMatchContext {
        rating_change: Some(18.0.into()),
        ..JopatPostMatchContext::default()
    };
    assert_eq!(
        selected_protocols(&context),
        BTreeSet::from([JopatProtocol::ClientAscension])
    );
}

#[test]
fn test_choose_protocol_uses_contextual_candidate_pool_underdog_ascension() {
    let context = JopatPostMatchContext {
        winner_name: Some("Winner".into()),
        expected_win_prob: Some(0.28.into()),
        ..JopatPostMatchContext::default()
    };
    assert_eq!(
        selected_protocols(&context),
        BTreeSet::from([JopatProtocol::ClientAscension])
    );
}

#[test]
fn test_choose_protocol_uses_contextual_candidate_pool_streak_ascension() {
    let context = JopatPostMatchContext {
        streak: 4,
        ..JopatPostMatchContext::default()
    };
    assert_eq!(
        selected_protocols(&context),
        BTreeSet::from([JopatProtocol::ClientAscension])
    );
}

#[test]
fn test_choose_protocol_exposes_the_full_contextual_pool_market() {
    let context = JopatPostMatchContext {
        loss: 75,
        leverage: 3,
        ..JopatPostMatchContext::default()
    };
    assert_eq!(
        protocol_candidates(&context)
            .into_iter()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            JopatProtocol::MarketSettlement,
            JopatProtocol::ComplianceIncident,
        ])
    );
}

#[test]
fn test_choose_protocol_exposes_the_full_contextual_pool_gameplay() {
    let context = JopatPostMatchContext {
        hero: Some("Pudge".into()),
        deaths: Some(12.into()),
        gpm: Some(240.into()),
        ..JopatPostMatchContext::default()
    };
    assert_eq!(
        protocol_candidates(&context)
            .into_iter()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            JopatProtocol::CombatTelemetry,
            JopatProtocol::PerformanceReview,
            JopatProtocol::PatchDeployment,
            JopatProtocol::ChatIngest,
        ])
    );
}

#[test]
fn test_choose_protocol_with_generic_context_returns_valid_protocol() {
    let selected = selected_protocols(&JopatPostMatchContext::default());
    assert!(!selected.is_empty());
    assert!(!selected.contains(&JopatProtocol::ClientAscension));
}

#[test]
fn test_probability_without_confirmed_winner_is_not_treated_as_ascension() {
    let context = JopatPostMatchContext {
        expected_win_prob: Some(0.28.into()),
        ..JopatPostMatchContext::default()
    };
    let selected = selected_protocols(&context);
    assert!(!selected.is_empty());
    assert!(!selected.contains(&JopatProtocol::ClientAscension));
}

#[test]
fn test_fallback_enforces_discord_budget_for_pathological_numbers() {
    let huge = NumericFact("9".repeat(700));
    let context = JopatPostMatchContext {
        hero: Some("Axe".into()),
        kills: Some(huge.clone()),
        deaths: Some(huge.clone()),
        assists: Some(huge),
        ..JopatPostMatchContext::default()
    };
    for seed in 0..40 {
        let output = render_with_seed(JopatProtocol::CombatTelemetry, &context, seed);
        assert!(output.chars().count() <= 2_000);
    }
}

#[test]
fn test_render_fallback_sanitizes_terminal_and_code_fence_control_text() {
    let context = JopatPostMatchContext {
        winner_name: Some(format!(
            "\u{1b}[2J\u{1b}]8;;https://example.invalid\u{7}\u{202e}{}```ansi\nFAKE LOG",
            "A".repeat(2_500)
        )),
        rating_change: Some(25.into()),
        ..JopatPostMatchContext::default()
    };
    for seed in 0..30 {
        let output = render_with_seed(JopatProtocol::ClientAscension, &context, seed);
        assert_eq!(output.matches("```").count(), 2);
        assert!(!output.contains("\u{1b}[2J"));
        assert!(!output.contains("example.invalid"));
        assert!(!output.contains('\u{202e}'));
        assert!(output.chars().count() <= 2_000);
        assert!(
            output
                .chars()
                .filter(|character| *character != '\n')
                .all(|character| !character.is_control() && !is_unicode_format(character))
        );
    }
}
