use std::collections::BTreeSet;

use cama_domain::wrapped_activity::ServerRank;
use cama_domain::wrapped_distinct::{
    COUNT_RECORDS, Direction, DistinctStory, HeroLine, HeroYear, METRIC_KEYS, PairStory,
    PersonalRecord, RECORD_KEYS, TableEnd, Theme, Tier, metric_directions,
};

use super::*;

const PEOPLE_KINDS: [&str; 4] = ["duo", "cursed_duo", "nemesis", "punching_bag"];

const TIERS: [Tier; 3] = [Tier::Extreme, Tier::Strong, Tier::Notable];

/// The widest value each placeholder takes on a real card.
const WORST_CASE: &[(&str, &str)] = &[
    ("n", "23,400"),
    ("hero", "Keeper of the Light"),
    ("name", "Alexandria"),
    ("rank", "187"),
    ("of", "187"),
    ("time", "12:59 AM"),
    ("item", "Black King Bar"),
];

/// The longest name a line may carry inline.
const LONG_NAME: &str = "Maximilianus";

fn worst_case(template: &str, name: &str) -> String {
    let mut filled = template.replace("{name}", name);
    for (key, value) in WORST_CASE {
        filled = filled.replace(&format!("{{{key}}}"), value);
    }
    assert!(!filled.contains('{'), "unknown placeholder in {template:?}");
    filled
}

fn story(metric: &'static str, theme: Theme, direction: Direction, tier: Tier) -> DistinctStory {
    DistinctStory {
        metric,
        theme,
        direction,
        tier,
        value: 9.4,
        display: "9.4".to_owned(),
        rank: None,
        end: TableEnd::Top,
        hero_id: None,
        match_id: None,
        item: None,
        score: 1.0,
    }
}

fn vars() -> CopyVars {
    CopyVars::default()
}

fn copy_text(copy: &StoryCopy) -> String {
    [
        &copy.setup,
        &copy.value,
        &copy.label,
        &copy.punch,
        &copy.credit,
    ]
    .iter()
    .map(|part| part.as_str())
    .collect::<Vec<_>>()
    .join(" | ")
}

fn longest_digit_run(text: &str) -> usize {
    text.split(|character: char| !character.is_ascii_digit())
        .map(str::len)
        .max()
        .unwrap_or(0)
}

#[test]
fn lines_respect_beat_limits() {
    let beats = all_beats();
    assert!(beats.len() >= 500, "only {} beats", beats.len());
    let mut long = BTreeSet::new();
    for beat in beats {
        for name in ["Alexandria", LONG_NAME] {
            let setup = worst_case(beat.setup, name);
            let punch = worst_case(beat.punch, name);
            if setup.chars().count() > 28 {
                long.insert(format!("setup {}: {setup}", setup.chars().count()));
            }
            if punch.chars().count() > 30 {
                long.insert(format!("punch {}: {punch}", punch.chars().count()));
            }
            assert!(!setup.trim().is_empty() && !punch.trim().is_empty());
        }
    }
    assert!(long.is_empty(), "{long:#?}");
}

#[test]
fn every_story_pool_has_lines_that_need_no_extras() {
    let optional = ["{hero}", "{name}", "{rank}", "{of}", "{time}", "{item}"];
    for key in METRIC_KEYS {
        for direction in metric_directions(key) {
            for tier in TIERS {
                let plain = pool(key, *direction, tier)
                    .iter()
                    .filter(|beat| {
                        optional
                            .iter()
                            .all(|slot| !beat.setup.contains(slot) && !beat.punch.contains(slot))
                    })
                    .count();
                assert!(plain >= 3, "{key} {direction:?} {tier:?}: {plain} plain");
            }
        }
    }
}

