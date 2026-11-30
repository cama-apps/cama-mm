use super::*;
use cama_app::service_container::{ServiceContainer, ServiceContainerOptions};
use cama_app::trivia_questions::{AbilityData, HeroData, ItemData};
use rusqlite::{Connection, params};
use tempfile::TempDir;

use crate::registration::{InteractionResponseError, Registry};
use crate::test_support::initialize_test_database as initialize_or_migrate;

const FLOW_GUILD: i64 = 91_001;
const FLOW_CHANNEL: i64 = 91_002;
const FLOW_USER: i64 = 91_003;

struct MigratedFixture {
    _directory: TempDir,
    path: std::path::PathBuf,
}

impl MigratedFixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("database directory");
        let path = directory.path().join("cama.db");
        initialize_or_migrate(&path).expect("migrate temporary database");
        let connection = Connection::open(&path).expect("open migrated database");
        connection
            .pragma_update(None, "foreign_keys", false)
            .expect("match production SQLite foreign-key mode");
        connection
            .execute(
                "INSERT INTO players (
                     discord_id, guild_id, discord_username,
                     jopacoin_balance, lowest_balance_ever
                 ) VALUES (?1, ?2, 'trivia-flow', 3, 3)",
                params![FLOW_USER, FLOW_GUILD],
            )
            .expect("seed registered player");
        let now = unix_timestamp().expect("fixture timestamp");
        connection
            .execute(
                "INSERT INTO pets (
                     discord_id, guild_id, name, species, adopted_at, hatched_at,
                     adopt_fee, last_fed_at, hunger_at_last_fed,
                     evolution_started_at, evolution_due_at
                 ) VALUES (?1, ?2, 'Quizcamel', 'camel', ?3, ?3, 0, ?3, 100, ?3, ?4)",
                params![FLOW_USER, FLOW_GUILD, now - 60, now + 604_800],
            )
            .expect("seed upbringing pet");
        Self {
            _directory: directory,
            path,
        }
    }

    fn connection(&self) -> Connection {
        let connection = Connection::open(&self.path).expect("open migrated database");
        connection
            .pragma_update(None, "foreign_keys", false)
            .expect("match production SQLite foreign-key mode");
        connection
    }

    fn balance(&self) -> i64 {
        self.connection()
            .query_row(
                "SELECT jopacoin_balance FROM players
                 WHERE discord_id = ?1 AND guild_id = ?2",
                params![FLOW_USER, FLOW_GUILD],
                |row| row.get(0),
            )
            .expect("read trivia player balance")
    }

    fn vanity_tax(&self) -> Arc<PersistentVanityTaxService> {
        self.vanity_tax_at_rate(ServiceContainerOptions::default().vanity_tax_rate)
    }

    /// A trivia streak bonus is one or two JC, so the production ten percent
    /// rate truncates to zero. Profit-tax tests raise the rate instead of
    /// inflating the bonus, which mana effects would make date-dependent.
    fn vanity_tax_at_rate(&self, rate: f64) -> Arc<PersistentVanityTaxService> {
        let mut container = ServiceContainer::new(
            &self.path,
            ServiceContainerOptions {
                vanity_tax_rate: rate,
                ..ServiceContainerOptions::default()
            },
        );
        container.initialize();
        Arc::clone(
            &container
                .components()
                .expect("resolve service container")
                .vanity_tax_service,
        )
    }
}

#[derive(Default)]
struct FlowDiscord {
    edits: Mutex<Vec<(u64, u64, InteractionResponse)>>,
    deletes: Mutex<Vec<(u64, u64)>>,
}

#[async_trait]
impl TriviaDiscordPort for FlowDiscord {
    async fn trivia_channel_is_gamba(
        &self,
        guild_id: i64,
        channel_id: i64,
    ) -> Result<bool, String> {
        Ok(guild_id == FLOW_GUILD && channel_id == FLOW_CHANNEL)
    }

    async fn trivia_user_avatar_url(
        &self,
        user_id: i64,
        guild_id: i64,
    ) -> Result<Option<String>, String> {
        assert_eq!(guild_id, FLOW_GUILD);
        Ok((user_id == FLOW_USER).then(|| "https://cdn.invalid/avatar.png".to_owned()))
    }

    async fn edit_trivia_message(
        &self,
        channel_id: u64,
        message_id: u64,
        response: InteractionResponse,
    ) -> Result<(), InteractionResponseError> {
        self.edits
            .lock()
            .expect("discord edits")
            .push((channel_id, message_id, response));
        Ok(())
    }

    async fn delete_trivia_message(&self, channel_id: u64, message_id: u64) -> Result<(), String> {
        self.deletes
            .lock()
            .expect("discord deletes")
            .push((channel_id, message_id));
        Ok(())
    }
}

#[derive(Default)]
struct FlowResponses {
    immediate: Mutex<Vec<InteractionResponse>>,
    deferred: Mutex<Vec<bool>>,
    followups: Mutex<Vec<InteractionResponse>>,
    updates: Mutex<Vec<InteractionResponse>>,
    receipt: Option<InteractionMessageReceipt>,
    update_status_code: Option<u16>,
}

impl FlowResponses {
    fn with_receipt(message_id: u64) -> Self {
        Self {
            receipt: Some(InteractionMessageReceipt {
                message_id,
                channel_id: FLOW_CHANNEL as u64,
                delivery: crate::registration::InteractionMessageDelivery::InteractionFollowup,
            }),
            ..Self::default()
        }
    }

    fn with_receipt_and_update_status(message_id: u64, status_code: u16) -> Self {
        Self {
            update_status_code: Some(status_code),
            ..Self::with_receipt(message_id)
        }
    }
}

#[async_trait]
impl InteractionResponder for FlowResponses {
    async fn respond(&self, response: InteractionResponse) -> Result<(), InteractionResponseError> {
        self.immediate
            .lock()
            .expect("immediate responses")
            .push(response);
        Ok(())
    }

    async fn defer(&self, ephemeral: bool) -> Result<(), InteractionResponseError> {
        self.deferred
            .lock()
            .expect("deferred responses")
            .push(ephemeral);
        Ok(())
    }

