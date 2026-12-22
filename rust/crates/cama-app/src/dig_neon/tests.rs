use std::sync::Arc;

use cama_db::neon_events::NeonEventRepository;

use crate::dig_assets::{MediaFormat, inspect_media};

use super::*;
use crate::neon_degen::{NeonConfig, NeonPlayerNames};

const DISCORD_GIF_LIMIT: usize = 4 * 1_024 * 1_024;

struct NoNames;

impl NeonPlayerNames for NoNames {
    fn cached_display_name(&self, _guild_id: i64, _discord_id: i64) -> Option<String> {
        None
    }
}

fn assert_valid_gif_with_size(gif: &GifAsset, expected_size: (u32, u32)) {
    assert!(!gif.bytes.is_empty());
    assert!(gif.bytes.len() < DISCORD_GIF_LIMIT);
    let info = inspect_media(&gif.bytes).expect("valid GIF header and frame stream");
    assert_eq!(info.format, MediaFormat::Gif);
    assert_eq!((info.width, info.height), expected_size);
    assert!(info.frame_count >= 2);
    assert_eq!(info.frame_count, gif.frame_durations_ms.len());
    assert_eq!(info.frame_durations_ms.last(), Some(&60_000));
    assert_eq!(gif.frame_durations_ms.last(), Some(&60_000));
}

fn assert_valid_gif(gif: &GifAsset) {
    assert_valid_gif_with_size(gif, (400, 300));
}

fn boss_event() -> BossVictory<'static> {
    BossVictory {
        boss_name: "Burrow-King",
        boundary: 100,
        layer_name: "Magma",
        jc_delta: 240,
        gear_drop: false,
        trophy_relic_drop: false,
    }
}

/// A service whose first roll fires or misses.
fn service(fires: bool) -> NeonDegenService {
    let mut neon = NeonDegenService::new(
        NeonConfig::default(),
        NeonEventRepository::new("unused.db"),
        Arc::new(NoNames),
    );
    neon.queue_rolls([if fires { 0.0 } else { 1.0 }]);
    neon
}

fn rare_relic() -> RelicFound<'static> {
    RelicFound {
        relic_name: "Rare Shard",
        rarity: "rare",
        layer_name: "Stone",
    }
}

#[test]
fn test_reveal_victory() {
    assert_valid_gif(&animate_dig_reveal(
        "Magma",
        DigRevealMotion::Victory,
        "THE KING FALLS",
        &["+240 jc"],
        None,
    ));
}

#[test]
fn test_reveal_unearth() {
    assert_valid_gif(&animate_dig_reveal(
        "Crystal",
        DigRevealMotion::Unearth,
        "Crystal Compass",
        &[],
        Some("crystal"),
    ));
}

#[test]
fn test_legendary_relic() {
    assert_valid_gif(&animate_legendary_relic("Ethereal Crown"));
}

#[test]
fn test_cave_in() {
    assert_valid_gif(&animate_cave_in("Stone", 112, 100));
}

#[test]
fn test_pinnacle() {
    assert_valid_gif_with_size(&animate_pinnacle(false), (320, 180));
}

#[test]
fn test_prestige() {
    assert_valid_gif_with_size(&animate_pinnacle(true), (320, 180));
}

#[test]
fn test_pinnacle_and_prestige_playback_contract_is_authored() {
    for (prestige, kind) in [(false, "dig_pinnacle"), (true, "dig_prestige")] {
        let gif = animate_pinnacle(prestige);
        let info = inspect_media(&gif.bytes).expect("inspect Dig endgame GIF");
        assert_eq!(gif.kind, kind);
        assert_eq!((info.width, info.height), (320, 180));
        assert!(
            gif.bytes
                .windows(b"NETSCAPE2.0".len())
                .any(|window| window == b"NETSCAPE2.0"),
            "finite-repeat GIF must carry the Netscape loop extension"
        );
        assert_eq!(info.frame_count, 30);
        assert_eq!(
            info.frame_durations_ms,
            [vec![90; 17], vec![130; 12], vec![60_000]].concat()
        );
    }
}

