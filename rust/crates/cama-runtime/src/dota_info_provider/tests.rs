use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use cama_app::dota_info::{DotaAbility, DotaHero, DotaInfoError};

use super::*;
use crate::registration::{
    InteractionOption, InteractionResponseError, InteractionValue, RegistryBuilder,
};

#[derive(Clone, Default)]
struct FixtureSource {
    calls: Arc<Mutex<Vec<(String, std::thread::ThreadId)>>>,
}

impl FixtureSource {
    fn record(&self, name: &str) {
        self.calls
            .lock()
            .unwrap()
            .push((name.to_owned(), std::thread::current().id()));
    }
}

impl DotaInfoSource for FixtureSource {
    fn all_heroes(&self) -> Result<Vec<(String, i64)>, DotaInfoError> {
        self.record("all_heroes");
        Ok(vec![("Pudge".to_owned(), 14)])
    }

    fn all_abilities(&self) -> Result<Vec<(String, i64)>, DotaInfoError> {
        self.record("all_abilities");
        Ok(vec![("Meat Hook".to_owned(), 14)])
    }

    fn hero_by_name(&self, _name: &str) -> Result<Option<DotaHero>, DotaInfoError> {
        self.record("hero_by_name");
        Ok(None)
    }

    fn ability_by_name(&self, _name: &str) -> Result<Option<DotaAbility>, DotaInfoError> {
        self.record("ability_by_name");
        Ok(None)
    }
}

#[derive(Default)]
struct CapturingResponder {
    deferred: AtomicBool,
    deferred_ephemeral: Mutex<Option<bool>>,
    autocomplete: Mutex<Vec<CommandOptionChoice>>,
    responses: Mutex<Vec<InteractionResponse>>,
    followups: Mutex<Vec<InteractionResponse>>,
    updates: Mutex<Vec<InteractionResponse>>,
}

#[async_trait]
impl InteractionResponder for CapturingResponder {
    async fn respond(&self, response: InteractionResponse) -> Result<(), InteractionResponseError> {
        self.responses.lock().unwrap().push(response);
        Ok(())
    }

    async fn defer(&self, ephemeral: bool) -> Result<(), InteractionResponseError> {
        self.deferred.store(true, Ordering::Relaxed);
        *self.deferred_ephemeral.lock().unwrap() = Some(ephemeral);
        Ok(())
    }

    async fn followup(
        &self,
        response: InteractionResponse,
    ) -> Result<(), InteractionResponseError> {
        self.followups.lock().unwrap().push(response);
        Ok(())
    }

    async fn update(&self, response: InteractionResponse) -> Result<(), InteractionResponseError> {
        self.updates.lock().unwrap().push(response);
        Ok(())
    }

    async fn autocomplete(
        &self,
        choices: Vec<CommandOptionChoice>,
    ) -> Result<(), InteractionResponseError> {
        *self.autocomplete.lock().unwrap() = choices;
        Ok(())
    }
}

fn handler(source: FixtureSource) -> Arc<dyn InteractionHandler> {
    let provider =
        DotaInfoRegistrationProvider::from_service(Arc::new(DotaInfoService::new(source)));
    let mut registry = RegistryBuilder::default();
    registry.add_provider(&provider).unwrap();
    registry.build().command_handler("dota").unwrap()
}