    async fn followup(
        &self,
        response: InteractionResponse,
    ) -> Result<(), InteractionResponseError> {
        self.followups
            .lock()
            .expect("follow-up responses")
            .push(response);
        Ok(())
    }

    async fn followup_with_receipt(
        &self,
        response: InteractionResponse,
    ) -> Result<Option<InteractionMessageReceipt>, InteractionResponseError> {
        self.followup(response).await?;
        Ok(self.receipt)
    }

    async fn update(&self, response: InteractionResponse) -> Result<(), InteractionResponseError> {
        self.updates
            .lock()
            .expect("updated responses")
            .push(response);
        self.update_status_code.map_or(Ok(()), |status_code| {
            Err(InteractionResponseError::with_status_code(
                "simulated Discord edit response",
                Some(status_code),
            ))
        })
    }
}

struct UnusedMemberSource;

#[async_trait]
impl crate::gateway_events::GuildMemberPageSource for UnusedMemberSource {
    async fn fetch_page(
        &self,
        _guild_id: u64,
        _after: Option<u64>,
        _limit: u64,
    ) -> Result<Vec<crate::gateway_events::GatewayMember>, String> {
        Ok(Vec::new())
    }
}

fn sample_question() -> TriviaQuestion {
    TriviaQuestion {
        text: "Who is this hero?".to_owned(),
        options: vec![
            "Anti-Mage".to_owned(),
            "Axe".to_owned(),
            "Bane".to_owned(),
            "Chen".to_owned(),
        ],
        correct_index: 0,
        difficulty: cama_app::trivia_questions::Difficulty::Easy,
        image_url: Some("https://cdn.invalid/antimage.png".to_owned()),
        category: "hero_image",
        explanation: Some("He hates magic.".to_owned()),
    }
}

fn flow_config() -> ApplicationConfig {
    ApplicationConfig::from_lookup(|key| match key {
        "DISCORD_BOT_TOKEN" => Some("test-token".to_owned()),
        "ECONOMY_EVENTS_ENABLED" => Some("false".to_owned()),
        "TRIVIA_ANSWER_TIMEOUT_SECONDS" => Some("300".to_owned()),
        _ => None,
    })
    .expect("trivia flow configuration")
}

fn flow_catalog(cache_root: &Path) -> TriviaCatalog {
    let heroes = (0..8)
        .map(|index| HeroData {
            id: index + 1,
            localized_name: format!("Hero {index}"),
            primary_attribute: Some(
                ["strength", "agility", "intelligence", "universal"]
                    [usize::try_from(index).expect("small hero index") % 4]
                    .to_owned(),
            ),
            is_melee: index < 4,
            image_url: Some(format!(
                "https://cdn.invalid/apps/dota_react/heroes/hero{index}.png"
            )),
            ..HeroData::default()
        })
        .collect::<Vec<_>>();
    let abilities = (0..4)
        .map(|index| AbilityData {
            localized_name: format!("Spell {index}"),
            hero_id: Some(index + 1),
            hero_name: Some(format!("Hero {index}")),
            damage_type: Some(
                ["magical", "physical", "pure", "magical"][index as usize].to_owned(),
            ),
            damage: Some("100".to_owned()),
            icon_url: Some(format!(
                "https://cdn.invalid/apps/dota_react/abilities/spell{index}.png"
            )),
            ..AbilityData::default()
        })
        .collect::<Vec<_>>();
    let mut items = (0..4)
        .map(|index| ItemData {
            localized_name: format!("Shop Item {index}"),
            cost: Some(100 + index * 100),
            icon_url: Some(format!(
                "https://cdn.invalid/apps/dota_react/items/shop{index}.png"
            )),
            ..ItemData::default()
        })
        .collect::<Vec<_>>();
    items.extend((0..4).map(|index| ItemData {
        localized_name: format!("Neutral Item {index}"),
        neutral_tier: Some(index + 1),
        icon_url: Some(format!(
            "https://cdn.invalid/apps/dota_react/items/neutral{index}.png"
        )),
        ..ItemData::default()
    }));
    for relative in heroes
        .iter()
        .filter_map(|hero| hero.image_url.as_deref())
        .chain(
            abilities
                .iter()
                .filter_map(|ability| ability.icon_url.as_deref()),
        )
        .chain(items.iter().filter_map(|item| item.icon_url.as_deref()))
        .filter_map(|url| url.split_once("dota_react/").map(|(_, path)| path))
    {
        let path = cache_root.join(relative);
        std::fs::create_dir_all(path.parent().expect("cache parent")).expect("create cache path");
        // The cache only serves complete images, so seed a real (1x1) PNG.
        let png =
            cama_app::pet_assets::RasterImage::new(1, 1, cama_app::pet_assets::Rgba(0, 0, 0, 255))
                .encode_png();
        std::fs::write(path, png).expect("seed cached image");
    }
    TriviaCatalog {
        heroes,
        abilities,
        items,
        voicelines: Vec::new(),
    }
}

fn flow_registry(provider: &TriviaRegistrationProvider) -> Registry {
    let mut builder = RegistryBuilder::default();
    builder
        .add_provider(provider)
        .expect("register trivia provider");
    builder.build()
}

fn trivia_command() -> InteractionRequest {
    InteractionRequest::Command {
        interaction_id: 1,
        name: "trivia".to_owned(),
        user_id: FLOW_USER as u64,
        user_display_name: "Trivia Player".to_owned(),
        guild_id: Some(FLOW_GUILD as u64),
        channel_id: Some(FLOW_CHANNEL as u64),
        member_permissions: None,
        options: Vec::new(),
    }
}