#[test]
fn test_pinnacle_phase_uses_smoothstep_trajectory_and_staged_copy() {
    let early = dig_pinnacle_phase_state(8, 30, false);
    assert!(
        early.progress < early.linear_progress - 0.05,
        "early phase must ease below linear progress: {early:?}"
    );
    let late = dig_pinnacle_phase_state(22, 30, false);
    assert!(
        late.progress > late.linear_progress + 0.05,
        "late phase must ease above linear progress: {late:?}"
    );

    let first_terminal = dig_pinnacle_phase_state(0, 30, false);
    assert_eq!(first_terminal.progress, 0.0);
    assert_eq!(first_terminal.player_top, 60);
    assert_eq!(first_terminal.glow_center_y, 100);
    assert_eq!(first_terminal.title_stage, DigPinnacleTextStage::Hidden);
    assert_eq!(first_terminal.subtitle_stage, DigPinnacleTextStage::Hidden);
    assert_eq!(dig_pinnacle_glow_band_count(first_terminal.progress), 0);

    let first_prestige = dig_pinnacle_phase_state(0, 30, true);
    assert_eq!(first_prestige.player_top, 90);
    assert_eq!(first_prestige.glow_center_y, 90);
    assert_eq!(first_prestige.title_stage, DigPinnacleTextStage::Hidden);
    assert_eq!(first_prestige.subtitle_stage, DigPinnacleTextStage::Hidden);
    assert_eq!(dig_pinnacle_glow_band_count(first_prestige.progress), 0);

    let mid = dig_pinnacle_phase_state(15, 30, false);
    assert_eq!(mid.title_stage, DigPinnacleTextStage::Dim);
    assert_eq!(mid.subtitle_stage, DigPinnacleTextStage::Dim);
    let final_frame = dig_pinnacle_phase_state(29, 30, false);
    assert_eq!(final_frame.progress, 1.0);
    assert_eq!(final_frame.title_stage, DigPinnacleTextStage::Full);
    assert_eq!(final_frame.subtitle_stage, DigPinnacleTextStage::Full);
}

#[test]
fn test_unknown_layer_does_not_crash() {
    let gif = animate_dig_reveal(
        "Nonexistent Layer",
        DigRevealMotion::Unearth,
        "X",
        &[],
        None,
    );
    assert_eq!(layer_palette("Nonexistent Layer").name, "Dirt");
    assert_valid_gif(&gif);
}

#[test]
fn test_dig_animation_parameters_change_native_seekable_frames() {
    let reveal = animate_dig_reveal(
        "Magma",
        DigRevealMotion::Victory,
        "THE KING FALLS",
        &["+240 jc"],
        None,
    );
    let different_reveal = animate_dig_reveal(
        "Crystal",
        DigRevealMotion::Unearth,
        "Crystal Compass",
        &[],
        Some("crystal"),
    );
    let cave = animate_cave_in("Stone", 112, 100);
    let different_cave = animate_cave_in("Stone", 212, 180);
    let relic = animate_legendary_relic("Ethereal Crown");
    let different_relic = animate_legendary_relic("Forgotten Map");

    assert_valid_gif(&reveal);
    assert_valid_gif(&different_reveal);
    assert_valid_gif(&cave);
    assert_valid_gif(&different_cave);
    assert_valid_gif(&relic);
    assert_valid_gif(&different_relic);
    assert_ne!(reveal.bytes, different_reveal.bytes);
    assert_ne!(cave.bytes, different_cave.bytes);
    assert_ne!(relic.bytes, different_relic.bytes);
    assert!(reveal.bytes.len() > 1_000);
    assert!(cave.bytes.len() > 1_000);
    assert!(relic.bytes.len() > 1_000);
}

#[test]
fn an_event_favours_the_voices_with_an_affinity_for_it() {
    let mut neon = service(true);
    let voices = ["the_damp", "a_drowned_map"];
    for (sample, expected) in [(0.0, "the_damp"), (0.99, "a_drowned_map")] {
        neon.queue_rolls([sample]);
        assert_eq!(pick_dig_voice("cave_in", &mut neon.rolls).key, expected);
        neon.queue_rolls([0.0]);
    }
    neon.queue_rolls([]);
    let mut any = service(false);
    any.queue_rolls([0.0]);
    assert!(!voices.contains(&pick_dig_voice("cave_in", &mut any.rolls).key));
    assert_eq!(any.observed_chances(), &[0.70]);
}

