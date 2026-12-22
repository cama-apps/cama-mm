use crate::registration::InteractionAllowedMentions;
use std::sync::Arc;
use std::time::Duration;

use cama_app::neon_bigwin_media::{BigWinFlavor, BigWinSource};
use cama_app::neon_degen::{GifAsset, NeonConfig, NeonDegenService, NeonResult, ansi_block};

use super::test_desk::{neon_chances, queue_neon_rolls};
use super::{LINE_LIFETIME, NeonDesk};
use crate::test_support::{FastTestDatabase, RecordingDiscord, ScriptedAi, fast_database};

const CHANNEL: u64 = 9;
const GUILD: i64 = 42;
const PLAYER: i64 = 7;
const OTHER_PLAYER: i64 = 8;

struct Fixture {
    _database: FastTestDatabase,
    discord: Arc<RecordingDiscord>,
    desk: NeonDesk,
}

fn fixture(discord: RecordingDiscord, ai: Option<&Arc<ScriptedAi>>) -> Fixture {
    let database = fast_database();
    let discord = Arc::new(discord);
    let desk = NeonDesk::new(
        database.path(),
        NeonConfig::default(),
        discord.clone(),
        ai.map(ScriptedAi::service),
    );
    Fixture {
        _database: database,
        discord,
        desk,
    }
}

impl Fixture {
    fn contents(&self) -> Vec<String> {
        self.discord
            .sent()
            .into_iter()
            .map(|(_, message)| message.response.content)
            .collect()
    }

    fn deleted(&self) -> Vec<(u64, u64)> {
        self.discord
            .deleted
            .lock()
            .expect("deleted messages")
            .clone()
    }
}

fn animated_line() -> NeonResult {
    NeonResult {
        text_block: Some(ansi_block("[LEDGER] +500 JC")),
        gif_file: Some(GifAsset {
            kind: "test",
            bytes: b"GIF89a".to_vec(),
            frame_durations_ms: vec![100],
        }),
    }
}

fn big_win(neon: &mut NeonDegenService, player: i64) -> Option<NeonResult> {
    neon.on_big_win(
        player,
        GUILD,
        BigWinSource::Prediction,
        5_000,
        BigWinFlavor::TopDog,
    )
}

#[tokio::test]
async fn lines_carry_their_animation_and_ping_nobody() {
    let fixture = fixture(RecordingDiscord::default(), None);
    fixture
        .desk
        .post(CHANNEL, GUILD, Some(PLAYER), animated_line())
        .await;

    let sent = fixture.discord.sent();
    let [(channel, message)] = sent.as_slice() else {
        panic!("one line was posted: {sent:?}");
    };
    assert_eq!(*channel, CHANNEL);
    assert_eq!(
        message.response.allowed_mentions,
        InteractionAllowedMentions::None
    );
    assert_eq!(message.response.content, ansi_block("[LEDGER] +500 JC"));
    assert_eq!(message.response.attachments.len(), 1);
    assert_eq!(
        message.response.attachments[0].filename,
        "jopat_terminal.gif"
    );
    assert_eq!(message.response.attachments[0].bytes, b"GIF89a");
}

#[tokio::test]
async fn a_refused_animation_still_leaves_the_text() {
    let fixture = fixture(
        RecordingDiscord {
            refuse_files: true,
            ..RecordingDiscord::default()
        },
        None,
    );
    fixture
        .desk
        .post(CHANNEL, GUILD, Some(PLAYER), animated_line())
        .await;

    let sent = fixture.discord.sent();
    assert_eq!(fixture.contents(), [ansi_block("[LEDGER] +500 JC")]);
    assert!(sent[0].1.response.attachments.is_empty());
}

#[tokio::test(start_paused = true)]
async fn lines_leave_after_a_minute_unless_posted_to_stay() {
    let fixture = fixture(RecordingDiscord::default(), None);
    let line = || NeonResult::text("line");
    fixture
        .desk
        .post_to_stay(CHANNEL, GUILD, Some(PLAYER), line())
        .await;
    fixture
        .desk
        .post(CHANNEL, GUILD, Some(PLAYER), line())
        .await;
    fixture.desk.post_as_written(CHANNEL, line()).await;
    assert_eq!(fixture.contents().len(), 3);

    tokio::time::sleep(LINE_LIFETIME - Duration::from_millis(1)).await;
    assert!(fixture.deleted().is_empty());
    tokio::time::sleep(Duration::from_millis(2)).await;
    assert_eq!(fixture.deleted(), [(CHANNEL, 2), (CHANNEL, 3)]);
}