#[tokio::test]
async fn trivia_start_schedules_the_opted_in_players_claimed_cooldown() {
    use cama_app::reminders::{GuildId, ReminderKind, ReminderTaskKey, UserId};
    for is_admin in [false, true] {
        let fixture = MigratedFixture::new();
        fixture.connection().execute(
            "INSERT INTO reminder_preferences(discord_id,guild_id,trivia_enabled,updated_at) VALUES (?1,?2,1,0)",
            (FLOW_USER,FLOW_GUILD),
        ).unwrap();
        let config = flow_config();
        let hooks = crate::ReminderRegistrationProvider::new(
            &fixture.path,
            &config,
            Arc::new(crate::SerenityDiscordTransport::new()),
        )
        .hooks();
        let cache = tempfile::tempdir().unwrap();
        let provider = TriviaRegistrationProvider::from_catalog(
            &fixture.path,
            flow_catalog(cache.path()),
            TriviaImageCache::new(cache.path()).unwrap(),
            &config,
            fixture.vanity_tax(),
            Arc::new(FlowDiscord::default()),
            Some(hooks.clone()),
        )
        .unwrap();
        let mut command = trivia_command();
        if is_admin
            && let InteractionRequest::Command {
                member_permissions, ..
            } = &mut command
        {
            *member_permissions = Some(ADMINISTRATOR_PERMISSION);
        }
        flow_registry(&provider)
            .command_handler("trivia")
            .unwrap()
            .handle(command, Arc::new(FlowResponses::with_receipt(500)))
            .await
            .unwrap();
        let claimed = provider
            .handler
            .state
            .trivia
            .get_last_trivia_session(FLOW_USER, Some(FLOW_GUILD))
            .unwrap();
        assert_eq!(claimed.is_some(), !is_admin);
        let scheduled = hooks
            .test_task_snapshot(ReminderTaskKey::new(
                UserId::new(FLOW_USER),
                GuildId::new(FLOW_GUILD),
                ReminderKind::Trivia,
            ))
            .unwrap();
        assert_eq!(
            scheduled.map(|task| task.due_at),
            claimed.map(|now| now + config.values.trivia_cooldown_seconds)
        );
    }
}

fn trivia_component(interaction_id: u64, question: i64, choice: usize) -> InteractionRequest {
    InteractionRequest::Component {
        interaction_id,
        custom_id: format!("trivia_{FLOW_USER}_{question}_{choice}"),
        user_id: FLOW_USER as u64,
        user_display_name: "Trivia Player".to_owned(),
        guild_id: Some(FLOW_GUILD as u64),
        channel_id: Some(FLOW_CHANNEL as u64),
        member_permissions: None,
        values: Vec::new(),
    }
}

#[test]
fn component_ids_preserve_python_shape() {
    assert!(matches!(
        parse_component_id("trivia_42_7_3"),
        Ok(ParsedComponentId {
            user_id: 42,
            question_number: 7,
            choice: 3,
        })
    ));
    assert!(parse_component_id("trivia_42_0_0").is_err());
    assert!(parse_component_id("trivia_42_7_4").is_err());
}

#[test]
fn payout_breakpoints_match_python() {
    assert_eq!(streak_bonus_for_streak(1), 0);
    assert_eq!(streak_bonus_for_streak(3), 1);
    assert_eq!(streak_bonus_for_streak(6), 1);
    assert_eq!(streak_bonus_for_streak(10), 2);
    assert_eq!(streak_bonus_for_streak(14), 1);
}

#[test]
fn pacific_mana_day_rolls_at_four_even_across_dst() {
    let before = chrono::DateTime::parse_from_rfc3339("2026-07-18T10:59:00Z")
        .expect("valid timestamp")
        .timestamp();
    let after = chrono::DateTime::parse_from_rfc3339("2026-07-18T11:00:00Z")
        .expect("valid timestamp")
        .timestamp();
    assert_eq!(pacific_mana_day(before).as_deref(), Ok("2026-07-17"));
    assert_eq!(pacific_mana_day(after).as_deref(), Ok("2026-07-18"));
}

#[test]
fn question_response_preserves_embed_media_and_two_by_two_component_contract() {
    let prepared = PreparedRuntimeQuestion {
        question: sample_question(),
        image: Some(CachedTriviaImage {
            filename: "antimage.png".to_owned(),
            bytes: vec![1, 2, 3],
        }),
    };
    let response = question_response(
        &prepared,
        7,
        6,
        8,
        "Magina",
        Some("https://cdn.invalid/avatar.png"),
        Duration::from_secs(15),
        42,
    );
    assert_eq!(response.attachments.len(), 1);
    assert_eq!(response.attachments[0].filename, "antimage.png");
    assert_eq!(response.components.len(), 2);
    assert_eq!(response.components[0].buttons.len(), 2);
    assert_eq!(response.components[1].buttons.len(), 2);
    assert_eq!(response.components[0].buttons[0].custom_id, "trivia_42_7_0");
    assert_eq!(response.components[1].buttons[1].custom_id, "trivia_42_7_3");
    let embed = &response.embeds[0];
    assert_eq!(embed.title.as_deref(), Some("Dota 2 Trivia — Question 7"));
    assert_eq!(embed.author_name.as_deref(), Some("Magina"));
    assert_eq!(
        embed.author_icon_url.as_deref(),
        Some("https://cdn.invalid/avatar.png")
    );
    assert_eq!(
        embed.thumbnail_url.as_deref(),
        Some("attachment://antimage.png")
    );
    assert_eq!(
        embed.footer.as_deref(),
        Some("Streak: 6 | Difficulty: Easy | JC earned: 8 | 15s to answer")
    );
}

#[test]
fn terminal_responses_clear_components_and_attachments() {
    let snapshot = SessionSnapshot {
        user_id: 42,
        guild_id: 9,
        user_display_name: "Magina".to_owned(),
        user_avatar_url: None,
        streak: 5,
        total_jc: 6,
        recent_categories: vec!["hero_image"],
        current: LiveQuestion {
            question: sample_question(),
            number: 6,
            message: None,
        },
        previous_message: None,
    };
    for response in [
        correct_response(&snapshot, 1),
        game_over_response(&snapshot, false),
        game_over_response(&snapshot, true),
    ] {
        assert!(response.components.is_empty());
        assert!(response.attachments.is_empty());
    }
    let wrong = game_over_response(&snapshot, false);
    assert_eq!(
        wrong.embeds[0].description.as_deref(),
        Some("The correct answer was: **A.** Anti-Mage\n\n*He hates magic.*")
    );
}