#[test]
fn missing_name_skips_name_lines() {
    let pair = PairStory {
        discord_id: 123_456_789_012_345_678,
        games: 11,
        wins: 3,
    };
    for kind in PEOPLE_KINDS {
        for name in [
            None,
            Some("123456789012345678"),
            Some("<@123456789>"),
            Some("Unknown player"),
            Some("  "),
        ] {
            for seed in 0..64 {
                let copy = people_copy(kind, &pair, name, seed);
                let text = copy_text(&copy);
                assert!(!copy.setup.is_empty() && !copy.punch.is_empty(), "{kind}");
                assert!(!text.contains('{'), "{kind}: {text}");
                assert!(!text.contains("Unknown player"), "{kind}: {text}");
                assert!(!text.contains("<@"), "{kind}: {text}");
                assert!(longest_digit_run(&text) <= 4, "{kind}: {text}");
            }
        }
    }
}

#[test]
fn readable_names_reach_people_cards() {
    let pair = PairStory {
        discord_id: 42,
        games: 11,
        wins: 8,
    };
    for kind in PEOPLE_KINDS {
        let named = (0..64)
            .map(|seed| people_copy(kind, &pair, Some("Alexandria"), seed))
            .filter(|copy| copy.setup.contains("Alexandria") || copy.punch.contains("Alexandria"))
            .count();
        assert!(named > 0, "{kind} never says the name");
        let copy = people_copy(kind, &pair, Some("Alexandria"), 7);
        assert!(
            copy.credit.contains("Alexandria"),
            "{kind}: {}",
            copy.credit
        );
        let long = "A name far too long to fit a beat";
        for seed in 0..64 {
            let copy = people_copy(kind, &pair, Some(long), seed);
            assert!(!copy.setup.contains(long) && !copy.punch.contains(long));
        }
    }
}

#[test]
fn people_facts_are_the_pair_record() {
    let pair = PairStory {
        discord_id: 42,
        games: 11,
        wins: 3,
    };
    assert_eq!(people_copy("duo", &pair, None, 1).value, "3");
    assert_eq!(people_copy("cursed_duo", &pair, None, 1).value, "27%");
    assert_eq!(people_copy("nemesis", &pair, None, 1).value, "8");
    assert_eq!(people_copy("punching_bag", &pair, None, 1).value, "3");
    assert_eq!(
        people_copy("nemesis", &pair, Some("Alexandria"), 1).credit,
        "Won 3 of 11 against Alexandria"
    );
    assert_eq!(people_copy("mystery", &pair, None, 1), StoryCopy::default());
}

#[test]
fn story_copy_fills_facts_and_never_leaks_placeholders() {
    for key in METRIC_KEYS {
        for direction in metric_directions(key) {
            for tier in TIERS {
                let mut bare = story(key, Theme::Clutch, *direction, tier);
                bare.item = (*key == "item").then(|| "magic_wand".to_owned());
                for seed in 0..24 {
                    let copy = story_copy(&bare, &vars(), seed);
                    let text = copy_text(&copy);
                    assert!(!text.contains('{'), "{key}: {text}");
                    assert!(!text.contains('#'), "{key} claims a rank: {text}");
                    assert_eq!(copy.value, "9.4");
                    assert!(!copy.setup.is_empty() && !copy.punch.is_empty());
                    assert!(!copy.label.is_empty() && !copy.credit.is_empty(), "{key}");
                }
            }
        }
    }
}