#[tokio::test]
async fn a_model_rewords_lines_without_holding_up_the_caller() {
    let ai = ScriptedAi::held("[10:00:00.001] STATUS: SOLVENT");
    let fixture = fixture(RecordingDiscord::default(), Some(&ai));
    fixture
        .desk
        .post(CHANNEL, GUILD, Some(PLAYER), animated_line())
        .await;
    fixture
        .desk
        .post_as_written(CHANNEL, NeonResult::text("as written"))
        .await;
    assert_eq!(
        fixture.contents(),
        ["as written"],
        "the model still holds the first line"
    );

    ai.release();
    let sent = fixture.discord.wait_for(2).await;
    assert_eq!(
        sent[1].1.response.content,
        ansi_block("[10:00:00.001] STATUS: SOLVENT")
    );
    assert_eq!(sent[1].1.response.attachments.len(), 1);
    let requests = ai.requests();
    assert_eq!(
        requests.len(),
        1,
        "a line posted as written is not reworded"
    );
    assert!(
        requests[0].messages[1].content.contains("[LEDGER] +500 JC"),
        "the model rewords the line it was given"
    );
}

#[tokio::test]
async fn a_failing_model_keeps_the_written_line() {
    let ai = ScriptedAi::failing();
    let fixture = fixture(RecordingDiscord::default(), Some(&ai));
    fixture
        .desk
        .post(CHANNEL, GUILD, Some(PLAYER), animated_line())
        .await;
    let sent = fixture.discord.wait_for(1).await;
    assert_eq!(sent[0].1.response.content, ansi_block("[LEDGER] +500 JC"));
}

#[tokio::test]
async fn a_player_waits_out_one_cooldown_across_features() {
    let fixture = fixture(RecordingDiscord::default(), None);
    queue_neon_rolls(&fixture.desk, vec![0.0; 3]).await;
    let desk = &fixture.desk;
    assert!(
        desk.fire(Some(CHANNEL), GUILD, Some(PLAYER), |neon| {
            neon.on_lobby_join(PLAYER, GUILD, "Player", 7)
        })
        .await
    );
    assert!(
        !desk
            .fire(Some(CHANNEL), GUILD, Some(PLAYER), |neon| {
                big_win(neon, PLAYER)
            })
            .await,
        "a win right after the lobby line stays silent"
    );
    assert!(
        desk.fire(Some(CHANNEL), GUILD, Some(OTHER_PLAYER), |neon| {
            big_win(neon, OTHER_PLAYER)
        })
        .await
    );
    assert_eq!(fixture.contents().len(), 2);
}

#[tokio::test]
async fn nothing_is_rolled_without_a_channel() {
    let fixture = fixture(RecordingDiscord::default(), None);
    let fired = fixture
        .desk
        .fire(None, GUILD, Some(PLAYER), |neon| big_win(neon, PLAYER))
        .await;
    assert!(!fired);
    assert!(neon_chances(&fixture.desk).await.is_empty());
}

#[tokio::test]
async fn an_event_is_claimed_once_per_player_and_guild() {
    let fixture = fixture(RecordingDiscord::default(), None);
    let desk = &fixture.desk;
    let event = || "dig:1:neon".to_owned();
    assert_eq!(desk.is_claimed(PLAYER, GUILD, event()).await, Ok(false));
    assert_eq!(desk.claim(PLAYER, GUILD, event(), 25).await, Ok(true));
    assert_eq!(desk.claim(PLAYER, GUILD, event(), 25).await, Ok(false));
    assert_eq!(desk.is_claimed(PLAYER, GUILD, event()).await, Ok(true));
    assert_eq!(desk.claim(PLAYER, GUILD + 1, event(), 25).await, Ok(true));
}
