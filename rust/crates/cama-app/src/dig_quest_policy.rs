//! Which quest events a digger can meet, and where a won stage leads.

use std::collections::BTreeSet;

use cama_db::dig_event_runtime::DigEventQuestSnapshot;

use crate::dig_loot::{CanonicalQuestDef, CanonicalQuestProgress, canonical_quest_catalog};

/// The quest an event belongs to and its stage, counted from one.
#[must_use]
pub fn quest_for_event(event_id: &str) -> Option<(&'static CanonicalQuestDef, i64)> {
    canonical_quest_catalog().iter().find_map(|quest| {
        quest
            .step_event_ids
            .iter()
            .position(|candidate| candidate == event_id)
            .map(|index| (quest, index as i64 + 1))
    })
}

/// Only a new quest checks its gates. Later stages never check them again.
fn can_start(
    quest: &CanonicalQuestDef,
    state: &DigEventQuestSnapshot,
    depth: i64,
    prestige_level: i64,
) -> bool {
    let gate = &quest.starter_prereq;
    !state.completed_quest_ids.contains(&quest.quest_id)
        && depth >= gate.min_depth
        && prestige_level >= gate.min_prestige
        && match gate.system_predicate.as_deref() {
            None => true,
            Some("bet_within_7d") => state.recent_bet,
            Some(_) => false,
        }
}

/// The current stage of an active quest, or else every quest this digger can
/// start.
#[must_use]
pub fn eligible_quest_event_ids(
    state: &DigEventQuestSnapshot,
    depth: i64,
    prestige_level: i64,
) -> BTreeSet<String> {
    if let (Some(quest_id), Some(step)) = (&state.active_quest_id, state.active_quest_step) {
        return canonical_quest_catalog()
            .iter()
            .filter(|quest| quest.quest_id == *quest_id)
            .filter_map(|quest| {
                let index = usize::try_from(step - 1).ok()?;
                quest.step_event_ids.get(index).cloned()
            })
            .collect();
    }
    canonical_quest_catalog()
        .iter()
        .filter(|quest| can_start(quest, state, depth, prestige_level))
        .filter_map(|quest| quest.step_event_ids.first().cloned())
        .collect()
}