#[test]
fn ranks_and_heroes_show_up_when_known() {
    let mut best = story("gpm", Theme::Farm, Direction::Popoff, Tier::Extreme);
    best.rank = Some(ServerRank { rank: 1, of: 187 });
    let ranked = (0..64)
        .map(|seed| story_copy(&best, &vars(), seed))
        .filter(|copy| copy.setup.contains("#1") || copy.punch.contains("#1"))
        .count();
    assert!(ranked > 0, "rank lines never used");
    assert!(story_copy(&best, &vars(), 3).credit.ends_with("#1 of 187"));

    // Most deaths counts from the top of the table, like any popoff.
    let mut worst = story(
        "deaths_per_game",
        Theme::Combat,
        Direction::Roast,
        Tier::Strong,
    );
    worst.rank = Some(ServerRank { rank: 3, of: 187 });
    assert!(story_copy(&worst, &vars(), 3).credit.ends_with("#3 of 187"));
    worst.rank = Some(ServerRank { rank: 1, of: 187 });
    let credit = story_copy(&worst, &vars(), 3).credit;
    assert!(credit.ends_with("#1 of 187"), "{credit}");
    // Only a roast from the bottom counts from last.
    let mut losing = story("win_rate", Theme::Clutch, Direction::Roast, Tier::Strong);
    losing.end = TableEnd::Bottom;
    losing.rank = Some(ServerRank { rank: 3, of: 187 });
    assert!(
        story_copy(&losing, &vars(), 3)
            .credit
            .ends_with("3rd from last of 187")
    );
    losing.rank = Some(ServerRank { rank: 1, of: 187 });
    assert!(
        story_copy(&losing, &vars(), 3)
            .credit
            .ends_with("Dead last of 187")
    );
    // The fewest deaths is a popoff's own #1.
    let mut survivor = story(
        "deaths_per_game",
        Theme::Combat,
        Direction::Popoff,
        Tier::Strong,
    );
    survivor.end = TableEnd::Bottom;
    survivor.rank = Some(ServerRank { rank: 1, of: 187 });
    assert!(
        story_copy(&survivor, &vars(), 3)
            .credit
            .ends_with("#1 of 187")
    );

    let mut cinema = story("best_game", Theme::Combat, Direction::Popoff, Tier::Strong);
    cinema.display = "27 / 2 / 14".to_owned();
    let with_hero = CopyVars {
        hero: Some("Queen of Pain".to_owned()),
        ..CopyVars::default()
    };
    let copy = story_copy(&cinema, &with_hero, 5);
    assert_eq!(copy.credit, "27 / 2 / 14 · Queen of Pain");
    assert_eq!(copy.label, "Queen of Pain");
    assert_eq!(copy.treatment, Punch::Cinema);
}

#[test]
fn personas_are_plentiful_and_fit_the_card() {
    let titles: BTreeSet<&str> = PERSONAS
        .iter()
        .flat_map(|(_, _, titles)| titles.iter().map(|(title, _)| *title))
        .chain(FALLBACK_PERSONAS.iter().map(|(title, _)| *title))
        .collect();
    assert!(titles.len() >= 12, "{} persona titles", titles.len());
    for (title, subtitle) in PERSONAS
        .iter()
        .flat_map(|(_, _, titles)| titles.iter())
        .chain(FALLBACK_PERSONAS.iter())
    {
        assert!(title.chars().count() <= 20, "{title}");
        assert!(subtitle.chars().count() <= 48, "{subtitle}");
    }
    for key in METRIC_KEYS {
        for direction in metric_directions(key) {
            assert!(
                PERSONAS
                    .iter()
                    .any(|(metric, way, _)| metric == key && way == direction),
                "{key} {direction:?} has no persona"
            );
        }
    }
}

#[test]
fn persona_comes_from_the_strongest_trait() {
    let throw = story("throw", Theme::Chaos, Direction::Roast, Tier::Extreme);
    let owl = story("night_owl", Theme::Time, Direction::Roast, Tier::Strong);
    let thrower = persona_title(&[throw.clone(), owl.clone()], 4);
    assert_eq!(thrower, persona_title(&[throw.clone(), owl.clone()], 4));
    let throws = PERSONAS
        .iter()
        .find(|(metric, _, _)| *metric == "throw")
        .unwrap()
        .2;
    assert!(throws.contains(&thrower));
    assert_ne!(persona_title(&[owl, throw], 4), thrower);
    assert!(FALLBACK_PERSONAS.contains(&persona_title(&[], 4)));
}

fn kill_record(won: Option<bool>) -> PersonalRecord {
    PersonalRecord {
        key: "most_kills",
        direction: Direction::Popoff,
        value: 27,
        display: "27 kills".to_owned(),
        hero_id: Some(1),
        match_id: 9,
        finished_at: Some(1_772_595_000),
        won,
        score: 1.3,
    }
}

