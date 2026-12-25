//! Pure Camagotchi upbringing and adult-evolution rules.
//!
//! Activity persistence remains outside this module. Given a score snapshot
//! and pet identity, the result is deterministic and mirrors Python's
//! SHA-256 tie breaking exactly.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PetInstinct {
    Delving,
    Competition,
    Fortune,
    Fellowship,
    Wisdom,
}

impl PetInstinct {
    pub const ALL: [Self; 5] = [
        Self::Delving,
        Self::Competition,
        Self::Fortune,
        Self::Fellowship,
        Self::Wisdom,
    ];

    /// The instinct a stored name stands for.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|instinct| instinct.as_str() == value)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delving => "delving",
            Self::Competition => "competition",
            Self::Fortune => "fortune",
            Self::Fellowship => "fellowship",
            Self::Wisdom => "wisdom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PetActivity {
    DigCompleted,
    MatchRecorded,
    PetBrawlCompleted,
    DuelCompleted,
    WheelSpun,
    BetPlaced,
    PredictionTraded,
    PetCared,
    TipSent,
    TriviaCompleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PetCalling {
    Delver,
    Champion,
    Trickster,
    Companion,
    Sage,
    Pitfighter,
    Prospector,
    Trailkeeper,
    Archaeologist,
    Daredevil,
    Guardian,
    Tactician,
    Charmer,
    Oracle,
    Mentor,
    Wayfarer,
}

impl PetCalling {
    pub const ALL: [Self; 16] = [
        Self::Delver,
        Self::Champion,
        Self::Trickster,
        Self::Companion,
        Self::Sage,
        Self::Pitfighter,
        Self::Prospector,
        Self::Trailkeeper,
        Self::Archaeologist,
        Self::Daredevil,
        Self::Guardian,
        Self::Tactician,
        Self::Charmer,
        Self::Oracle,
        Self::Mentor,
        Self::Wayfarer,
    ];