#[test]
fn every_event_has_a_caption_line() {
    let mut rolls = RollSource::seeded(2);
    for event in ["legendary_relic", "does_not_exist"] {
        assert!(!caption_line(event, &mut rolls).is_empty());
    }
}

#[test]
fn test_boss_victory_fires_with_attribution() {
    let mut service = service(true);
    let result = service
        .on_dig_boss_victory(1, 0, boss_event())
        .expect("forced roll fires");
    assert_valid_gif(result.gif_file.as_ref().expect("GIF attached"));
    assert!(
        result
            .text_block
            .as_deref()
            .is_some_and(|text| text.contains('—'))
    );
}

#[test]
fn test_boss_victory_skipped_on_roll_miss() {
    let mut service = service(false);
    assert!(service.on_dig_boss_victory(1, 0, boss_event()).is_none());
}

#[test]
fn boss_chance_scales_from_the_configured_base() {
    for base in [NeonConfig::default().dig_chance, 0.41] {
        let mut neon = service(false);
        neon.config.dig_chance = base;
        assert!(neon.on_dig_boss_victory(1, 0, boss_event()).is_none());
        assert_eq!(
            neon.observed_chances(),
            &[scaled_chance(100.0, base, 0.30, 350.0)]
        );
    }
}

/// The configured chance is used as written, so a value outside 0 to 1 means
/// never or always.
#[test]
fn out_of_range_chances_mean_never_or_always() {
    for (chance, fires) in [
        (-0.1, false),
        (f64::NAN, false),
        (f64::NEG_INFINITY, false),
        (1.2, true),
        (f64::INFINITY, true),
    ] {
        let mut neon = service(true);
        neon.config.dig_chance = chance;
        let result = neon.on_dig_relic_found(1, 0, rare_relic());
        assert_eq!(result.is_some(), fires, "{chance}");
    }
}

#[test]
fn test_disabled_returns_none() {
    let mut service = service(true);
    service.config.enabled = false;
    assert!(service.on_dig_boss_victory(1, 0, boss_event()).is_none());
}

#[test]
fn test_legendary_relic_fires() {
    let mut service = service(true);
    let result = service.on_dig_relic_found(
        1,
        0,
        RelicFound {
            relic_name: "Ethereal Crown",
            rarity: "legendary",
            layer_name: "Abyss",
        },
    );
    assert_valid_gif(
        result
            .and_then(|result| result.gif_file)
            .as_ref()
            .expect("legendary GIF"),
    );
}

#[test]
fn test_common_relic_never_animates() {
    let mut service = service(true);
    assert!(
        service
            .on_dig_relic_found(
                1,
                0,
                RelicFound {
                    relic_name: "Pebble",
                    rarity: "common",
                    layer_name: "Dirt",
                },
            )
            .is_none()
    );
}

#[test]
fn test_cave_in_requires_rollback() {
    let mut service = service(true);
    assert!(service.on_dig_cave_in(1, 0, 100, 100, "Stone").is_none());
    let result = service
        .on_dig_cave_in(1, 0, 120, 100, "Stone")
        .expect("rollback fires");
    assert_valid_gif(result.gif_file.as_ref().expect("cave-in GIF"));
}

#[test]
fn test_prestige_fires() {
    let mut service = service(true);
    let result = service.on_dig_prestige(1, 0).expect("forced roll fires");
    assert_valid_gif_with_size(result.gif_file.as_ref().expect("prestige GIF"), (320, 180));
}

#[test]
fn test_cooldown_blocks_second_fire() {
    let mut service = service(true);
    assert!(service.on_dig_boss_victory(1, 0, boss_event()).is_some());
    assert!(
        service
            .on_dig_relic_found(
                1,
                0,
                RelicFound {
                    relic_name: "Crown",
                    rarity: "legendary",
                    layer_name: "Abyss",
                },
            )
            .is_none()
    );
}