#[test]
fn record_copy_credits_the_game() {
    let copy = record_copy(
        &kill_record(Some(false)),
        Some("Anti-Mage"),
        Some("Mar 3"),
        7,
    );
    assert_eq!(copy.value, "27 kills");
    assert_eq!(copy.label, "Anti-Mage · Mar 3");
    assert_eq!(copy.credit, "27 kills · Anti-Mage · Mar 3 · Lost");
    assert_eq!(copy.treatment, Punch::Plain);
    assert!(!copy.setup.is_empty() && !copy.punch.is_empty());
    assert!(
        record_pool("most_kills", Direction::Popoff)
            .iter()
            .any(|beat| copy.punch == beat.punch.replace("{hero}", "Anti-Mage"))
    );
    let won = record_copy(&kill_record(Some(true)), Some("Anti-Mage"), None, 7);
    assert_eq!(won.credit, "27 kills · Anti-Mage · Won");
    // Nothing known beyond the number: the card still reads, with no gaps.
    let bare = record_copy(&kill_record(None), None, None, 7);
    assert_eq!(bare.credit, "27 kills");
    assert!(!bare.label.is_empty());
    let punches: BTreeSet<String> = (0..24)
        .map(|seed| record_copy(&kill_record(None), Some("Anti-Mage"), None, seed).punch)
        .collect();
    assert!(punches.len() >= 3, "{punches:?}");

    // Counts are years, not games: no result, and the hero is the latest.
    for key in COUNT_RECORDS {
        let count = PersonalRecord {
            key,
            value: 5,
            display: format!("5 {key}"),
            ..kill_record(Some(true))
        };
        let copy = record_copy(&count, Some("Anti-Mage"), Some("Mar 3"), 7);
        assert_eq!(copy.label, "in parsed games");
        assert_eq!(
            copy.credit,
            format!("5 {key} in parsed games · latest on Anti-Mage")
        );
    }
    for (key, direction) in RECORD_KEYS {
        for seed in 0..24 {
            let record = PersonalRecord {
                key,
                direction,
                display: "78:12".to_owned(),
                ..kill_record(Some(true))
            };
            let text = copy_text(&record_copy(&record, Some("Pudge"), Some("Mar 3"), seed));
            assert!(!text.contains('{'), "{key}: {text}");
            assert!(!text.contains('#'), "{key}: {text}");
        }
    }
}

#[test]
fn hero_copy_states_the_record() {
    let best = HeroLine {
        hero_id: 1,
        games: 12,
        wins: 10,
    };
    let copy = hero_copy("hero_best", &best, Some("Anti-Mage"), 3);
    assert_eq!(copy.value, "83%");
    assert_eq!(copy.label, "win rate on Anti-Mage");
    assert_eq!(copy.credit, "Won 10 of 12 on Anti-Mage");
    assert!(!copy.setup.is_empty() && !copy.punch.is_empty());
    let worst = HeroLine {
        hero_id: 14,
        games: 6,
        wins: 2,
    };
    let copy = hero_copy("hero_nemesis", &worst, Some("Pudge"), 3);
    assert_eq!(
        (copy.value.as_str(), copy.credit.as_str()),
        ("33%", "Won 2 of 6 on Pudge")
    );
    for seed in 0..24 {
        for kind in ["hero_best", "hero_nemesis"] {
            // Without a readable hero name, lines that need one are skipped.
            let nameless = hero_copy(kind, &worst, None, seed);
            let text = copy_text(&nameless);
            assert!(!text.contains('{') && !nameless.setup.is_empty(), "{text}");
        }
    }
    assert_eq!(hero_copy("mystery", &best, None, 3), StoryCopy::default());

    let split = HeroYear {
        radiant: (14, 10),
        dire: (8, 3),
        ..HeroYear::default()
    };
    let copy = side_split_copy(&split, 3).expect("a split year");
    assert_eq!(copy.value, "71%");
    assert_eq!(copy.label, "win rate as Radiant");
    assert_eq!(copy.credit, "Radiant 71% · Dire 38%");
    assert!(!copy.setup.is_empty() && !copy.punch.is_empty());
    let even = HeroYear {
        radiant: (14, 7),
        dire: (8, 4),
        ..HeroYear::default()
    };
    assert!(side_split_copy(&even, 3).is_none());
}