    /// The calling a stored name stands for.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|calling| calling.as_str() == value)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delver => "delver",
            Self::Champion => "champion",
            Self::Trickster => "trickster",
            Self::Companion => "companion",
            Self::Sage => "sage",
            Self::Pitfighter => "pitfighter",
            Self::Prospector => "prospector",
            Self::Trailkeeper => "trailkeeper",
            Self::Archaeologist => "archaeologist",
            Self::Daredevil => "daredevil",
            Self::Guardian => "guardian",
            Self::Tactician => "tactician",
            Self::Charmer => "charmer",
            Self::Oracle => "oracle",
            Self::Mentor => "mentor",
            Self::Wayfarer => "wayfarer",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivityRule {
    pub instinct: PetInstinct,
    pub points: i64,
    pub once_per_day: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvolutionDecision {
    pub calling: PetCalling,
    pub primary: Option<PetInstinct>,
    pub secondary: Option<PetInstinct>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallingProfile {
    pub label: &'static str,
    pub emoji: &'static str,
    pub blurb: &'static str,
    pub color: u32,
}

pub type InstinctScores = BTreeMap<PetInstinct, i64>;

const MIN_MEANINGFUL_SCORE: i64 = 3;

#[must_use]
pub const fn activity_rule(activity: PetActivity) -> ActivityRule {
    match activity {
        PetActivity::DigCompleted => ActivityRule::new(PetInstinct::Delving, 2, false),
        PetActivity::MatchRecorded
        | PetActivity::PetBrawlCompleted
        | PetActivity::DuelCompleted => ActivityRule::new(PetInstinct::Competition, 2, false),
        PetActivity::WheelSpun | PetActivity::BetPlaced | PetActivity::PredictionTraded => {
            ActivityRule::new(PetInstinct::Fortune, 2, false)
        }
        PetActivity::PetCared => ActivityRule::new(PetInstinct::Fellowship, 1, true),
        PetActivity::TipSent => ActivityRule::new(PetInstinct::Fellowship, 2, false),
        PetActivity::TriviaCompleted => ActivityRule::new(PetInstinct::Wisdom, 2, false),
    }
}

impl ActivityRule {
    const fn new(instinct: PetInstinct, points: i64, once_per_day: bool) -> Self {
        Self {
            instinct,
            points,
            once_per_day,
        }
    }
}

#[must_use]
pub const fn instinct_label(instinct: PetInstinct) -> &'static str {
    match instinct {
        PetInstinct::Delving => "Delving",
        PetInstinct::Competition => "Competition",
        PetInstinct::Fortune => "Fortune",
        PetInstinct::Fellowship => "Fellowship",
        PetInstinct::Wisdom => "Wisdom",
    }
}

#[must_use]
pub const fn calling_profile(calling: PetCalling) -> CallingProfile {
    match calling {
        PetCalling::Delver => CallingProfile::new(
            "Delver",
            "⛏️",
            "Hears hidden passages in every patch of stone.",
            0xB87333,
        ),
        PetCalling::Champion => CallingProfile::new(
            "Champion",
            "🏆",
            "Greets every challenge with bright eyes and planted hooves.",
            0xD94A4A,
        ),
        PetCalling::Trickster => CallingProfile::new(
            "Trickster",
            "🎲",
            "Treats chance as a dance partner and somehow knows the steps.",
            0xE3B341,
        ),
        PetCalling::Companion => CallingProfile::new(
            "Companion",
            "💞",
            "Keeps close to the herd and makes every shared road warmer.",
            0xE77FA1,
        ),
        PetCalling::Sage => CallingProfile::new(
            "Sage",
            "📚",
            "Collects questions carefully and answers them at inconvenient moments.",
            0x8067C6,
        ),
        PetCalling::Pitfighter => CallingProfile::new(
            "Pitfighter",
            "⚔️",
            "Found courage underground and brought it back sharpened.",
            0xC45A36,
        ),
        PetCalling::Prospector => CallingProfile::new(
            "Prospector",
            "✨",
            "Follows glitter, echoes, and extremely persuasive hunches.",
            0xD69A32,
        ),
        PetCalling::Trailkeeper => CallingProfile::new(
            "Trailkeeper",
            "🏕️",
            "Leaves every dark road safer for the herd behind.",
            0x8D8650,
        ),
        PetCalling::Archaeologist => CallingProfile::new(
            "Archaeologist",
            "🏺",
            "Digs patiently for stories the stone nearly forgot.",
            0x9B6D54,
        ),
        PetCalling::Daredevil => CallingProfile::new(
            "Daredevil",
            "🔥",
            "Believes the safest odds are the ones already sprinting away.",
            0xE05A3F,
        ),
        PetCalling::Guardian => CallingProfile::new(
            "Guardian",
            "🛡️",
            "Turns fierce the instant a friend needs shelter.",
            0xC35B70,
        ),
        PetCalling::Tactician => CallingProfile::new(
            "Tactician",
            "♟️",
            "Has considered the next move, and several snacks beyond it.",
            0x8A5EA8,
        ),
        PetCalling::Charmer => CallingProfile::new(
            "Charmer",
            "🌟",
            "Makes lucky breaks feel suspiciously like introductions.",
            0xE29A70,
        ),
        PetCalling::Oracle => CallingProfile::new(
            "Oracle",
            "🔮",
            "Reads tomorrow in patterns everyone else calls coincidence.",
            0x9A70C8,
        ),
        PetCalling::Mentor => CallingProfile::new(
            "Mentor",
            "🪶",
            "Always has a lesson, a listening ear, and emergency hay.",
            0x9A76B6,
        ),
        PetCalling::Wayfarer => CallingProfile::new(
            "Wayfarer",
            "🧭",
            "Carries a little of every path and belongs wherever it wanders.",
            0x5DADE2,
        ),
    }
}

impl CallingProfile {
    const fn new(
        label: &'static str,
        emoji: &'static str,
        blurb: &'static str,
        color: u32,
    ) -> Self {
        Self {
            label,
            emoji,
            blurb,
            color,
        }
    }
}

#[must_use]
pub fn hint_text(key: Option<&str>) -> Option<&'static str> {
    match key {
        Some("balanced") => Some("Every path seems to hold a little wonder."),
        Some("delving") => Some("Loose stones keep attracting curious little sniffs."),
        Some("delving_strong") => Some("The deep has started appearing in very serious dreams."),
        Some("competition") => Some("Any friendly challenge earns an immediate, eager stance."),
        Some("competition_strong") => Some("Every room looks like an arena waiting to happen."),
        Some("fortune") => Some("Coincidence keeps getting an expectant little side-eye."),
        Some("fortune_strong") => Some("Lucky omens are being collected with alarming confidence."),
        Some("fellowship") => Some("The herd is never allowed to wander too far away."),
        Some("fellowship_strong") => Some("Looking after friends has become a full-time vocation."),
        Some("wisdom") => Some("Every new fact receives a thoughtful, woolly pause."),
        Some("wisdom_strong") => Some("Questions are piling up faster than the snack supply."),
        None | Some(_) => None,
    }
}

#[must_use]
pub fn resolve_evolution(scores: &InstinctScores, pet_id: i64) -> EvolutionDecision {
    let mut ranked = PetInstinct::ALL.map(|instinct| {
        (
            instinct,
            scores.get(&instinct).copied().unwrap_or_default().max(0),
            tie_rank(pet_id, instinct),
        )
    });
    ranked.sort_by(|left, right| right.1.cmp(&left.1).then(left.2.cmp(&right.2)));

    let (primary, top, _) = ranked[0];
    let (secondary, second, _) = ranked[1];
    let (_, third, _) = ranked[2];

    if top < MIN_MEANINGFUL_SCORE || is_balanced(top, third) {
        return EvolutionDecision {
            calling: PetCalling::Wayfarer,
            primary: None,
            secondary: None,
        };
    }

    if second >= MIN_MEANINGFUL_SCORE && second * 2 >= top {
        return EvolutionDecision {
            calling: hybrid_calling(primary, secondary),
            primary: Some(primary),
            secondary: Some(secondary),
        };
    }

    EvolutionDecision {
        calling: pure_calling(primary),
        primary: Some(primary),
        secondary: None,
    }
}

/// The narrative key for an unresolved pet's leading instinct, shown as the
/// status "Upbringing" hint. `None` until any instinct is meaningful.
#[must_use]
pub fn hint_key_for_scores(scores: &InstinctScores) -> Option<String> {
    let mut ranked = PetInstinct::ALL.map(|instinct| {
        (
            instinct,
            scores.get(&instinct).copied().unwrap_or_default().max(0),
        )
    });
    ranked.sort_by(|left, right| {
        right
            .1
            .cmp(&left.1)
            .then(left.0.as_str().cmp(right.0.as_str()))
    });
    let (primary, top) = ranked[0];
    let second = ranked[1].1;
    let third = ranked[2].1;
    if top < MIN_MEANINGFUL_SCORE {
        None
    } else if is_balanced(top, third) {
        Some("balanced".to_owned())
    } else if top >= 6 && top - second >= 3 {
        Some(format!("{}_strong", primary.as_str()))
    } else {
        Some(primary.as_str().to_owned())
    }
}

const fn is_balanced(top: i64, third: i64) -> bool {
    third >= MIN_MEANINGFUL_SCORE && third * 4 >= top * 3
}

const fn pure_calling(instinct: PetInstinct) -> PetCalling {
    match instinct {
        PetInstinct::Delving => PetCalling::Delver,
        PetInstinct::Competition => PetCalling::Champion,
        PetInstinct::Fortune => PetCalling::Trickster,
        PetInstinct::Fellowship => PetCalling::Companion,
        PetInstinct::Wisdom => PetCalling::Sage,
    }
}

fn hybrid_calling(left: PetInstinct, right: PetInstinct) -> PetCalling {
    use PetCalling as Calling;
    use PetInstinct as Instinct;
    match (left, right) {
        (Instinct::Delving, Instinct::Competition) | (Instinct::Competition, Instinct::Delving) => {
            Calling::Pitfighter
        }
        (Instinct::Delving, Instinct::Fortune) | (Instinct::Fortune, Instinct::Delving) => {
            Calling::Prospector
        }
        (Instinct::Delving, Instinct::Fellowship) | (Instinct::Fellowship, Instinct::Delving) => {
            Calling::Trailkeeper
        }
        (Instinct::Delving, Instinct::Wisdom) | (Instinct::Wisdom, Instinct::Delving) => {
            Calling::Archaeologist
        }
        (Instinct::Competition, Instinct::Fortune) | (Instinct::Fortune, Instinct::Competition) => {
            Calling::Daredevil
        }
        (Instinct::Competition, Instinct::Fellowship)
        | (Instinct::Fellowship, Instinct::Competition) => Calling::Guardian,
        (Instinct::Competition, Instinct::Wisdom) | (Instinct::Wisdom, Instinct::Competition) => {
            Calling::Tactician
        }
        (Instinct::Fortune, Instinct::Fellowship) | (Instinct::Fellowship, Instinct::Fortune) => {
            Calling::Charmer
        }
        (Instinct::Fortune, Instinct::Wisdom) | (Instinct::Wisdom, Instinct::Fortune) => {
            Calling::Oracle
        }
        (Instinct::Fellowship, Instinct::Wisdom) | (Instinct::Wisdom, Instinct::Fellowship) => {
            Calling::Mentor
        }
        _ => unreachable!("hybrid resolution always receives two distinct instincts"),
    }
}

fn tie_rank(pet_id: i64, instinct: PetInstinct) -> [u8; 32] {
    Sha256::digest(format!("{pet_id}:{}", instinct.as_str())).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn scores(entries: &[(PetInstinct, i64)]) -> InstinctScores {
        entries.iter().copied().collect()
    }

    fn assert_pure(instinct: PetInstinct, calling: PetCalling) {
        let other = if instinct == PetInstinct::Fellowship {
            PetInstinct::Delving
        } else {
            PetInstinct::Fellowship
        };
        let decision = resolve_evolution(&scores(&[(instinct, 10), (other, 4)]), 101);
        assert_eq!(decision.calling, calling);
        assert_eq!(decision.primary, Some(instinct));
        assert_eq!(decision.secondary, None);
    }

    macro_rules! pure_test {
        ($name:ident, $instinct:ident, $calling:ident) => {
            #[test]
            fn $name() {
                assert_pure(PetInstinct::$instinct, PetCalling::$calling);
            }
        };
    }

    pure_test!(
        test_one_dominant_instinct_resolves_to_its_pure_calling_delving_delver,
        Delving,
        Delver
    );

    fn assert_hybrid(left: PetInstinct, right: PetInstinct, calling: PetCalling) {
        let decision = resolve_evolution(&scores(&[(left, 10), (right, 6)]), 202);
        assert_eq!(decision.calling, calling);
        assert_eq!(
            BTreeSet::from_iter([decision.primary.unwrap(), decision.secondary.unwrap()]),
            BTreeSet::from_iter([left, right])
        );
    }

    macro_rules! hybrid_test {
        ($name:ident, $left:ident, $right:ident, $calling:ident) => {
            #[test]
            fn $name() {
                assert_hybrid(
                    PetInstinct::$left,
                    PetInstinct::$right,
                    PetCalling::$calling,
                );
            }
        };
    }

    hybrid_test!(
        test_two_substantial_instincts_resolve_to_their_hybrid_calling_delving_competition_pitfighter,
        Delving,
        Competition,
        Pitfighter
    );

    #[test]
    fn test_no_meaningful_activity_resolves_to_wayfarer() {
        assert_eq!(
            resolve_evolution(&scores(&[]), 1).calling,
            PetCalling::Wayfarer
        );
        assert_eq!(
            resolve_evolution(&scores(&[(PetInstinct::Delving, 2)]), 1).calling,
            PetCalling::Wayfarer
        );
    }

    #[test]
    fn test_three_balanced_instincts_resolve_to_wayfarer() {
        let decision = resolve_evolution(
            &scores(&[
                (PetInstinct::Delving, 8),
                (PetInstinct::Competition, 7),
                (PetInstinct::Wisdom, 6),
            ]),
            303,
        );
        assert_eq!(
            decision,
            EvolutionDecision {
                calling: PetCalling::Wayfarer,
                primary: None,
                secondary: None,
            }
        );
    }

    #[test]
    fn test_exact_two_way_tie_is_stable_and_remains_a_hybrid() {
        let upbringing = scores(&[(PetInstinct::Delving, 6), (PetInstinct::Fortune, 6)]);
        let first = resolve_evolution(&upbringing, 404);
        assert_eq!(first, resolve_evolution(&upbringing, 404));
        assert_eq!(first.calling, PetCalling::Prospector);
        assert_eq!(
            BTreeSet::from_iter([first.primary.unwrap(), first.secondary.unwrap()]),
            BTreeSet::from_iter([PetInstinct::Delving, PetInstinct::Fortune])
        );
    }

    #[test]
    fn test_hints_stay_hidden_until_activity_is_meaningful() {
        assert_eq!(
            hint_key_for_scores(&scores(&[(PetInstinct::Delving, 2)])),
            None
        );
        assert_eq!(
            hint_key_for_scores(&scores(&[(PetInstinct::Delving, 3)])).as_deref(),
            Some("delving")
        );
        assert_eq!(
            hint_key_for_scores(&scores(&[
                (PetInstinct::Delving, 8),
                (PetInstinct::Competition, 1),
            ]))
            .as_deref(),
            Some("delving_strong")
        );
        assert_eq!(
            hint_key_for_scores(&scores(&[
                (PetInstinct::Delving, 8),
                (PetInstinct::Competition, 7),
                (PetInstinct::Wisdom, 6),
            ]))
            .as_deref(),
            Some("balanced")
        );
        for key in [
            "balanced",
            "delving",
            "delving_strong",
            "competition_strong",
            "wisdom",
        ] {
            assert!(hint_text(Some(key)).is_some(), "{key} has player copy");
        }
    }
}