fn detail_request(kind: &str, option: &str, value: &str) -> InteractionRequest {
    InteractionRequest::Command {
        interaction_id: 1,
        name: "dota".to_owned(),
        user_id: 2,
        user_display_name: "Player".to_owned(),
        guild_id: Some(3),
        channel_id: Some(4),
        member_permissions: None,
        options: vec![InteractionOption {
            name: kind.to_owned(),
            value: InteractionValue::Subcommand(vec![InteractionOption {
                name: option.to_owned(),
                value: InteractionValue::String(value.to_owned()),
            }]),
        }],
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_autocomplete_loaders_are_offloaded_from_the_event_loop() {
    let caller = std::thread::current().id();
    let source = FixtureSource::default();
    let handler = handler(source.clone());
    for (focused_option, focused_value, expected) in [
        ("hero_name", "pud", "Pudge"),
        ("ability_name", "hook", "Meat Hook"),
    ] {
        let responder = Arc::new(CapturingResponder::default());
        handler
            .handle(
                InteractionRequest::Autocomplete {
                    interaction_id: 1,
                    name: "dota".to_owned(),
                    user_id: 2,
                    guild_id: Some(3),
                    channel_id: Some(4),
                    focused_option: focused_option.to_owned(),
                    focused_value: focused_value.to_owned(),
                    options: Vec::new(),
                },
                responder.clone(),
            )
            .await
            .unwrap();
        let choices = responder.autocomplete.lock().unwrap();
        assert!(matches!(
            choices.as_slice(),
            [CommandOptionChoice::String { name, value }] if name == expected && value == expected
        ));
    }
    assert!(
        source
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|(_, thread)| *thread != caller)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_detail_lookups_are_offloaded_from_the_event_loop_hero() {
    assert_detail_is_offloaded("hero", "hero_name", "Pudge", "Hero 'Pudge' not found").await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_detail_lookups_are_offloaded_from_the_event_loop_ability() {
    assert_detail_is_offloaded(
        "ability",
        "ability_name",
        "Meat Hook",
        "Ability 'Meat Hook' not found",
    )
    .await;
}

async fn assert_detail_is_offloaded(kind: &str, option: &str, value: &str, expected: &str) {
    let caller = std::thread::current().id();
    let source = FixtureSource::default();
    let responder = Arc::new(CapturingResponder::default());
    handler(source.clone())
        .handle(detail_request(kind, option, value), responder.clone())
        .await
        .unwrap();
    assert!(responder.deferred.load(Ordering::Relaxed));
    assert!(
        responder.followups.lock().unwrap()[0]
            .content
            .contains(expected)
    );
    assert!(
        source
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|(_, thread)| *thread != caller)
    );
}

#[derive(Default)]
struct FakeRecentPort {
    steam_ids: BTreeMap<i64, i64>,
    persona: Option<String>,
    matches: Vec<RecentMatchEntry>,
}

#[async_trait]
impl RecentMatchesPort for FakeRecentPort {
    async fn lookup_steam_id(&self, discord_id: i64) -> Result<Option<i64>, String> {
        Ok(self.steam_ids.get(&discord_id).copied())
    }

    async fn fetch_recent_matches(
        &self,
        _steam_id: i64,
        limit: usize,
        _fetch_persona: bool,
    ) -> Result<(Option<String>, Vec<RecentMatchEntry>), String> {
        Ok((
            self.persona.clone(),
            self.matches.iter().take(limit).cloned().collect(),
        ))
    }

    async fn load_page_assets(&self, _page: &[RecentMatchEntry]) -> RecentMatchAssets {
        RecentMatchAssets::default()
    }
}

fn make_match(idx: i64, won: bool) -> RecentMatchEntry {
    RecentMatchEntry {
        match_id: 9_120_000_000 + idx,
        start_time: 1_796_495_000 - idx * 3600,
        hero_id: if idx % 2 == 0 { 101 } else { 45 },
        hero_name: if idx % 2 == 0 {
            "Skywrath Mage".to_owned()
        } else {
            "Pugna".to_owned()
        },
        is_radiant: idx % 2 == 0,
        won,
        duration_secs: 2100,
        kills: 8,
        deaths: 4,
        assists: 16,
        gpm: Some(480),
        xpm: Some(720),
        hero_damage: Some(28_400),
        last_hits: Some(150),
        items: [Some(96), Some(37), None, None, None, None],
        neutral_item: Some(1873),
    }
}

fn recent_registry(port: FakeRecentPort) -> crate::registration::Registry {
    let provider = DotaInfoRegistrationProvider::from_service(Arc::new(DotaInfoService::new(
        FixtureSource::default(),
    )))
    .with_recent_matches(Arc::new(port));
    let mut registry = RegistryBuilder::default();
    registry.add_provider(&provider).unwrap();
    registry.build()
}

fn recent_request(user_id: u64, sub_options: Vec<InteractionOption>) -> InteractionRequest {
    InteractionRequest::Command {
        interaction_id: 10,
        name: "dota".to_owned(),
        user_id,
        user_display_name: "Caller".to_owned(),
        guild_id: Some(3),
        channel_id: Some(4),
        member_permissions: None,
        options: vec![InteractionOption {
            name: "recent".to_owned(),
            value: InteractionValue::Subcommand(sub_options),
        }],
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_recent_defaults_to_private_and_supports_public_visibility() {
    let port = FakeRecentPort {
        steam_ids: BTreeMap::from([(2, 69_576_061)]),
        persona: Some("#1 stunna".to_owned()),
        matches: vec![make_match(1, true), make_match(2, false)],
    };
    let registry = recent_registry(port);
    let handler = registry.command_handler("dota").unwrap();

    // Default: private (ephemeral)
    let private_responder = Arc::new(CapturingResponder::default());
    handler
        .handle(recent_request(2, vec![]), private_responder.clone())
        .await
        .unwrap();
    assert_eq!(
        *private_responder.deferred_ephemeral.lock().unwrap(),
        Some(true)
    );
    let reply = private_responder.followups.lock().unwrap()[0].clone();
    assert_eq!(reply.attachments.len(), 1);
    assert!(reply.attachments[0].bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    let desc = reply.embeds[0].description.as_deref().unwrap_or("");
    assert!(desc.contains("**1W-1L (50%)**"));
    assert!(reply.components.is_empty());

    // Explicit public visibility
    let public_responder = Arc::new(CapturingResponder::default());
    handler
        .handle(
            recent_request(
                2,
                vec![InteractionOption {
                    name: "visibility".to_owned(),
                    value: InteractionValue::String("public".to_owned()),
                }],
            ),
            public_responder.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        *public_responder.deferred_ephemeral.lock().unwrap(),
        Some(false)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_recent_paginates_large_n_and_enforces_owner() {
    let matches = (0..15).map(|i| make_match(i, i % 3 != 0)).collect();
    let port = FakeRecentPort {
        steam_ids: BTreeMap::new(),
        persona: Some("#1 stunna".to_owned()),
        matches,
    };
    let registry = recent_registry(port);
    let cmd_handler = registry.command_handler("dota").unwrap();

    let responder = Arc::new(CapturingResponder::default());
    cmd_handler
        .handle(
            recent_request(
                42,
                vec![
                    InteractionOption {
                        name: "steam_id".to_owned(),
                        value: InteractionValue::String(
                            "https://www.dotabuff.com/players/69576061".to_owned(),
                        ),
                    },
                    InteractionOption {
                        name: "count".to_owned(),
                        value: InteractionValue::Integer(15),
                    },
                ],
            ),
            responder.clone(),
        )
        .await
        .unwrap();

    let first = responder.followups.lock().unwrap()[0].clone();
    assert_eq!(first.attachments[0].filename, "recent_matches_p1.png");
    let first_desc = first.embeds[0].description.as_deref().unwrap_or("");
    assert!(first_desc.contains("**10W-5L (67%)**"));
    assert!(first_desc.contains("9120000000"));
    assert!(!first_desc.contains("9120000010"));
    assert_eq!(first.components.len(), 1);
    let next_id = first.components[0].buttons[2].custom_id.clone();

    let comp_handler = registry.component_handler(&next_id).unwrap();

    // Non-owner cannot paginate
    let other_responder = Arc::new(CapturingResponder::default());
    comp_handler
        .handle(
            InteractionRequest::Component {
                interaction_id: 11,
                custom_id: next_id.clone(),
                user_id: 99,
                user_display_name: "Other".to_owned(),
                guild_id: Some(3),
                channel_id: Some(4),
                member_permissions: None,
                values: Vec::new(),
            },
            other_responder.clone(),
        )
        .await
        .unwrap();
    assert!(other_responder.updates.lock().unwrap().is_empty());
    assert!(
        other_responder.followups.lock().unwrap()[0]
            .content
            .contains("Only the person who ran")
    );

    // Owner advances to page 2
    let page2_responder = Arc::new(CapturingResponder::default());
    comp_handler
        .handle(
            InteractionRequest::Component {
                interaction_id: 12,
                custom_id: next_id,
                user_id: 42,
                user_display_name: "Caller".to_owned(),
                guild_id: Some(3),
                channel_id: Some(4),
                member_permissions: None,
                values: Vec::new(),
            },
            page2_responder.clone(),
        )
        .await
        .unwrap();
    let updated = &page2_responder.updates.lock().unwrap()[0];
    assert_eq!(updated.attachments[0].filename, "recent_matches_p2.png");
    let page2_desc = updated.embeds[0].description.as_deref().unwrap_or("");
    assert!(page2_desc.contains("9120000010"));
    assert!(page2_desc.contains("9120000014"));
    assert!(!page2_desc.contains("9120000000"));
}

#[tokio::test(flavor = "current_thread")]
async fn test_recent_reports_unlinked_user_and_invalid_steam_id() {
    let registry = recent_registry(FakeRecentPort::default());
    let handler = registry.command_handler("dota").unwrap();

    let unlinked = Arc::new(CapturingResponder::default());
    handler
        .handle(recent_request(7, vec![]), unlinked.clone())
        .await
        .unwrap();
    assert!(
        unlinked.followups.lock().unwrap()[0]
            .content
            .contains("don't have a Steam account linked")
    );

    let invalid = Arc::new(CapturingResponder::default());
    handler
        .handle(
            recent_request(
                7,
                vec![InteractionOption {
                    name: "steam_id".to_owned(),
                    value: InteractionValue::String("not-valid".to_owned()),
                }],
            ),
            invalid.clone(),
        )
        .await
        .unwrap();
    assert!(
        invalid.followups.lock().unwrap()[0]
            .content
            .contains("Could not parse")
    );
}