/// Where a desperate win on `event_id` moves the digger's quest.
#[must_use]
pub fn advance_on_desperate_success(
    event_id: &str,
    state: &DigEventQuestSnapshot,
    depth: i64,
    prestige_level: i64,
) -> CanonicalQuestProgress {
    let Some((quest, stage)) = quest_for_event(event_id) else {
        return CanonicalQuestProgress::Noop;
    };
    let quest_id = quest.quest_id.clone();
    if state.active_quest_id.is_none() {
        return if stage == 1 && can_start(quest, state, depth, prestige_level) {
            CanonicalQuestProgress::Activated {
                quest_id,
                next_step: 2,
            }
        } else {
            CanonicalQuestProgress::Noop
        };
    }
    if state.active_quest_id.as_ref() != Some(&quest_id) || state.active_quest_step != Some(stage) {
        return CanonicalQuestProgress::Noop;
    }
    if stage >= quest.step_event_ids.len() as i64 {
        return CanonicalQuestProgress::Completed {
            quest_id,
            finale: quest.finale.clone(),
        };
    }
    CanonicalQuestProgress::Advanced {
        quest_id,
        next_step: stage + 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dig_loot::{Rarity, canonical_event, canonical_event_catalog};

    fn active(quest_id: &str, step: i64) -> DigEventQuestSnapshot {
        DigEventQuestSnapshot {
            active_quest_id: Some(quest_id.to_owned()),
            active_quest_step: Some(step),
            ..DigEventQuestSnapshot::default()
        }
    }

    fn eligible(state: &DigEventQuestSnapshot, depth: i64, prestige_level: i64) -> Vec<String> {
        eligible_quest_event_ids(state, depth, prestige_level)
            .into_iter()
            .collect()
    }

    #[test]
    fn starters_wait_for_depth_prestige_and_a_recent_bet() {
        let fresh = DigEventQuestSnapshot::default();
        assert!(eligible(&fresh, 24, 1).is_empty());
        assert_eq!(eligible(&fresh, 25, 1), ["agh_s1"]);
        assert_eq!(eligible(&fresh, 24, 2), ["necro_s1"]);

        let bettor = DigEventQuestSnapshot {
            recent_bet: true,
            ..DigEventQuestSnapshot::default()
        };
        assert_eq!(eligible(&bettor, 0, 0), ["bolas_s1"]);
        assert_eq!(eligible(&bettor, 25, 2), ["agh_s1", "bolas_s1", "necro_s1"]);
    }

    #[test]
    fn an_active_quest_offers_only_its_current_stage() {
        let state = DigEventQuestSnapshot {
            recent_bet: true,
            ..active("agh_lost_trial", 3)
        };
        // Depth zero is below the starter gate, which no longer applies.
        assert_eq!(eligible(&state, 0, 0), ["agh_s3"]);
        assert_eq!(eligible(&state, 25, 2), ["agh_s3"]);
        assert!(eligible(&active("retired_quest", 1), 25, 2).is_empty());
    }

    #[test]
    fn a_completed_quest_cannot_start_again() {
        let state = DigEventQuestSnapshot {
            completed_quest_ids: BTreeSet::from(["agh_lost_trial".to_owned()]),
            ..DigEventQuestSnapshot::default()
        };
        assert!(eligible(&state, 25, 0).is_empty());
        assert_eq!(
            advance_on_desperate_success("agh_s1", &state, 25, 0),
            CanonicalQuestProgress::Noop
        );
    }

    #[test]
    fn winning_each_stage_leads_to_the_finale() {
        for quest in canonical_quest_catalog() {
            let mut state = DigEventQuestSnapshot {
                recent_bet: true,
                ..DigEventQuestSnapshot::default()
            };
            let (finale_event, stages) = quest.step_event_ids.split_last().expect("stages");
            for (event_id, next_step) in stages.iter().zip(2..) {
                // Only the first stage has to pass the starter gates.
                let (depth, prestige_level) = if next_step == 2 { (25, 2) } else { (0, 0) };
                let progress =
                    advance_on_desperate_success(event_id, &state, depth, prestige_level);
                let quest_id = quest.quest_id.clone();
                let expected = if next_step == 2 {
                    CanonicalQuestProgress::Activated {
                        quest_id,
                        next_step,
                    }
                } else {
                    CanonicalQuestProgress::Advanced {
                        quest_id,
                        next_step,
                    }
                };
                assert_eq!(progress, expected);
                state = active(&quest.quest_id, next_step);
            }
            assert_eq!(
                advance_on_desperate_success(finale_event, &state, 0, 0),
                CanonicalQuestProgress::Completed {
                    quest_id: quest.quest_id.clone(),
                    finale: quest.finale.clone(),
                }
            );
        }
    }

    #[test]
    fn a_win_outside_the_current_stage_changes_nothing() {
        let state = active("agh_lost_trial", 2);
        for event_id in ["agh_s1", "agh_s4", "necro_s2", "gas_pocket"] {
            assert_eq!(
                advance_on_desperate_success(event_id, &state, 25, 2),
                CanonicalQuestProgress::Noop,
                "{event_id}"
            );
        }
        // A quest starts only from its first stage and past its gates.
        let fresh = DigEventQuestSnapshot::default();
        for (event_id, depth) in [("agh_s2", 25), ("agh_s1", 24)] {
            assert_eq!(
                advance_on_desperate_success(event_id, &fresh, depth, 0),
                CanonicalQuestProgress::Noop,
                "{event_id}"
            );
        }
    }

    /// Every stage names its own quest and step, offers the desperate choice
    /// that advances it, and is never more common than the stage before.
    #[test]
    fn authored_stages_match_their_events() {
        let mut stages = 0;
        for quest in canonical_quest_catalog() {
            let mut previous = Rarity::Common;
            for (event_id, step) in quest.step_event_ids.iter().zip(1_i64..) {
                let event = canonical_event(event_id).expect("stage event");
                assert_eq!(event.quest_id.as_ref(), Some(&quest.quest_id));
                assert_eq!(event.quest_step, Some(step));
                assert_eq!(quest_for_event(event_id), Some((quest, step)), "{event_id}");
                assert!(event.desperate_option.is_some(), "{event_id}");
                assert!(event.rarity >= previous, "{event_id}");
                previous = event.rarity;
                stages += 1;
            }
        }
        let tagged = canonical_event_catalog()
            .iter()
            .filter(|event| event.quest_id.is_some())
            .count();
        assert_eq!(stages, tagged);
    }
}