#[tokio::test]
async fn ready_observer_retains_one_background_warm_and_returns_immediately() {
    let cache_dir = tempfile::tempdir().expect("cache directory");
    let observer = TriviaImageCacheWarmObserver {
        catalog: Arc::new(TriviaCatalog::default()),
        image_cache: Arc::new(TriviaImageCache::new(cache_dir.path()).expect("cache")),
        task: Mutex::new(None),
    };
    let context = ReadyRecoveryContext::new(vec![9, 10], Arc::new(UnusedMemberSource));
    let report = observer.ready_recovery(context.clone()).await;
    assert_eq!(report.observer, CACHE_OBSERVER_NAME);
    assert_eq!(report.guilds_attempted, 2);
    assert!(report.failures.is_empty());
    assert!(observer.task.lock().expect("task lock").is_some());

    let reconnect = observer.ready_recovery(context).await;
    assert_eq!(reconnect.observer, CACHE_OBSERVER_NAME);
    assert_eq!(reconnect.guilds_attempted, 2);
}

#[tokio::test]
async fn migrated_provider_runs_command_correct_answer_and_game_over_with_sqlite_effects() {
    let fixture = MigratedFixture::new();
    let cache = tempfile::tempdir().expect("trivia cache directory");
    let discord = Arc::new(FlowDiscord::default());
    let provider = TriviaRegistrationProvider::from_catalog(
        &fixture.path,
        flow_catalog(cache.path()),
        TriviaImageCache::new(cache.path()).expect("image cache"),
        &flow_config(),
        fixture.vanity_tax(),
        discord,
        None,
    )
    .expect("construct production trivia provider");
    let registry = flow_registry(&provider);
    assert_eq!(
        registry
            .commands()
            .map(|command| command.name.as_str())
            .collect::<Vec<_>>(),
        ["trivia", "trivia-reset-cooldown"]
    );
    assert_eq!(registry.component_routes()[0].custom_id_prefix, "trivia_");

    let command_responses = Arc::new(FlowResponses::with_receipt(500));
    registry
        .command_handler("trivia")
        .expect("trivia command handler")
        .handle(trivia_command(), command_responses.clone())
        .await
        .expect("start trivia command");
    assert_eq!(
        *command_responses.deferred.lock().expect("command deferral"),
        [false]
    );
    let first_question_has_image = provider
        .handler
        .state
        .sessions_lock()
        .expect("first session")
        .get(&(FLOW_USER, FLOW_GUILD))
        .expect("active first question")
        .current
        .question
        .image_url
        .is_some();
    {
        let command_followups = command_responses
            .followups
            .lock()
            .expect("command follow-ups");
        assert_eq!(command_followups.len(), 1);
        assert_eq!(command_followups[0].components.len(), 2);
        assert_eq!(
            command_followups[0].attachments.len(),
            usize::from(first_question_has_image)
        );
    }

    let first_correct = provider
        .handler
        .state
        .sessions_lock()
        .expect("first session")
        .get(&(FLOW_USER, FLOW_GUILD))
        .expect("active first question")
        .current
        .question
        .correct_index;
    // Python treats a deleted current message as settled and continues the
    // session. Exercise the production handler's status-aware 404 branch.
    let correct_responses = Arc::new(FlowResponses::with_receipt_and_update_status(501, 404));
    registry
        .component_handler(&format!("trivia_{FLOW_USER}_1_{first_correct}"))
        .expect("persistent trivia component handler")
        .handle(
            trivia_component(2, 1, first_correct),
            correct_responses.clone(),
        )
        .await
        .expect("settle correct answer");
    assert_eq!(fixture.balance(), 4);
    {
        let correct_updates = correct_responses.updates.lock().expect("correct updates");
        assert_eq!(correct_updates.len(), 1);
        assert_eq!(
            correct_updates[0].embeds[0].title.as_deref(),
            Some("Question 1 — Correct! +1 <:jopacoin:954159801049440297>")
        );
        assert!(correct_updates[0].components.is_empty());
        assert!(correct_updates[0].attachments.is_empty());
    }
    assert_eq!(
        correct_responses
            .followups
            .lock()
            .expect("next question")
            .len(),
        1
    );

    let second_correct = provider
        .handler
        .state
        .sessions_lock()
        .expect("second session")
        .get(&(FLOW_USER, FLOW_GUILD))
        .expect("active second question")
        .current
        .question
        .correct_index;
    let wrong_choice = (second_correct + 1) % 4;
    let wrong_responses = Arc::new(FlowResponses::default());
    registry
        .component_handler(&format!("trivia_{FLOW_USER}_2_{wrong_choice}"))
        .expect("persistent trivia component handler")
        .handle(
            trivia_component(3, 2, wrong_choice),
            wrong_responses.clone(),
        )
        .await
        .expect("settle wrong answer");
    let wrong_updates = wrong_responses.updates.lock().expect("wrong update");
    assert_eq!(wrong_updates.len(), 1);
    assert_eq!(
        wrong_updates[0].embeds[0].title.as_deref(),
        Some("Question 2 — Wrong!")
    );
    assert!(wrong_updates[0].components.is_empty());
    drop(wrong_updates);
    assert!(
        !provider
            .handler
            .state
            .session_is_active(FLOW_USER, FLOW_GUILD)
            .expect("session state")
    );

    let connection = fixture.connection();
    let cooldown: Option<i64> = connection
        .query_row(
            "SELECT last_trivia_session FROM players
             WHERE discord_id = ?1 AND guild_id = ?2",
            params![FLOW_USER, FLOW_GUILD],
            |row| row.get(0),
        )
        .expect("read claimed cooldown");
    assert!(cooldown.is_some());
    let session: (i64, i64) = connection
        .query_row(
            "SELECT streak, jc_earned FROM trivia_sessions
             WHERE discord_id = ?1 AND guild_id = ?2",
            params![FLOW_USER, FLOW_GUILD],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read completed trivia session");
    assert_eq!(session, (1, 1));
    let ledger: (i64, String, i64, String, String) = connection
        .query_row(
            "SELECT delta, source, actor_id, related_type, related_id
             FROM economy_ledger_entries
             WHERE guild_id = ?1 AND account_id = ?2 AND source = 'trivia'",
            params![FLOW_GUILD, FLOW_USER],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .expect("read trivia reward ledger entry");
    assert_eq!(
        ledger,
        (
            1,
            "trivia".to_owned(),
            FLOW_USER,
            "trivia_answer".to_owned(),
            "1".to_owned(),
        )
    );
    let contexts: i64 = connection
        .query_row("SELECT COUNT(*) FROM economy_ledger_context", [], |row| {
            row.get(0)
        })
        .expect("read cleared ledger context");
    assert_eq!(contexts, 0);
    let pet_activity: (i64, String, Option<String>) = connection
        .query_row(
            "SELECT score, first_source_key, second_source_key
             FROM pet_evolution_daily
             WHERE guild_id = ?1 AND instinct = 'wisdom'",
            params![FLOW_GUILD],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read trivia pet activity");
    assert_eq!(
        pet_activity,
        (
            3,
            "trivia-answer:2".to_owned(),
            Some("trivia-answer:3".to_owned()),
        )
    );
}

#[tokio::test]
async fn classic_trivia_restart_drops_ephemeral_session_but_preserves_economic_state() {
    let fixture = MigratedFixture::new();
    let cache = tempfile::tempdir().expect("trivia cache directory");
    let catalog = flow_catalog(cache.path());
    let vanity_tax = fixture.vanity_tax();

    // Python-equivalent restart contract: the active classic Trivia question,
    // rendered view, streak, and timeout are process-local. SQLite remains
    // authoritative for cooldown claims, settled answer balance/ledger writes,
    // and completed leaderboard sessions.
    let first_correct = {
        let provider = TriviaRegistrationProvider::from_catalog(
            &fixture.path,
            catalog.clone(),
            TriviaImageCache::new(cache.path()).expect("image cache"),
            &flow_config(),
            Arc::clone(&vanity_tax),
            Arc::new(FlowDiscord::default()),
            None,
        )
        .expect("construct pre-restart trivia provider");
        let registry = flow_registry(&provider);
        let command_responses = Arc::new(FlowResponses::with_receipt(700));
        registry
            .command_handler("trivia")
            .expect("trivia command handler")
            .handle(trivia_command(), command_responses)
            .await
            .expect("start pre-restart trivia command");

        let first_correct = provider
            .handler
            .state
            .sessions_lock()
            .expect("pre-restart session")
            .get(&(FLOW_USER, FLOW_GUILD))
            .expect("active pre-restart question")
            .current
            .question
            .correct_index;
        let answer_responses = Arc::new(FlowResponses::with_receipt(701));
        registry
            .component_handler(&format!("trivia_{FLOW_USER}_1_{first_correct}"))
            .expect("pre-restart trivia component handler")
            .handle(trivia_component(702, 1, first_correct), answer_responses)
            .await
            .expect("settle pre-restart correct answer");
        assert_eq!(fixture.balance(), 4);
        assert!(
            provider
                .handler
                .state
                .session_is_active(FLOW_USER, FLOW_GUILD)
                .expect("pre-restart session state")
        );
        first_correct
    };

    let before_restart = fixture.connection();
    let cooldown: Option<i64> = before_restart
        .query_row(
            "SELECT last_trivia_session FROM players
             WHERE discord_id = ?1 AND guild_id = ?2",
            params![FLOW_USER, FLOW_GUILD],
            |row| row.get(0),
        )
        .expect("read pre-restart cooldown");
    assert!(cooldown.is_some(), "the start claim must survive restart");
    let ledger_count: i64 = before_restart
        .query_row(
            "SELECT COUNT(*) FROM economy_ledger_entries
             WHERE guild_id = ?1 AND account_id = ?2 AND source = 'trivia'",
            params![FLOW_GUILD, FLOW_USER],
            |row| row.get(0),
        )
        .expect("count pre-restart trivia ledger entries");
    assert_eq!(ledger_count, 1);
    let unfinished_sessions: i64 = before_restart
        .query_row(
            "SELECT COUNT(*) FROM trivia_sessions
             WHERE discord_id = ?1 AND guild_id = ?2",
            params![FLOW_USER, FLOW_GUILD],
            |row| row.get(0),
        )
        .expect("count unfinished trivia leaderboard rows");
    assert_eq!(unfinished_sessions, 0);

    let provider = TriviaRegistrationProvider::from_catalog(
        &fixture.path,
        catalog,
        TriviaImageCache::new(cache.path()).expect("restarted image cache"),
        &flow_config(),
        vanity_tax,
        Arc::new(FlowDiscord::default()),
        None,
    )
    .expect("construct restarted trivia provider");
    assert!(
        !provider
            .handler
            .state
            .session_is_active(FLOW_USER, FLOW_GUILD)
            .expect("restarted session state")
    );

    let registry = flow_registry(&provider);
    let stale_responses = Arc::new(FlowResponses::default());
    registry
        .component_handler(&format!("trivia_{FLOW_USER}_1_{first_correct}"))
        .expect("restarted trivia component handler")
        .handle(
            trivia_component(703, 1, first_correct),
            stale_responses.clone(),
        )
        .await
        .expect("reject stale pre-restart component");
    let immediate = stale_responses.immediate.lock().expect("stale response");
    assert_eq!(immediate.len(), 1);
    assert_eq!(
        immediate[0].content,
        "This trivia question is no longer active."
    );
    assert!(immediate[0].ephemeral);
    drop(immediate);

    let after_restart = fixture.connection();
    let balance: i64 = after_restart
        .query_row(
            "SELECT jopacoin_balance FROM players
             WHERE discord_id = ?1 AND guild_id = ?2",
            params![FLOW_USER, FLOW_GUILD],
            |row| row.get(0),
        )
        .expect("read post-restart balance");
    assert_eq!(balance, 4, "settled answer reward must survive restart");
    let remaining_ledger_count: i64 = after_restart
        .query_row(
            "SELECT COUNT(*) FROM economy_ledger_entries
             WHERE guild_id = ?1 AND account_id = ?2 AND source = 'trivia'",
            params![FLOW_GUILD, FLOW_USER],
            |row| row.get(0),
        )
        .expect("count post-restart trivia ledger entries");
    assert_eq!(remaining_ledger_count, ledger_count);
    let remaining_cooldown: Option<i64> = after_restart
        .query_row(
            "SELECT last_trivia_session FROM players
             WHERE discord_id = ?1 AND guild_id = ?2",
            params![FLOW_USER, FLOW_GUILD],
            |row| row.get(0),
        )
        .expect("read post-restart cooldown");
    assert_eq!(remaining_cooldown, cooldown);
    let leaderboard_rows: i64 = after_restart
        .query_row(
            "SELECT COUNT(*) FROM trivia_sessions
             WHERE discord_id = ?1 AND guild_id = ?2",
            params![FLOW_USER, FLOW_GUILD],
            |row| row.get(0),
        )
        .expect("count post-restart leaderboard rows");
    assert_eq!(leaderboard_rows, 0);
}

#[test]
#[ignore = "requires the pinned Dotabase package asset"]
fn pinned_catalog_constructs_the_full_production_provider() {
    let pinned = std::env::var("CAMA_DOTABASE_TEST_PATH")
        .expect("set CAMA_DOTABASE_TEST_PATH to pinned dotabase.db");
    let fixture = MigratedFixture::new();
    let cache = tempfile::tempdir().expect("trivia cache directory");
    let provider = TriviaRegistrationProvider::from_paths(
        &fixture.path,
        pinned,
        cache.path(),
        &flow_config(),
        fixture.vanity_tax(),
        Arc::new(FlowDiscord::default()),
        None,
    )
    .expect("construct provider from pinned catalog");
    let registry = flow_registry(&provider);
    assert!(registry.command_handler("trivia").is_some());
    assert!(registry.component_handler("trivia_1_1_0").is_some());
}

/// `flow_config` with the low priority profit tax and bankruptcy debuff raised
/// high enough that a three-JC gross reward produces non-zero truncated shares.
/// The vanity rate must match the rate the test's vanity service was built
/// with, as production derives both from `VANITY_TAX_RATE`.
fn taxed_flow_config(
    bankruptcy_penalty_rate_per_game: &str,
    vanity_tax_rate: &str,
) -> ApplicationConfig {
    taxed_flow_config_with_reward(bankruptcy_penalty_rate_per_game, "1", vanity_tax_rate)
}

fn taxed_flow_config_with_reward(
    bankruptcy_penalty_rate_per_game: &str,
    reward_per_question: &str,
    vanity_tax_rate: &str,
) -> ApplicationConfig {
    let bankruptcy_penalty_rate_per_game = bankruptcy_penalty_rate_per_game.to_owned();
    let reward_per_question = reward_per_question.to_owned();
    let vanity_tax_rate = vanity_tax_rate.to_owned();
    ApplicationConfig::from_lookup(|key| match key {
        "VANITY_TAX_RATE" => Some(vanity_tax_rate.clone()),
        "DISCORD_BOT_TOKEN" => Some("test-token".to_owned()),
        "ECONOMY_EVENTS_ENABLED" => Some("false".to_owned()),
        "TRIVIA_ANSWER_TIMEOUT_SECONDS" => Some("300".to_owned()),
        "LOW_PRIORITY_PROFIT_TAX_RATE" => Some("0.5".to_owned()),
        "BANKRUPTCY_PENALTY_RATE_PER_GAME" => Some(bankruptcy_penalty_rate_per_game.clone()),
        "TRIVIA_REWARD_PER_QUESTION" => Some(reward_per_question.clone()),
        _ => None,
    })
    .expect("taxed trivia flow configuration")
}

fn seed_bankruptcy_penalty(fixture: &MigratedFixture, penalty_games_remaining: i64) {
    fixture
        .connection()
        .execute(
            "INSERT INTO bankruptcy_state (discord_id, guild_id, penalty_games_remaining)
             VALUES (?1, ?2, ?3)",
            params![FLOW_USER, FLOW_GUILD, penalty_games_remaining],
        )
        .expect("seed bankruptcy penalty games");
}

fn seed_active_low_priority(fixture: &MigratedFixture) {
    fixture
        .connection()
        .execute(
            "INSERT INTO low_priority_state (
                 discord_id, guild_id, wins_required, wins_remaining, active, set_by
             ) VALUES (?1, ?2, 3, 3, 1, 901)",
            params![FLOW_USER, FLOW_GUILD],
        )
        .expect("seed active low priority state");
}

fn taxed_flow_provider(
    fixture: &MigratedFixture,
    cache_root: &Path,
    config: &ApplicationConfig,
    vanity_tax: Arc<PersistentVanityTaxService>,
) -> TriviaRegistrationProvider {
    TriviaRegistrationProvider::from_catalog(
        &fixture.path,
        flow_catalog(cache_root),
        TriviaImageCache::new(cache_root).expect("image cache"),
        config,
        vanity_tax,
        Arc::new(FlowDiscord::default()),
        None,
    )
    .expect("construct taxed trivia provider")
}

#[test]
fn active_low_priority_taxes_the_whole_trivia_reward() {
    let fixture = MigratedFixture::new();
    let cache = tempfile::tempdir().expect("trivia cache directory");
    let provider = taxed_flow_provider(
        &fixture,
        cache.path(),
        &taxed_flow_config("0.05", "0.1"),
        fixture.vanity_tax(),
    );

    // A ten-answer streak pays a two-JC bonus above the one-JC answer reward.
    let untaxed = provider
        .handler
        .state
        .calculate_and_credit_award(FLOW_USER, FLOW_GUILD, 10, 1);
    assert_eq!(untaxed, 3);
    assert_eq!(fixture.balance(), 6);

    // Half of the three-JC gross truncates to one JC withheld.
    seed_active_low_priority(&fixture);
    let taxed = provider
        .handler
        .state
        .calculate_and_credit_award(FLOW_USER, FLOW_GUILD, 10, 2);
    assert_eq!(taxed, 2);
    assert_eq!(fixture.balance(), 8);
}

#[test]
fn trivia_withholding_applies_to_the_per_question_reward_without_a_streak_bonus() {
    let fixture = MigratedFixture::new();
    // Two outstanding penalty games at 15% per game withhold 30%, so a
    // ten-JC answer reward loses three JC to bankruptcy.
    seed_bankruptcy_penalty(&fixture, 2);
    let cache = tempfile::tempdir().expect("trivia cache directory");
    let vanity_tax = fixture.vanity_tax_at_rate(0.1);
    vanity_tax
        .set_manual_taxation(FLOW_GUILD, FLOW_USER, true, 901)
        .expect("enforce vanity taxation");
    let provider = taxed_flow_provider(
        &fixture,
        cache.path(),
        &taxed_flow_config_with_reward("0.15", "10", "0.1"),
        vanity_tax,
    );

    // Streak 1 pays no bonus: the whole basis is the per-question reward.
    // Bankruptcy withholds 3, vanity 1 and low priority 5 of the same 10 JC.
    seed_active_low_priority(&fixture);
    let award = provider
        .handler
        .state
        .calculate_and_credit_award(FLOW_USER, FLOW_GUILD, 1, 1);
    assert_eq!(award, 1);
    assert_eq!(fixture.balance(), 4);
}

#[test]
fn low_priority_and_vanity_trivia_taxes_bill_the_same_gross_reward() {
    let fixture = MigratedFixture::new();
    let cache = tempfile::tempdir().expect("trivia cache directory");
    let vanity_tax = fixture.vanity_tax_at_rate(0.5);
    vanity_tax
        .set_manual_taxation(FLOW_GUILD, FLOW_USER, true, 901)
        .expect("enforce vanity taxation");
    seed_active_low_priority(&fixture);
    let provider = taxed_flow_provider(
        &fixture,
        cache.path(),
        &taxed_flow_config("0.05", "0.5"),
        vanity_tax,
    );

    // Both taxes take half of the same three-JC gross (one JC each after
    // truncation), leaving one JC. Billing the low priority share on the
    // post-vanity remainder would compound the two shares.
    let award = provider
        .handler
        .state
        .calculate_and_credit_award(FLOW_USER, FLOW_GUILD, 10, 1);
    assert_eq!(award, 1);
    assert_eq!(fixture.balance(), 4);
}

#[test]
fn combined_trivia_withholding_never_exceeds_the_gross_reward() {
    let fixture = MigratedFixture::new();
    seed_bankruptcy_penalty(&fixture, 3);
    let cache = tempfile::tempdir().expect("trivia cache directory");
    let vanity_tax = fixture.vanity_tax_at_rate(0.5);
    vanity_tax
        .set_manual_taxation(FLOW_GUILD, FLOW_USER, true, 901)
        .expect("enforce vanity taxation");
    seed_active_low_priority(&fixture);
    let provider = taxed_flow_provider(
        &fixture,
        cache.path(),
        &taxed_flow_config("0.5", "0.5"),
        vanity_tax,
    );

    // Three outstanding games at 50% per game cap at withholding the whole
    // three-JC gross while both taxes bill one JC each, so the uncapped five
    // JC would turn a correct answer into a charge.
    let award = provider
        .handler
        .state
        .calculate_and_credit_award(FLOW_USER, FLOW_GUILD, 10, 1);
    assert_eq!(award, 0);
    assert_eq!(fixture.balance(), 3);
}

/// A gamba lookup with a fixed answer that counts how often it was asked.
struct GambaLookupDiscord {
    answer: Result<bool, String>,
    lookups: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl TriviaDiscordPort for GambaLookupDiscord {
    async fn trivia_channel_is_gamba(
        &self,
        _guild_id: i64,
        _channel_id: i64,
    ) -> Result<bool, String> {
        self.lookups
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.answer.clone()
    }

    async fn trivia_user_avatar_url(
        &self,
        _user_id: i64,
        _guild_id: i64,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    async fn edit_trivia_message(
        &self,
        _channel_id: u64,
        _message_id: u64,
        _response: InteractionResponse,
    ) -> Result<(), InteractionResponseError> {
        Ok(())
    }

    async fn delete_trivia_message(
        &self,
        _channel_id: u64,
        _message_id: u64,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Records how many gamba lookups had run when the command was deferred.
struct LookupOrderResponses {
    inner: FlowResponses,
    discord: Arc<GambaLookupDiscord>,
    lookups_at_defer: Mutex<Vec<usize>>,
}

#[async_trait]
impl InteractionResponder for LookupOrderResponses {
    async fn respond(&self, response: InteractionResponse) -> Result<(), InteractionResponseError> {
        self.inner.respond(response).await
    }

    async fn defer(&self, ephemeral: bool) -> Result<(), InteractionResponseError> {
        self.lookups_at_defer
            .lock()
            .expect("lookups at defer")
            .push(
                self.discord
                    .lookups
                    .load(std::sync::atomic::Ordering::SeqCst),
            );
        self.inner.defer(ephemeral).await
    }

    async fn followup(
        &self,
        response: InteractionResponse,
    ) -> Result<(), InteractionResponseError> {
        self.inner.followup(response).await
    }
}

async fn run_trivia_with_gamba_answer(
    fixture: &MigratedFixture,
    answer: Result<bool, String>,
) -> (Arc<LookupOrderResponses>, Result<(), String>) {
    let cache = tempfile::tempdir().expect("trivia cache directory");
    let discord = Arc::new(GambaLookupDiscord {
        answer,
        lookups: std::sync::atomic::AtomicUsize::new(0),
    });
    let provider = TriviaRegistrationProvider::from_catalog(
        &fixture.path,
        flow_catalog(cache.path()),
        TriviaImageCache::new(cache.path()).expect("image cache"),
        &flow_config(),
        fixture.vanity_tax(),
        Arc::clone(&discord) as Arc<dyn TriviaDiscordPort>,
        None,
    )
    .expect("construct trivia provider");
    let responses = Arc::new(LookupOrderResponses {
        inner: FlowResponses::default(),
        discord,
        lookups_at_defer: Mutex::new(Vec::new()),
    });
    let result = flow_registry(&provider)
        .command_handler("trivia")
        .expect("trivia command handler")
        .handle(trivia_command(), responses.clone())
        .await
        .map_err(|error| error.to_string());
    (responses, result)
}

#[tokio::test]
async fn trivia_defers_before_the_gamba_lookup_and_penalty() {
    let fixture = MigratedFixture::new();
    let (responses, result) = run_trivia_with_gamba_answer(&fixture, Ok(false)).await;
    result.expect("wrong-channel rejection");
    assert_eq!(*responses.lookups_at_defer.lock().unwrap(), [0]);
    assert_eq!(*responses.inner.deferred.lock().unwrap(), [false]);
    assert!(responses.inner.immediate.lock().unwrap().is_empty());
    let followups = responses.inner.followups.lock().unwrap();
    assert_eq!(followups.len(), 1);
    assert!(followups[0].ephemeral);
    assert_eq!(followups[0].content, WRONG_CHANNEL_MESSAGE);
    assert_eq!(fixture.balance(), 2);
    let reserve = fixture
        .connection()
        .query_row(
            "SELECT total_collected FROM nonprofit_fund WHERE guild_id=?1",
            [FLOW_GUILD],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(reserve, 1);
}

#[tokio::test]
async fn trivia_gamba_lookup_error_is_a_failure_not_a_penalty() {
    let fixture = MigratedFixture::new();
    let (responses, result) =
        run_trivia_with_gamba_answer(&fixture, Err("channel fetch failed".to_owned())).await;
    assert!(result.is_err());
    assert_eq!(*responses.lookups_at_defer.lock().unwrap(), [0]);
    assert_eq!(*responses.inner.deferred.lock().unwrap(), [false]);
    assert!(responses.inner.immediate.lock().unwrap().is_empty());
    assert!(responses.inner.followups.lock().unwrap().is_empty());
    assert_eq!(fixture.balance(), 3);
}

#[tokio::test]
async fn account_recovery_waits_for_classic_trivia_timeout_to_record_the_streak() {
    let fixture = MigratedFixture::new();
    let cache = tempfile::tempdir().unwrap();
    let provider = TriviaRegistrationProvider::from_catalog(
        &fixture.path,
        flow_catalog(cache.path()),
        TriviaImageCache::new(cache.path()).unwrap(),
        &flow_config(),
        fixture.vanity_tax(),
        Arc::new(FlowDiscord::default()),
        None,
    )
    .unwrap();
    let registry = flow_registry(&provider);
    let recovery = provider.account_transfer_guard();
    let replacement = 97001;

    registry
        .command_handler("trivia")
        .unwrap()
        .handle(trivia_command(), Arc::new(FlowResponses::with_receipt(700)))
        .await
        .unwrap();
    let state = &provider.handler.state;
    let correct = state.sessions_lock().unwrap()[&(FLOW_USER, FLOW_GUILD)]
        .current
        .question
        .correct_index;
    registry
        .component_handler(&format!("trivia_{FLOW_USER}_1_{correct}"))
        .unwrap()
        .handle(
            trivia_component(2, 1, correct),
            Arc::new(FlowResponses::with_receipt(701)),
        )
        .await
        .unwrap();
    assert!(recovery.reserve_transfer(FLOW_USER, replacement).is_none());
    assert!(recovery.reserve_transfer(replacement, FLOW_USER).is_none());
    assert!(
        recovery
            .reserve_transfer(replacement, replacement + 1)
            .is_some()
    );

    Arc::clone(state)
        .timeout_question(FLOW_USER, FLOW_GUILD, 2)
        .await;
    let _reservation = recovery.reserve_transfer(FLOW_USER, replacement).unwrap();
    cama_db::admin::AdminRepository::new(&fixture.path)
        .transfer_account(FLOW_GUILD, FLOW_USER, replacement, "Replacement")
        .unwrap();
    let row: (i64, i64) = fixture
        .connection()
        .query_row("SELECT discord_id,streak FROM trivia_sessions", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(row, (replacement, 1));
    assert!(recovery.player(replacement).try_read_owned().is_err());
}

#[test]
fn render_urls_follow_catalog_hero_slugs() {
    let hero = |image_url: Option<&str>| HeroData {
        image_url: image_url.map(str::to_owned),
        ..HeroData::default()
    };
    let catalog = TriviaCatalog {
        heroes: vec![
            hero(Some(
                "https://cdn.cloudflare.steamstatic.com/apps/dota2/images/dota_react/heroes/queenofpain.png",
            )),
            hero(None),
        ],
        ..TriviaCatalog::default()
    };
    assert_eq!(
        hero_render_urls(&catalog, &hero_render_url),
        BTreeSet::from([
            "https://cdn.cloudflare.steamstatic.com/apps/dota2/videos/dota_react/heroes/renders/queenofpain.png"
                .to_owned()
        ])
    );
}

/// Serves `count` requests with one small PNG each and records their paths,
/// in the order they arrive.
fn recording_image_server(
    count: usize,
) -> (String, Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind image server");
    let base = format!("http://{}", listener.local_addr().expect("server address"));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    let body = cama_app::png_encoder::encode_rgba_png(1, 1, &[255, 0, 0, 255]);
    let handle = std::thread::spawn(move || {
        for _ in 0..count {
            let (mut stream, _) = listener.accept().expect("accept image request");
            let mut request = [0_u8; 4_096];
            let read = stream.read(&mut request).expect("read image request");
            let line = String::from_utf8_lossy(&request[..read]);
            let path = line
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            seen.lock().expect("request log").push(path);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .expect("write image headers");
            stream.write_all(&body).expect("write image body");
        }
    });
    (base, requests, handle)
}

#[test]
fn warm_caches_catalog_art_before_hero_renders() {
    let (base, requests, server) = recording_image_server(2);
    let catalog = TriviaCatalog {
        heroes: vec![HeroData {
            image_url: Some(format!(
                "{base}/apps/dota2/images/dota_react/heroes/queenofpain.png"
            )),
            ..HeroData::default()
        }],
        ..TriviaCatalog::default()
    };
    let render_base = base.clone();
    let render_url = move |slug: &str| {
        format!("{render_base}/apps/dota2/videos/dota_react/heroes/renders/{slug}.png")
    };
    let cache_dir = tempfile::tempdir().expect("cache directory");
    let cache = TriviaImageCache::new(cache_dir.path()).expect("cache");

    let report = warm_image_cache(&cache, &catalog, &render_url).expect("warm the cache");
    server.join().expect("image server");

    assert_eq!((report.newly_cached, report.total_urls), (2, 2));
    assert_eq!(
        *requests.lock().expect("request log"),
        [
            "/apps/dota2/images/dota_react/heroes/queenofpain.png",
            "/apps/dota2/videos/dota_react/heroes/renders/queenofpain.png",
        ]
    );
    assert!(cache_dir.path().join("heroes/queenofpain.png").is_file());
    assert!(
        cache_dir
            .path()
            .join("heroes/renders/queenofpain.png")
            .is_file()
    );
}
