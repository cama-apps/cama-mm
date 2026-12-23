use super::*;

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::discord_transport::{
    DiscordGuildMemberSnapshot, DiscordMessageReceipt, DiscordMessageSnapshot, DiscordUserSnapshot,
};
use crate::gateway_events::{GatewayMember, GuildMemberPageSource};
use crate::push_notification_provider::{PushNotificationRegistrationProvider, PushPublisher};
use crate::raw_reactions::RawReactionEmoji;
use crate::registration::{InteractionAllowedMentions, InteractionResponseError, Registry};
use crate::test_support::initialize_test_database as initialize_or_migrate;
use cama_app::moderation::{CreateSuspension, ModerationService};
use cama_db::core_repositories::NewPlayer;
use cama_db::low_priority_repository::{LowPriorityRepository, SetLowPriorityInput};
use cama_db::moderation::{
    ModerationRepository, ModerationSource, SuspensionCompletion, SuspensionScope,
};
use cama_db::push_notifications::{
    PushNotificationChannel, PushNotificationKind, PushNotificationRepository,
};
use cama_domain::curfew::CurfewWindow;
use chrono::Timelike;
use tempfile::NamedTempFile;

#[derive(Default)]
struct CapturedResponses {
    initial: Vec<InteractionResponse>,
    deferred: Vec<bool>,
    followups: Vec<InteractionResponse>,
}

#[derive(Default)]
struct RecordingPushPublisher {
    titles: Mutex<Vec<String>>,
}

impl RecordingPushPublisher {
    async fn wait_for_title(&self, expected: &str) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if self
                .titles
                .lock()
                .expect("push titles")
                .iter()
                .any(|title| title == expected)
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[async_trait]
impl PushPublisher for RecordingPushPublisher {
    async fn publish(
        &self,
        _topic: &str,
        title: &str,
        _message: &str,
        _click: Option<&str>,
    ) -> Result<(), String> {
        self.titles
            .lock()
            .expect("push titles")
            .push(title.to_owned());
        Ok(())
    }
}

#[derive(Default)]
struct CapturingResponder {
    source_message_id: Option<u64>,
    captured: Mutex<CapturedResponses>,
}

#[async_trait]
impl InteractionResponder for CapturingResponder {
    fn component_message_id(&self) -> Option<u64> {
        self.source_message_id
    }
    async fn respond(&self, response: InteractionResponse) -> Result<(), InteractionResponseError> {
        self.captured
            .lock()
            .expect("responses")
            .initial
            .push(response);
        Ok(())
    }

    async fn defer(&self, ephemeral: bool) -> Result<(), InteractionResponseError> {
        self.captured
            .lock()
            .expect("response capture lock")
            .deferred
            .push(ephemeral);
        Ok(())
    }

    async fn followup(
        &self,
        response: InteractionResponse,
    ) -> Result<(), InteractionResponseError> {
        self.captured
            .lock()
            .expect("response capture lock")
            .followups
            .push(response);
        Ok(())
    }
}

#[derive(Clone)]
struct SentMessage {
    channel_id: u64,
    message_id: u64,
    message: DiscordMessage,
}

struct RecordingState {
    next_message_id: u64,
    messages: BTreeMap<(u64, u64), DiscordMessageSnapshot>,
    fetches: Vec<(u64, u64)>,
    sent: Vec<SentMessage>,
    edits: Vec<(u64, u64, DiscordMessage)>,
    deleted: Vec<(u64, u64)>,
    threads: Vec<(u64, u64, String, u64)>,
    thread_members: Vec<(u64, u64)>,
    archived: Vec<(u64, String, bool)>,
    /// Threads currently archived. Discord rejects `add_thread_member` on an
    /// archived thread, while sending a message auto-unarchives it; mirror
    /// both so tests can assert join-publication ordering.
    archived_threads: BTreeSet<u64>,
    unarchived: Vec<u64>,
    unpinned: Vec<(u64, u64)>,
    removed_reactions: Vec<(u64, u64, DiscordEmoji, u64)>,
    cleared_reactions: Vec<(u64, u64, DiscordEmoji)>,
    direct_messages: Vec<(u64, DiscordMessage)>,
    members: BTreeMap<(u64, u64), DiscordGuildMemberSnapshot>,
    server_nicknames: BTreeMap<(u64, u64), Option<String>>,
    users: BTreeMap<u64, DiscordUserSnapshot>,
    /// Bot-authored messages retrievable by delivery nonce, mirroring
    /// `find_message_by_delivery_key` history recovery.
    delivery_keys: BTreeMap<(u64, String), DiscordMessageReceipt>,
    history_searches: Vec<(i64, Option<u64>)>,
}

impl Default for RecordingState {
    fn default() -> Self {
        Self {
            next_message_id: 1_000,
            messages: BTreeMap::new(),
            fetches: Vec::new(),
            sent: Vec::new(),
            edits: Vec::new(),
            deleted: Vec::new(),
            threads: Vec::new(),
            thread_members: Vec::new(),
            archived: Vec::new(),
            archived_threads: BTreeSet::new(),
            unarchived: Vec::new(),
            unpinned: Vec::new(),
            removed_reactions: Vec::new(),
            cleared_reactions: Vec::new(),
            direct_messages: Vec::new(),
            members: BTreeMap::new(),
            server_nicknames: BTreeMap::new(),
            users: BTreeMap::new(),
            delivery_keys: BTreeMap::new(),
            history_searches: Vec::new(),
        }
    }
}

#[derive(Default)]
struct RecordingTransport {
    state: Mutex<RecordingState>,
    /// When set, message edits fail, standing in for a deleted lobby message or
    /// a transient Discord error during a repaint.
    fail_edits: std::sync::atomic::AtomicBool,
    fail_fetches: std::sync::atomic::AtomicBool,
    long_history: std::sync::atomic::AtomicBool,
    fail_next_pruned_notice: std::sync::atomic::AtomicBool,
    cold_member_cache: std::sync::atomic::AtomicBool,
}

impl RecordingTransport {
    fn fail_edits(&self) {
        self.fail_edits
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn fail_next_pruned_notice(&self) {
        self.fail_next_pruned_notice
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn thread_count(&self) -> usize {
        self.state.lock().expect("transport state").threads.len()
    }

    fn sent_messages(&self) -> Vec<SentMessage> {
        self.state.lock().expect("transport state").sent.clone()
    }

    /// Waits for a DM to `recipient`; push notifications deliver from a
    /// detached task, so the send lands after the command returns.
    async fn wait_for_direct_message(&self, recipient: u64) -> Option<DiscordMessage> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let found = self
                .state
                .lock()
                .expect("transport state")
                .direct_messages
                .iter()
                .find(|(user_id, _)| *user_id == recipient)
                .map(|(_, message)| message.clone());
            if found.is_some() || Instant::now() >= deadline {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn edit_count(&self) -> usize {
        self.state.lock().expect("transport state").edits.len()
    }

    fn seed_reaction(&self, channel_id: u64, message_id: u64, emoji: DiscordEmoji) {
        self.state
            .lock()
            .expect("transport state")
            .messages
            .get_mut(&(channel_id, message_id))
            .expect("seeded message")
            .reactions
            .push(emoji);
    }

    fn set_member(&self, guild_id: u64, member: DiscordGuildMemberSnapshot) {
        self.state
            .lock()
            .expect("transport state")
            .server_nicknames
            .insert(
                (guild_id, member.user_id),
                Some(member.display_name.clone()),
            );
        self.set_member_without_nickname(guild_id, member);
    }

    fn set_member_without_nickname(&self, guild_id: u64, member: DiscordGuildMemberSnapshot) {
        self.state
            .lock()
            .expect("transport state")
            .members
            .insert((guild_id, member.user_id), member);
    }

    fn set_user(&self, user: DiscordUserSnapshot) {
        self.state
            .lock()
            .expect("transport state")
            .users
            .insert(user.user_id, user);
    }

    /// Seed channel history with a bot message already carrying
    /// `delivery_key`, standing in for a send whose acknowledgement was lost
    /// before a crash.
    fn seed_delivery_key(&self, channel_id: u64, delivery_key: &str) {
        self.state
            .lock()
            .expect("transport state")
            .delivery_keys
            .insert(
                (channel_id, delivery_key.to_owned()),
                DiscordMessageReceipt {
                    channel_id,
                    message_id: 999,
                    jump_url: format!("https://discord.com/channels/42/{channel_id}/999"),
                },
            );
    }
}

#[async_trait]
impl DiscordTransport for RecordingTransport {
    async fn fetch_message(
        &self,
        channel_id: u64,
        message_id: u64,
    ) -> Result<Option<DiscordMessageSnapshot>, String> {
        let mut state = self.state.lock().expect("transport state");
        state.fetches.push((channel_id, message_id));
        if self.fail_fetches.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("temporary Discord outage".into());
        }
        Ok(state.messages.get(&(channel_id, message_id)).cloned())
    }

    async fn send_message(
        &self,
        channel_id: u64,
        message: DiscordMessage,
    ) -> Result<DiscordMessageReceipt, String> {
        if message
            .response
            .content
            .starts_with("🧹 Removed (didn't confirm the last ready check):")
            && self
                .fail_next_pruned_notice
                .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err("ready-check removal notice refused".to_owned());
        }
        let mut state = self.state.lock().expect("transport state");
        state.archived_threads.remove(&channel_id);
        let message_id = state.next_message_id;
        state.next_message_id += 1;
        let receipt = DiscordMessageReceipt {
            channel_id,
            message_id,
            jump_url: format!("https://discord.com/channels/42/{channel_id}/{message_id}"),
        };
        state.messages.insert(
            (channel_id, message_id),
            DiscordMessageSnapshot {
                receipt: receipt.clone(),
                reactions: Vec::new(),
            },
        );
        state.sent.push(SentMessage {
            channel_id,
            message_id,
            message,
        });
        Ok(receipt)
    }

    async fn send_message_with_delivery_key(
        &self,
        channel_id: u64,
        delivery_key: &str,
        message: DiscordMessage,
    ) -> Result<DiscordMessageReceipt, String> {
        let receipt = self.send_message(channel_id, message).await?;
        self.state
            .lock()
            .expect("transport state")
            .delivery_keys
            .insert((channel_id, delivery_key.to_owned()), receipt.clone());
        Ok(receipt)
    }

    async fn find_message_by_delivery_key(
        &self,
        channel_id: u64,
        delivery_key: &str,
        _after_unix_seconds: i64,
        _limit: usize,
    ) -> Result<Option<DiscordMessageReceipt>, String> {
        Ok(self
            .state
            .lock()
            .expect("transport state")
            .delivery_keys
            .get(&(channel_id, delivery_key.to_owned()))
            .cloned())
    }

    async fn delivery_history_page(
        &self,
        channel_id: u64,
        delivery_key: &str,
        since: i64,
        before: Option<u64>,
        limit: usize,
    ) -> Result<crate::discord_transport::DeliveryHistoryPage, String> {
        use crate::discord_transport::DeliveryHistoryPage;
        assert_eq!(limit, 500);
        self.state
            .lock()
            .unwrap()
            .history_searches
            .push((since, before));
        if self.long_history.load(std::sync::atomic::Ordering::SeqCst)
            && since == 0
            && before.is_none()
        {
            return Ok(DeliveryHistoryPage::ContinueBefore(100));
        }
        assert!(before.is_none() || before == Some(100));
        Ok(self
            .state
            .lock()
            .unwrap()
            .delivery_keys
            .get(&(channel_id, delivery_key.to_owned()))
            .cloned()
            .map_or(DeliveryHistoryPage::Exhausted, DeliveryHistoryPage::Found))
    }

    async fn edit_message(
        &self,
        channel_id: u64,
        message_id: u64,
        message: DiscordMessage,
    ) -> Result<(), String> {
        if self.fail_edits.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("message edit refused".to_owned());
        }
        let mut state = self.state.lock().expect("transport state");
        if state.archived_threads.contains(&channel_id) {
            return Err("cannot edit a message in an archived thread".to_owned());
        }
        state.edits.push((channel_id, message_id, message));
        Ok(())
    }

    async fn delete_message(&self, channel_id: u64, message_id: u64) -> Result<(), String> {
        let mut state = self.state.lock().expect("transport state");
        state.messages.remove(&(channel_id, message_id));
        state.deleted.push((channel_id, message_id));
        Ok(())
    }

    async fn create_public_thread(
        &self,
        channel_id: u64,
        message_id: u64,
        name: &str,
    ) -> Result<u64, String> {
        let thread_id = 20_000 + message_id;
        self.state.lock().expect("transport state").threads.push((
            channel_id,
            message_id,
            name.to_owned(),
            thread_id,
        ));
        Ok(thread_id)
    }

    async fn unarchive_thread(&self, thread_id: u64) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        state.archived_threads.remove(&thread_id);
        state.unarchived.push(thread_id);
        Ok(())
    }

    async fn pin_message(&self, _channel_id: u64, _message_id: u64) -> Result<(), String> {
        Ok(())
    }

    async fn archive_thread(&self, thread_id: u64, name: &str, locked: bool) -> Result<(), String> {
        let mut state = self.state.lock().expect("transport state");
        state.archived_threads.insert(thread_id);
        state.archived.push((thread_id, name.to_owned(), locked));
        Ok(())
    }

    async fn add_reaction(
        &self,
        channel_id: u64,
        message_id: u64,
        emoji: &DiscordEmoji,
    ) -> Result<(), String> {
        if let Some(message) = self
            .state
            .lock()
            .expect("transport state")
            .messages
            .get_mut(&(channel_id, message_id))
        {
            message.reactions.push(emoji.clone());
        }
        Ok(())
    }

    async fn remove_reaction(
        &self,
        channel_id: u64,
        message_id: u64,
        emoji: &DiscordEmoji,
        user_id: u64,
    ) -> Result<(), String> {
        self.state
            .lock()
            .expect("transport state")
            .removed_reactions
            .push((channel_id, message_id, emoji.clone(), user_id));
        Ok(())
    }

    async fn clear_reaction(
        &self,
        channel_id: u64,
        message_id: u64,
        emoji: &DiscordEmoji,
    ) -> Result<(), String> {
        let mut state = self.state.lock().expect("transport state");
        if let Some(message) = state.messages.get_mut(&(channel_id, message_id)) {
            message.reactions.retain(|existing| existing != emoji);
        }
        state
            .cleared_reactions
            .push((channel_id, message_id, emoji.clone()));
        Ok(())
    }

    async fn unpin_message(&self, channel_id: u64, message_id: u64) -> Result<(), String> {
        self.state
            .lock()
            .expect("transport state")
            .unpinned
            .push((channel_id, message_id));
        Ok(())
    }

    async fn send_direct_message(
        &self,
        user_id: u64,
        message: DiscordMessage,
    ) -> Result<(), String> {
        self.state
            .lock()
            .expect("transport state")
            .direct_messages
            .push((user_id, message));
        Ok(())
    }

    async fn guild_member(
        &self,
        guild_id: u64,
        user_id: u64,
    ) -> Result<Option<DiscordGuildMemberSnapshot>, String> {
        Ok(self
            .state
            .lock()
            .expect("transport state")
            .members
            .get(&(guild_id, user_id))
            .cloned())
    }

    fn cached_guild_member_render_names(
        &self,
        guild_id: u64,
        user_ids: &[u64],
    ) -> Result<Option<BTreeMap<u64, String>>, String> {
        if self
            .cold_member_cache
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Ok(None);
        }
        let state = self.state.lock().expect("transport state");
        Ok(Some(
            state
                .members
                .keys()
                .filter(|(member_guild_id, user_id)| {
                    *member_guild_id == guild_id && user_ids.contains(user_id)
                })
                .map(|(_, user_id)| {
                    let name = state
                        .server_nicknames
                        .get(&(guild_id, *user_id))
                        .cloned()
                        .flatten()
                        .or_else(|| {
                            state
                                .members
                                .get(&(guild_id, *user_id))
                                .map(|member| member.display_name.clone())
                        })
                        .unwrap_or_else(|| user_id.to_string());
                    (*user_id, name)
                })
                .collect(),
        ))
    }

    async fn user(&self, user_id: u64) -> Result<Option<DiscordUserSnapshot>, String> {
        Ok(self
            .state
            .lock()
            .expect("transport state")
            .users
            .get(&user_id)
            .cloned())
    }
}

struct NoMembers;

#[async_trait]
impl GuildMemberPageSource for NoMembers {
    async fn fetch_page(
        &self,
        _guild_id: u64,
        _after: Option<u64>,
        _limit: u64,
    ) -> Result<Vec<GatewayMember>, String> {
        Ok(Vec::new())
    }
}

#[derive(Default)]
struct RecordingJoinObserver {
    confirmed: Mutex<Vec<ConfirmedLobbyJoin>>,
    explicit_neon: Mutex<Vec<ConfirmedLobbyJoin>>,
    gamba: Mutex<Vec<LobbyGambaSpectator>>,
    resets: Mutex<Vec<(u64, LobbyKind)>>,
}

#[async_trait]
impl LobbyJoinObserver for RecordingJoinObserver {
    async fn confirmed_lobby_join(&self, event: ConfirmedLobbyJoin) -> Result<(), String> {
        self.confirmed.lock().expect("join observer").push(event);
        Ok(())
    }

    async fn explicit_lobby_join_neon(&self, event: ConfirmedLobbyJoin) -> Result<(), String> {
        self.explicit_neon
            .lock()
            .expect("join observer")
            .push(event);
        Ok(())
    }

    async fn gamba_spectator(&self, event: LobbyGambaSpectator) -> Result<(), String> {
        self.gamba.lock().expect("join observer").push(event);
        Ok(())
    }

    async fn lobby_reset(&self, guild_id: u64, lobby_kind: LobbyKind) -> Result<(), String> {
        self.resets
            .lock()
            .expect("reset observer")
            .push((guild_id, lobby_kind));
        Ok(())
    }
}

#[test]
fn registration_exposes_the_complete_lobby_command_surface() {
    struct UnusedTransport;

    #[async_trait]
    impl DiscordTransport for UnusedTransport {
        async fn fetch_message(
            &self,
            _channel_id: u64,
            _message_id: u64,
        ) -> Result<Option<crate::discord_transport::DiscordMessageSnapshot>, String> {
            Ok(None)
        }

        async fn send_message(
            &self,
            _channel_id: u64,
            _message: DiscordMessage,
        ) -> Result<crate::discord_transport::DiscordMessageReceipt, String> {
            Err("unused transport".to_owned())
        }

        async fn edit_message(
            &self,
            _channel_id: u64,
            _message_id: u64,
            _message: DiscordMessage,
        ) -> Result<(), String> {
            Ok(())
        }

        async fn delete_message(&self, _channel_id: u64, _message_id: u64) -> Result<(), String> {
            Ok(())
        }

        async fn create_public_thread(
            &self,
            _channel_id: u64,
            _message_id: u64,
            _name: &str,
        ) -> Result<u64, String> {
            Err("unused transport".to_owned())
        }

        async fn pin_message(&self, _channel_id: u64, _message_id: u64) -> Result<(), String> {
            Ok(())
        }

        async fn archive_thread(
            &self,
            _thread_id: u64,
            _name: &str,
            _locked: bool,
        ) -> Result<(), String> {
            Ok(())
        }

        async fn add_reaction(
            &self,
            _channel_id: u64,
            _message_id: u64,
            _emoji: &DiscordEmoji,
        ) -> Result<(), String> {
            Ok(())
        }

        async fn remove_reaction(
            &self,
            _channel_id: u64,
            _message_id: u64,
            _emoji: &DiscordEmoji,
            _user_id: u64,
        ) -> Result<(), String> {
            Ok(())
        }

        async fn clear_reaction(
            &self,
            _channel_id: u64,
            _message_id: u64,
            _emoji: &DiscordEmoji,
        ) -> Result<(), String> {
            Ok(())
        }

        async fn unpin_message(&self, _channel_id: u64, _message_id: u64) -> Result<(), String> {
            Ok(())
        }

        async fn send_direct_message(
            &self,
            _user_id: u64,
            _message: DiscordMessage,
        ) -> Result<(), String> {
            Ok(())
        }

        async fn guild_member(
            &self,
            _guild_id: u64,
            _user_id: u64,
        ) -> Result<Option<crate::discord_transport::DiscordGuildMemberSnapshot>, String> {
            Ok(None)
        }
    }

    let database = tempfile::NamedTempFile::new().expect("temporary lobby database");
    initialize_or_migrate(database.path()).expect("initialize Python-compatible schema");
    let provider = LobbyRegistrationProvider::new(
        database.path(),
        LobbyRuntimeConfig {
            lobby_channel_id: Some(700),
            low_skill_lobby_channel_id: Some(701),
            admin_user_ids: BTreeSet::new(),
            ready_threshold: 10,
            max_players: 20,
            first_game_pool_daily_amount: 100,
            min_readycheck_players: 0,
        },
        Arc::new(DraftStateManager::default()),
        Arc::new(UnusedTransport),
    )
    .expect("construct lobby provider");
    let mut builder = RegistryBuilder::default();
    provider
        .register(&mut builder)
        .expect("register lobby commands");
    let registry = builder.build();
    let commands = registry
        .commands()
        .map(|command| command.name.as_str())
        .collect::<BTreeSet<_>>();

    assert_eq!(
        commands,
        BTreeSet::from([
            "bait",
            "join",
            "kick",
            "leave",
            "lobby",
            "readycheck",
            "resetlobby",
        ])
    );
}

fn runtime_config() -> LobbyRuntimeConfig {
    LobbyRuntimeConfig {
        lobby_channel_id: Some(700),
        low_skill_lobby_channel_id: Some(701),
        admin_user_ids: BTreeSet::new(),
        ready_threshold: 2,
        max_players: 20,
        first_game_pool_daily_amount: 100,
        min_readycheck_players: 0,
    }
}

fn database_with_players(players: &[(i64, &str)]) -> NamedTempFile {
    let database = NamedTempFile::new().expect("temporary lobby database");
    initialize_or_migrate(database.path()).expect("initialize Python-compatible schema");
    let repository = PlayerRepository::new(database.path());
    for (player_id, name) in players {
        let mut player = NewPlayer::new(*player_id, *name, Some(42));
        player.preferred_roles = Some(vec!["1".to_owned(), "5".to_owned()]);
        player.glicko_rating = Some(1_000.0);
        repository.add(&player).expect("insert registered player");
    }
    database
}

fn provider_for(
    database: &NamedTempFile,
    transport: Arc<RecordingTransport>,
) -> LobbyRegistrationProvider {
    LobbyRegistrationProvider::new(
        database.path(),
        runtime_config(),
        Arc::new(DraftStateManager::default()),
        transport,
    )
    .expect("construct live lobby provider")
}

fn provider_for_admin(
    database: &NamedTempFile,
    transport: Arc<RecordingTransport>,
    admin_user_id: u64,
) -> LobbyRegistrationProvider {
    let mut config = runtime_config();
    config.admin_user_ids.insert(admin_user_id);
    LobbyRegistrationProvider::new(
        database.path(),
        config,
        Arc::new(DraftStateManager::default()),
        transport,
    )
    .expect("construct live lobby provider with administrator")
}

fn registry_for(provider: &LobbyRegistrationProvider) -> Registry {
    let mut builder = RegistryBuilder::default();
    provider
        .register(&mut builder)
        .expect("register lobby provider");
    builder.build()
}

fn lobby_option(kind: LobbyKind) -> InteractionOption {
    InteractionOption {
        name: "lobby".to_owned(),
        value: InteractionValue::String(kind.as_str().to_owned()),
    }
}

fn player_option(player_id: u64, display_name: &str) -> InteractionOption {
    InteractionOption {
        name: "player".to_owned(),
        value: InteractionValue::User {
            id: player_id,
            display_name: Some(display_name.to_owned()),
            is_bot: Some(false),
        },
    }
}

fn reason_option(reason: &str) -> InteractionOption {
    InteractionOption {
        name: "reason".to_owned(),
        value: InteractionValue::String(reason.to_owned()),
    }
}

async fn dispatch_command(
    provider: &LobbyRegistrationProvider,
    name: &str,
    user_id: u64,
    display_name: &str,
    options: Vec<InteractionOption>,
) -> Arc<CapturingResponder> {
    let responder = Arc::new(CapturingResponder::default());
    registry_for(provider)
        .command_handler(name)
        .expect("registered lobby handler")
        .handle(
            InteractionRequest::Command {
                interaction_id: user_id,
                name: name.to_owned(),
                user_id,
                user_display_name: display_name.to_owned(),
                guild_id: Some(42),
                channel_id: Some(9),
                member_permissions: None,
                options,
            },
            responder.clone(),
        )
        .await
        .expect("dispatch lobby command");
    responder
}

/// Dispatch that tolerates a handler error, for failure paths whose recovery
/// behavior is the thing under test.
async fn dispatch_command_allowing_failure(
    provider: &LobbyRegistrationProvider,
    name: &str,
    user_id: u64,
    display_name: &str,
    options: Vec<InteractionOption>,
) -> Arc<CapturingResponder> {
    let responder = Arc::new(CapturingResponder::default());
    let _ = registry_for(provider)
        .command_handler(name)
        .expect("registered lobby handler")
        .handle(
            InteractionRequest::Command {
                interaction_id: user_id,
                name: name.to_owned(),
                user_id,
                user_display_name: display_name.to_owned(),
                guild_id: Some(42),
                channel_id: Some(9),
                member_permissions: None,
                options,
            },
            responder.clone(),
        )
        .await;
    responder
}

async fn create_lobby_and_join_player(
    provider: &LobbyRegistrationProvider,
    kind: LobbyKind,
    creator_id: u64,
    creator_name: &str,
    player_id: u64,
    player_name: &str,
) {
    dispatch_command(
        provider,
        "lobby",
        creator_id,
        creator_name,
        vec![lobby_option(kind)],
    )
    .await;
    join_via_button(provider, kind, player_id, player_name).await;
}

fn lobby_snapshot(provider: &LobbyRegistrationProvider, kind: LobbyKind) -> LobbySnapshot {
    provider
        .handler
        .state
        .service
        .get_lobby(LobbyScope::new(AppGuildId(42), kind))
        .expect("persisted lobby snapshot")
}

/// A 📻 spectator reaction on a lobby (or shuffle) message.
fn raw_radio(
    kind: RawReactionKind,
    message_id: u64,
    user_id: u64,
    display_name: &str,
) -> RawReactionEvent {
    RawReactionEvent {
        kind,
        guild_id: Some(42),
        channel_id: 700,
        message_id,
        user_id,
        actor_is_bot: Some(false),
        actor_display_name: Some(display_name.to_owned()),
        emoji: RawReactionEmoji::unicode(SPECTATOR_EMOJI),
    }
}

/// A retired sword reaction: no seating and no thread shout-out.
fn raw_sword(kind: RawReactionKind, message_id: u64, user_id: u64) -> RawReactionEvent {
    RawReactionEvent {
        emoji: RawReactionEmoji::unicode(LEGACY_SWORD_EMOJI),
        ..raw_radio(kind, message_id, user_id, "Reactor")
    }
}

/// Seat a player through the lobby message's Join button.
async fn join_via_button(
    provider: &LobbyRegistrationProvider,
    kind: LobbyKind,
    user_id: u64,
    display_name: &str,
) -> Arc<CapturingResponder> {
    dispatch_component(provider, &join_button_id(kind), user_id, display_name).await
}

/// Remove a player through the lobby message's Leave button.
async fn leave_via_button(
    provider: &LobbyRegistrationProvider,
    kind: LobbyKind,
    user_id: u64,
    display_name: &str,
) -> Arc<CapturingResponder> {
    dispatch_component(provider, &leave_button_id(kind), user_id, display_name).await
}

#[tokio::test]
async fn live_slash_creation_persists_and_restart_reuses_the_existing_discord_message() {
    let database = database_with_players(&[(10, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());

    let responder = dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let first = lobby_snapshot(&provider, LobbyKind::Open);
    assert_eq!(first.players, BTreeSet::from([AppUserId(10)]));
    assert_eq!(first.message_ids.channel_id, Some(AppChannelId(700)));
    assert!(first.message_ids.message_id.is_some());
    assert!(first.message_ids.thread_id.is_some());
    assert_eq!(transport.thread_count(), 1);
    {
        let captured = responder.captured.lock().expect("responses");
        assert_eq!(
            captured.deferred,
            [true],
            "the lobby message is the public announcement; the command's own reply is private"
        );
        assert!(captured.followups.iter().all(|response| {
            response.ephemeral && response.allowed_mentions == InteractionAllowedMentions::None
        }));
    }

    let restarted = provider_for(&database, transport.clone());
    assert_eq!(
        lobby_snapshot(&restarted, LobbyKind::Open).message_ids,
        first.message_ids
    );
    dispatch_command(
        &restarted,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    assert_eq!(
        transport.thread_count(),
        1,
        "restart must reuse the persisted message/thread instead of duplicating the lobby"
    );
}

#[tokio::test]
async fn slash_join_posts_the_same_thread_line_as_a_button_join() {
    let database = database_with_players(&[(10, "Creator"), (20, "Joiner")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    let observer = Arc::new(RecordingJoinObserver::default());
    provider
        .set_join_observer(observer.clone())
        .expect("install join observer");

    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let messages_before_join = transport.sent_messages().len();

    let responder = dispatch_command(
        &provider,
        "join",
        20,
        "Joiner",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let captured = responder.captured.lock().expect("responses");
    assert_eq!(captured.followups.len(), 1);
    assert_eq!(
        captured.followups[0].content,
        "✅ Joined 🍽️ All You Can Feed!"
    );
    assert!(captured.followups[0].ephemeral);
    // /join still gets its private ephemeral confirmation, but now also
    // posts the same ping-suppressed "joined." mention into the thread as
    // /lobby and the Join button do -- that mention is what silently
    // subscribes the joiner to the thread, so no explicit thread-member
    // call is needed for any join path any more.
    let sent = transport.sent_messages();
    assert_eq!(sent.len(), messages_before_join + 1);
    let join_message = &sent[messages_before_join].message;
    assert_eq!(join_message.response.content, "✅ Joiner joined. <@20>");
    assert_eq!(
        join_message.response.allowed_mentions,
        InteractionAllowedMentions::None
    );
    assert!(
        transport
            .state
            .lock()
            .expect("transport state")
            .thread_members
            .is_empty()
    );
    assert_eq!(observer.confirmed.lock().expect("join observer").len(), 2);
}

#[tokio::test]
async fn join_during_an_archived_thread_spell_still_subscribes_the_joiner() {
    let database = database_with_players(&[(10, "Creator"), (20, "Joiner")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    let thread_id =
        to_u64(lobby.message_ids.thread_id.expect("lobby thread").0).expect("Discord thread id");
    transport
        .archive_thread(thread_id, "🍽️ All You Can Feed", false)
        .await
        .expect("archive lobby thread");

    join_via_button(&provider, LobbyKind::Open, 20, "Joiner").await;

    // The ping-suppressed @mention is both what auto-unarchives the thread
    // and what subscribes the joiner to it (Discord treats a mention as an
    // organic join), so it must still be posted into the archived thread
    // and no explicit thread-member call may be attempted -- that API is
    // rejected on an archived thread and would also print its own "X added
    // Y to the thread" system line.
    // /lobby already posted the creator's own "<@10> joined." line before
    // the archive, so look specifically for the button joiner's.
    let join_lines = transport
        .sent_messages()
        .into_iter()
        .filter(|sent| {
            sent.channel_id == thread_id
                && sent.message.response.content == "✅ Joiner joined. <@20>"
        })
        .collect::<Vec<_>>();
    assert_eq!(
        join_lines.len(),
        1,
        "the joiner's announcement must reach the archived thread exactly once"
    );
    assert_eq!(
        join_lines[0].message.response.allowed_mentions,
        InteractionAllowedMentions::None
    );
    let state = transport.state.lock().expect("transport state");
    assert!(
        !state.archived_threads.contains(&thread_id),
        "posting the join line must auto-unarchive the thread"
    );
    assert!(
        state.thread_members.is_empty(),
        "subscription rides on the mention; no explicit thread-member call may be made"
    );
    let thread_message_id = to_u64(
        lobby_snapshot(&provider, LobbyKind::Open)
            .message_ids
            .embed_message_id
            .unwrap()
            .0,
    )
    .unwrap();
    let repaint = &state
        .edits
        .iter()
        .rev()
        .find(|(channel, message, _)| *channel == thread_id && *message == thread_message_id)
        .expect("repaint the reopened thread")
        .2
        .response;
    assert!(
        repaint.embeds[0]
            .fields
            .iter()
            .any(|field| field.value.contains("Unknown player")),
        "the reopened thread roster includes its new member"
    );
}

#[tokio::test]
async fn slash_and_button_membership_changes_share_one_churn_cooldown() {
    let database = database_with_players(&[(10, "Creator"), (20, "Churner")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport);
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    assert!(
        provider
            .handler
            .state
            .service
            .join_lobby(AppUserId(20), scope)
            .success
    );

    leave_via_button(&provider, LobbyKind::Open, 20, "Churner").await;
    let joined = dispatch_command(
        &provider,
        "join",
        20,
        "Churner",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    assert_eq!(
        joined.captured.lock().expect("responses").followups[0].content,
        "✅ Joined 🍽️ All You Can Feed!"
    );
    leave_via_button(&provider, LobbyKind::Open, 20, "Churner").await;

    let blocked = dispatch_command(
        &provider,
        "join",
        20,
        "Churner",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let blocked_content = &blocked.captured.lock().expect("responses").followups[0].content;
    assert!(blocked_content.starts_with("Slow down!"));
    assert!(blocked_content.contains("joining or leaving again in"));
    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(20)),
        "a blocked join must not change lobby membership"
    );
}

#[tokio::test]
async fn churn_cooldown_is_shared_across_lobby_kinds_and_preserves_blocked_leave() {
    let database = database_with_players(&[(10, "Creator"), (20, "Churner")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport);
    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        dispatch_command(&provider, "lobby", 10, "Creator", vec![lobby_option(kind)]).await;
    }
    let open_scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    assert!(
        provider
            .handler
            .state
            .service
            .join_lobby(AppUserId(20), open_scope)
            .success
    );

    dispatch_command(
        &provider,
        "join",
        20,
        "Churner",
        vec![lobby_option(LobbyKind::LowSkill)],
    )
    .await;
    leave_via_button(&provider, LobbyKind::Open, 20, "Churner").await;
    join_via_button(&provider, LobbyKind::Open, 20, "Churner").await;

    let blocked = dispatch_command(&provider, "leave", 20, "Churner", Vec::new()).await;
    assert!(
        blocked.captured.lock().expect("responses").followups[0]
            .content
            .starts_with("Slow down!")
    );
    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        assert!(
            lobby_snapshot(&provider, kind)
                .players
                .contains(&AppUserId(20)),
            "a blocked leave must preserve every queued lobby"
        );
    }
}

#[tokio::test]
async fn join_button_churn_rejection_is_private_and_does_not_rejoin() {
    let database = database_with_players(&[(10, "Creator"), (20, "Churner")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    assert!(
        provider
            .handler
            .state
            .service
            .join_lobby(AppUserId(20), scope)
            .success
    );

    leave_via_button(&provider, LobbyKind::Open, 20, "Churner").await;
    join_via_button(&provider, LobbyKind::Open, 20, "Churner").await;
    leave_via_button(&provider, LobbyKind::Open, 20, "Churner").await;
    let sent_before = transport.sent_messages().len();
    let blocked = join_via_button(&provider, LobbyKind::Open, 20, "Churner").await;

    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(20))
    );
    let content = only_ephemeral_followup(&blocked);
    assert!(content.starts_with("Slow down!"), "{content}");
    assert_eq!(
        transport.sent_messages().len(),
        sent_before,
        "a rate-limited button click is refused privately, never in the channel"
    );
}

#[tokio::test]
async fn rate_limited_missing_lobby_does_not_create_an_empty_lobby() {
    let database = database_with_players(&[(10, "Creator"), (20, "Churner")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    dispatch_command(
        &provider,
        "join",
        20,
        "Churner",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_command(&provider, "leave", 20, "Churner", Vec::new()).await;
    dispatch_command(
        &provider,
        "join",
        20,
        "Churner",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let threads_before = transport.thread_count();
    let blocked = dispatch_command(
        &provider,
        "lobby",
        20,
        "Churner",
        vec![lobby_option(LobbyKind::LowSkill)],
    )
    .await;
    let response = blocked.captured.lock().expect("responses");
    assert!(response.followups[0].content.starts_with("Slow down!"));
    assert!(!response.followups[0].content.contains("created"));
    assert!(
        provider
            .handler
            .state
            .service
            .get_lobby(LobbyScope::new(AppGuildId(42), LobbyKind::LowSkill))
            .is_none()
    );
    assert_eq!(transport.thread_count(), threads_before);
}

#[tokio::test]
async fn test_lobby_state_restored_after_restart() {
    let database = database_with_players(&[
        (10, "Creator"),
        (20, "Second"),
        (30, "Third"),
        (40, "Fourth"),
    ]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    for (player_id, player_name) in [(20, "Second"), (30, "Third"), (40, "Fourth")] {
        join_via_button(&provider, LobbyKind::Open, player_id, player_name).await;
    }
    let before = lobby_snapshot(&provider, LobbyKind::Open);
    assert_eq!(before.created_by, Some(AppUserId(10)));
    assert_eq!(
        before.players,
        BTreeSet::from([AppUserId(10), AppUserId(20), AppUserId(30), AppUserId(40),])
    );

    let restarted = provider_for(&database, transport);
    let after = lobby_snapshot(&restarted, LobbyKind::Open);
    assert_eq!(after.created_by, before.created_by);
    assert_eq!(after.players, before.players);
    assert_eq!(after.message_ids, before.message_ids);
    assert_eq!(after.player_join_times, before.player_join_times);
}

#[tokio::test]
async fn join_button_routes_are_kind_scoped_dual_seat_persistent_and_mention_safe() {
    let database = database_with_players(&[(10, "Creator"), (20, "Dual Queue")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        dispatch_command(&provider, "lobby", 10, "Creator", vec![lobby_option(kind)]).await;
        join_via_button(&provider, kind, 20, "Dual Queue").await;
    }

    assert_eq!(
        provider
            .handler
            .state
            .service
            .get_lobby_kinds_for_player(AppUserId(20), AppGuildId(42)),
        vec![LobbyKind::Open, LobbyKind::LowSkill]
    );
    leave_via_button(&provider, LobbyKind::Open, 20, "Dual Queue").await;
    assert_eq!(
        provider
            .handler
            .state
            .service
            .get_lobby_kinds_for_player(AppUserId(20), AppGuildId(42)),
        vec![LobbyKind::LowSkill]
    );

    let restarted = provider_for(&database, transport.clone());
    assert_eq!(
        restarted
            .handler
            .state
            .service
            .get_lobby_kinds_for_player(AppUserId(20), AppGuildId(42)),
        vec![LobbyKind::LowSkill],
        "button join/leave mutations must survive process restart"
    );
    for sent in transport.sent_messages() {
        if sent.message.response.content.contains("<@") {
            match sent.message.response.allowed_mentions {
                InteractionAllowedMentions::Users(ref users) => {
                    assert!(!users.is_empty());
                    assert!(users.iter().all(|user_id| [10, 20].contains(user_id)));
                }
                InteractionAllowedMentions::None => {}
                InteractionAllowedMentions::Default => {
                    panic!(
                        "message containing a user tag must carry an explicit user allowlist or suppress mentions entirely"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn raw_jopacoin_subscribes_the_thread_then_invokes_the_shared_neon_observer() {
    let database = database_with_players(&[(10, "Creator"), (20, "Spectator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    let observer = Arc::new(RecordingJoinObserver::default());
    provider
        .set_join_observer(observer.clone())
        .expect("attach shared observer");
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    let message_id = to_u64(lobby.message_ids.message_id.expect("lobby message").0)
        .expect("Discord lobby message");
    transport.set_user(DiscordUserSnapshot {
        user_id: 20,
        display_name: "Fetched Spectator".to_owned(),
        account_username: "fetched-spectator-account".to_owned(),
        is_bot: false,
    });
    let reaction = |user_id, name: Option<&str>| RawReactionEvent {
        kind: RawReactionKind::Add,
        guild_id: Some(42),
        channel_id: 700,
        message_id,
        user_id,
        actor_is_bot: Some(false),
        actor_display_name: name.map(str::to_owned),
        emoji: RawReactionEmoji::custom(JOPACOIN_EMOJI_ID, "jopacoin", false),
    };

    provider
        .raw_reaction_observer()
        .observe(reaction(20, None))
        .await
        .expect("gamba reaction");
    let gamba = observer.gamba.lock().expect("gamba events").clone();
    assert_eq!(
        gamba,
        vec![LobbyGambaSpectator {
            guild_id: 42,
            player_id: 20,
            player_display_name: "Fetched Spectator".to_owned(),
            channel_id: 700,
        }]
    );
    let sent = transport.sent_messages();
    assert!(sent.iter().any(|sent| {
        sent.message.response.content
            == format!("{JOPACOIN_EMOTE} Fetched Spectator is here for the gamba! <@20>")
            && sent.message.response.allowed_mentions
                == InteractionAllowedMentions::Users(BTreeSet::from([20]))
    }));

    provider
        .raw_reaction_observer()
        .observe(reaction(10, Some("Creator")))
        .await
        .expect("seated player gamba is ignored");
    assert_eq!(observer.gamba.lock().expect("gamba events").len(), 1);
}

#[tokio::test]
async fn legacy_sword_reaction_is_not_seeded_and_is_inert() {
    let database = database_with_players(&[(10, "Creator"), (20, "Eager")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 10, "Creator", Vec::new()).await;
    let message_id = lobby_message_id(&provider, LobbyKind::Open);
    assert!(
        !transport
            .state
            .lock()
            .expect("transport state")
            .messages
            .get(&(700, message_id))
            .expect("lobby message recorded")
            .reactions
            .contains(&DiscordEmoji::unicode(LEGACY_SWORD_EMOJI))
    );
    let sent_before = transport.sent_messages().len();
    for (kind, id, user_id) in [
        (RawReactionKind::Add, message_id, 20),
        (RawReactionKind::Remove, message_id, 20),
        (RawReactionKind::Add, message_id + 999, 20),
        (RawReactionKind::Add, message_id, 10),
    ] {
        provider
            .raw_reaction_observer()
            .observe(raw_sword(kind, id, user_id))
            .await
            .expect("legacy sword is inert");
    }
    assert_eq!(transport.sent_messages().len(), sent_before);
    assert_eq!(
        lobby_snapshot(&provider, LobbyKind::Open).players,
        BTreeSet::from([AppUserId(10)])
    );
}

#[tokio::test]
async fn stale_sibling_roster_is_blocked_before_and_after_a_pending_match_commits() {
    use cama_db::match_runtime::{PendingMatchRepository, PendingMatchState};

    let database = database_with_players(&[(10, "Dual queue")]);
    let provider = provider_for(&database, Arc::new(RecordingTransport::default()));
    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        dispatch_command(
            &provider,
            "lobby",
            10,
            "Dual queue",
            vec![lobby_option(kind)],
        )
        .await;
    }
    let lobbies = provider.match_lobby_port();
    let pending = PendingMatchRepository::new(database.path());
    let pool = BTreeSet::from([10]);
    assert!(matches!(
        lobbies
            .reserve_new_match_players(42, LobbyKind::Open, &pool, &pending)
            .await
            .unwrap(),
        NewMatchReservation::Reserved
    ));
    assert!(matches!(
        lobbies
            .reserve_new_match_players(42, LobbyKind::LowSkill, &pool, &pending)
            .await
            .unwrap(),
        NewMatchReservation::Unavailable
    ));
    let match_row = pending
        .create_pending_match(
            42,
            &PendingMatchState {
                radiant_team_ids: vec![10],
                ..PendingMatchState::default()
            },
        )
        .unwrap();
    lobbies.release_players(42, LobbyKind::Open, &pool);
    assert!(
        matches!(lobbies.reserve_new_match_players(42, LobbyKind::LowSkill, &pool, &pending).await.unwrap(), NewMatchReservation::Pending(ids) if ids == vec![10])
    );
    pending
        .delete_pending_match(42, match_row.pending_match_id)
        .unwrap();
    assert!(matches!(
        lobbies
            .reserve_new_match_players(42, LobbyKind::LowSkill, &pool, &pending)
            .await
            .unwrap(),
        NewMatchReservation::Reserved
    ));
}

#[test]
fn low_priority_queue_ban_tracks_assignment_across_both_lobbies() {
    let database = database_with_players(&[(10, "Player")]);
    let repository = LowPriorityRepository::new(database.path());
    let moderation = SqliteLobbyModeration::new(database.path());
    let assignment = SetLowPriorityInput::new(10, Some(42), 900, None);
    repository.set_low_priority(&assignment).unwrap();
    let db = rusqlite::Connection::open(database.path()).unwrap();
    db.execute("UPDATE low_priority_state SET created_at = datetime(100, 'unixepoch'), updated_at = CURRENT_TIMESTAMP", []).unwrap();
    let players = BTreeSet::from([AppUserId(10)]);
    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        let scope = LobbyScope::new(AppGuildId(42), kind);
        let blocked = |now| {
            moderation
                .active_suspension(AppUserId(10), scope, now)
                .unwrap()
                .is_some()
        };
        assert!(blocked(86_499));
        assert!(!blocked(86_500));
        assert!(moderation.any_suspended(&players, scope, 86_499).unwrap());
        assert!(!moderation.any_suspended(&players, scope, 86_500).unwrap());
        assert!(
            !moderation
                .any_suspended(&players, LobbyScope::new(AppGuildId(43), kind), 86_499)
                .unwrap()
        );
    }
    repository.set_low_priority(&assignment).unwrap();
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let now = unix_now_precise() as i64;
    assert!(moderation.any_suspended(&players, scope, now).unwrap());
    repository
        .clear_low_priority(10, Some(42), 900, None)
        .unwrap();
    assert!(!moderation.any_suspended(&players, scope, now).unwrap());
}

#[test]
fn reservation_checks_only_selected_players_and_closes_expired_suspensions() {
    let database = database_with_players(&[(10, "Expired"), (20, "Suspended")]);
    let moderation = SqliteLobbyModeration::new(database.path());
    let service = ModerationService::new(moderation.repository.clone());
    for (id, expires_at) in [(10, 500), (20, 900)] {
        service
            .create_suspension(CreateSuspension {
                discord_id: id,
                guild_id: Some(42),
                actor_id: 900,
                reason: "test",
                scope: SuspensionScope::Open,
                completion: SuspensionCompletion::Time,
                expires_at: Some(expires_at),
                matches: None,
                source: ModerationSource::Admin,
                replace: false,
                pending_match_watermark: None,
                now: 100,
            })
            .unwrap();
    }
    let open = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let low = LobbyScope::new(AppGuildId(42), LobbyKind::LowSkill);
    let both = BTreeSet::from([AppUserId(10), AppUserId(20)]);
    assert!(
        !moderation
            .any_suspended(&BTreeSet::from([AppUserId(10)]), open, 600)
            .unwrap()
    );
    assert!(
        !moderation
            .repository
            .suspension(10, Some(42))
            .unwrap()
            .unwrap()
            .active
    );
    assert!(!moderation.any_suspended(&both, low, 600).unwrap());
    assert!(moderation.any_suspended(&both, open, 600).unwrap());

    // A separate open-only suspension survives both placement and release.
    let low_priority = LowPriorityRepository::new(database.path());
    low_priority
        .set_low_priority(&SetLowPriorityInput::new(20, Some(42), 900, None))
        .unwrap();
    assert!(matches!(
        moderation
            .active_suspension(AppUserId(20), open, 600)
            .unwrap(),
        Some(LobbyRestriction::Suspension(_))
    ));
    assert!(matches!(
        moderation
            .active_suspension(AppUserId(20), low, 600)
            .unwrap(),
        Some(LobbyRestriction::LowPriority { .. })
    ));
    low_priority
        .clear_low_priority(20, Some(42), 900, None)
        .unwrap();
    assert!(!moderation.any_suspended(&both, low, 600).unwrap());
    assert!(moderation.any_suspended(&both, open, 600).unwrap());
}

#[tokio::test]
async fn suspension_and_first_day_of_low_priority_block_private_joins() {
    let database =
        database_with_players(&[(10, "Creator"), (20, "Suspended"), (30, "Low Priority")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let now = unix_now_precise() as i64;
    ModerationService::new(ModerationRepository::new(database.path()))
        .create_suspension(CreateSuspension {
            discord_id: 20,
            guild_id: Some(42),
            actor_id: 900,
            reason: "Take a matchmaking break",
            scope: SuspensionScope::Open,
            completion: SuspensionCompletion::Time,
            expires_at: Some(now + 3_600),
            matches: None,
            source: ModerationSource::Admin,
            replace: false,
            pending_match_watermark: None,
            now,
        })
        .expect("seed active lobby suspension");
    LowPriorityRepository::new(database.path())
        .set_low_priority(&SetLowPriorityInput::new(
            30,
            Some(42),
            900,
            Some("Play low-priority matches".to_owned()),
        ))
        .expect("seed active low-priority state");

    let sent_before = transport.sent_messages().len();
    let button = join_via_button(&provider, LobbyKind::Open, 20, "Suspended").await;
    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(20))
    );
    {
        let content = only_ephemeral_followup(&button);
        assert!(
            content.contains("suspended from 🍽️ All You Can Feed"),
            "{content}"
        );
        assert!(content.contains("Reason: Take a matchmaking break"));
        let state = transport.state.lock().expect("transport state");
        assert_eq!(
            state.sent.len(),
            sent_before,
            "a button refusal is ephemeral: nothing about the suspension is posted publicly"
        );
        assert!(
            state.direct_messages.is_empty(),
            "no DM is needed when the reply itself is private"
        );
    }

    let slash = dispatch_command(
        &provider,
        "join",
        20,
        "Suspended",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    {
        let captured = slash.captured.lock().expect("slash responses");
        assert_eq!(captured.deferred, [true]);
        let response = captured.followups.last().expect("slash rejection");
        assert!(response.ephemeral);
        assert!(
            response
                .content
                .contains("suspended from 🍽️ All You Can Feed")
        );
        assert!(
            response
                .content
                .contains("Reason: Take a matchmaking break")
        );
    }

    let blocked = join_via_button(&provider, LobbyKind::Open, 30, "Low Priority").await;
    let message = only_ephemeral_followup(&blocked);
    assert!(
        message.contains("low priority") && message.contains("<t:"),
        "{message}"
    );
    assert!(!message.contains("Play low-priority matches"));
    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(30))
    );

    rusqlite::Connection::open(database.path()).unwrap().execute(
        "UPDATE low_priority_state SET created_at = datetime('now', '-1 day') WHERE discord_id = 30",
        [],
    ).unwrap();
    join_via_button(&provider, LobbyKind::Open, 30, "Low Priority").await;
    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(30)),
        "the player can queue to serve low priority after one day"
    );
}

#[tokio::test]
async fn ready_recovery_repaints_persisted_lobbies_and_removes_legacy_reactions() {
    let database = database_with_players(&[(10, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    let channel_id = to_u64(lobby.message_ids.channel_id.expect("channel").0).expect("channel id");
    let message_id = to_u64(lobby.message_ids.message_id.expect("message").0).expect("message id");
    transport.seed_reaction(
        channel_id,
        message_id,
        DiscordEmoji {
            name: "frogling".to_owned(),
            id: Some(LEGACY_FROGLING_EMOJI_ID),
        },
    );
    transport.seed_reaction(
        channel_id,
        message_id,
        DiscordEmoji::unicode(LEGACY_SWORD_EMOJI),
    );
    let edits_before = transport.edit_count();

    let report = provider
        .gateway_observer()
        .ready_recovery(ReadyRecoveryContext::new(
            Arc::<[u64]>::from([42]),
            Arc::new(NoMembers),
        ))
        .await;
    assert_eq!(report.observer, "lobby-message-reconciliation");
    assert_eq!(report.guilds_attempted, 1);
    assert_eq!(report.guilds_refreshed, 1);
    assert!(report.failures.is_empty());
    let state = transport.state.lock().expect("transport state");
    assert!(state.edits.len() > edits_before);
    assert!(
        state
            .cleared_reactions
            .iter()
            .any(|(_, _, emoji)| { emoji.id == Some(LEGACY_FROGLING_EMOJI_ID) })
    );
    assert!(state.cleared_reactions.iter().any(|(channel, id, emoji)| {
        *channel == channel_id
            && *id == message_id
            && *emoji == DiscordEmoji::unicode(LEGACY_SWORD_EMOJI)
    }));
}

#[tokio::test]
async fn inferred_creator_reset_runs_cleanup_and_clears_the_existing_schema_row() {
    let database = database_with_players(&[(10, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    let observer = Arc::new(RecordingJoinObserver::default());
    provider
        .set_join_observer(observer.clone())
        .expect("attach reset observer");
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let responder = dispatch_command(&provider, "resetlobby", 10, "Creator", Vec::new()).await;
    assert!(
        provider
            .handler
            .state
            .service
            .get_lobby(LobbyScope::new(AppGuildId(42), LobbyKind::Open))
            .is_none()
    );
    assert!(
        ReadycheckRepository::new(database.path())
            .load(
                LobbyScope::new(AppGuildId(42), LobbyKind::Open).lobby_id(),
                Some(42),
            )
            .expect("read cleared lobby row")
            .is_none()
    );
    let state = transport.state.lock().expect("transport state");
    assert_eq!(state.archived.len(), 1);
    assert_eq!(state.unpinned.len(), 1);
    drop(state);
    assert_eq!(
        *observer.resets.lock().expect("reset observer"),
        vec![(42, LobbyKind::Open)]
    );
    let captured = responder.captured.lock().expect("responses");
    assert_eq!(captured.deferred, [true]);
    assert!(captured.followups.iter().any(|response| {
        response.ephemeral
            && response.allowed_mentions == InteractionAllowedMentions::None
            && response.content.to_lowercase().contains("reset")
    }));
}

#[tokio::test]
async fn daily_reset_closes_left_over_lobbies_like_a_manual_reset() {
    let database = database_with_players(&[(10, "Creator"), (20, "Second")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    let observer = Arc::new(RecordingJoinObserver::default());
    provider
        .set_join_observer(observer.clone())
        .expect("attach reset observer");
    create_lobby_and_join_player(&provider, LobbyKind::Open, 10, "Creator", 20, "Second").await;
    let now = chrono::Utc::now();

    assert_eq!(provider.handler.reset_left_over_lobbies(now).await, 0);
    assert_eq!(lobby_snapshot(&provider, LobbyKind::Open).players.len(), 2);

    let next_day = now + chrono::Duration::days(1);
    assert_eq!(provider.handler.reset_left_over_lobbies(next_day).await, 1);
    assert_eq!(provider.handler.reset_left_over_lobbies(next_day).await, 0);

    assert!(provider.handler.state.service.open_lobbies().is_empty());
    let restarted = provider_for(&database, transport.clone());
    assert!(restarted.handler.state.service.open_lobbies().is_empty());
    let state = transport.state.lock().expect("transport state");
    assert_eq!(state.archived.len(), 1);
    assert_eq!(state.unpinned.len(), 1);
    assert!(state.direct_messages.is_empty());
    drop(state);
    assert_eq!(
        *observer.resets.lock().expect("reset observer"),
        vec![(42, LobbyKind::Open)]
    );
}

#[tokio::test]
async fn daily_reset_waits_for_a_pending_match() {
    let database = database_with_players(&[(10, "Creator"), (20, "Second")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    create_lobby_and_join_player(&provider, LobbyKind::Open, 10, "Creator", 20, "Second").await;
    let pending = pending_radio_match(&database, 1, None);
    let next_day = chrono::Utc::now() + chrono::Duration::days(1);

    assert_eq!(provider.handler.reset_left_over_lobbies(next_day).await, 0);
    assert_eq!(lobby_snapshot(&provider, LobbyKind::Open).players.len(), 2);

    cama_db::match_runtime::PendingMatchRepository::new(database.path())
        .delete_pending_match(42, pending.pending_match_id)
        .expect("delete pending match");
    assert_eq!(provider.handler.reset_left_over_lobbies(next_day).await, 1);
}

#[tokio::test]
async fn kind_scoped_reset_survives_restart_and_keeps_the_sibling_lobby() {
    let database = database_with_players(&[(10, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        dispatch_command(&provider, "lobby", 10, "Creator", vec![lobby_option(kind)]).await;
    }
    dispatch_command(
        &provider,
        "resetlobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::LowSkill)],
    )
    .await;

    let restarted = provider_for(&database, transport);
    let service = &restarted.handler.state.service;
    assert!(
        service
            .get_lobby(LobbyScope::new(AppGuildId(42), LobbyKind::Open))
            .is_some_and(|lobby| lobby.players.contains(&AppUserId(10)))
    );
    assert!(
        service
            .get_lobby(LobbyScope::new(AppGuildId(42), LobbyKind::LowSkill))
            .is_none()
    );
}

#[test]
fn test_kick_reason_is_optional_and_privately_bounded() {
    let database = database_with_players(&[]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport);
    let registry = registry_for(&provider);
    let kick = registry
        .commands()
        .find(|command| command.name == "kick")
        .expect("registered kick command");
    let reason = kick
        .options
        .iter()
        .find(|option| option.name == "reason")
        .expect("optional kick reason");

    assert!(!reason.required);
    assert_eq!(reason.min_length, Some(3));
    assert_eq!(reason.max_length, Some(300));
}

#[tokio::test]
async fn test_kick_updates_message() {
    let database = database_with_players(&[(1, "Admin"), (42, "Target")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for_admin(&database, transport.clone(), 1);
    create_lobby_and_join_player(&provider, LobbyKind::Open, 1, "Admin", 42, "Target").await;
    let edits_before = transport.state.lock().expect("transport state").edits.len();

    let responder = dispatch_command(
        &provider,
        "kick",
        1,
        "Admin",
        vec![player_option(42, "Target")],
    )
    .await;

    let state = transport.state.lock().expect("transport state");
    assert!(state.edits.len() > edits_before);
    drop(state);
    let captured = responder.captured.lock().expect("responses");
    assert_eq!(captured.deferred, [true]);
    assert!(captured.followups.iter().any(|response| {
        response.ephemeral
            && response.content == format!("✅ Kicked Target from {}.", LobbyKind::Open.label())
    }));
}

#[tokio::test]
async fn test_creator_who_left_lobby_can_no_longer_kick() {
    let database = database_with_players(&[(7, "Creator"), (42, "Target")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport);
    create_lobby_and_join_player(&provider, LobbyKind::Open, 7, "Creator", 42, "Target").await;
    assert!(
        provider
            .handler
            .state
            .service
            .leave_lobby(
                AppUserId(7),
                LobbyScope::new(AppGuildId(42), LobbyKind::Open),
            )
            .expect("creator leaves lobby")
    );

    let responder = dispatch_command(
        &provider,
        "kick",
        7,
        "Creator",
        vec![player_option(42, "Target")],
    )
    .await;

    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(42))
    );
    let captured = responder.captured.lock().expect("responses");
    assert!(
        captured.followups.iter().any(|response| {
            response.ephemeral && response.content.contains("Permission denied")
        })
    );
}

#[tokio::test]
async fn test_creator_kick_audits_optional_reason_without_posting_it_publicly() {
    let database = database_with_players(&[(10, "Creator"), (20, "Target")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    join_via_button(&provider, LobbyKind::Open, 20, "Target").await;

    dispatch_command(
        &provider,
        "kick",
        10,
        "Creator",
        vec![
            player_option(20, "Target"),
            reason_option("repeated ready-check griefing"),
        ],
    )
    .await;

    let history = ModerationRepository::new(database.path())
        .history(Some(42), Some(20), 50, 0)
        .expect("moderation history");
    assert_eq!(history.len(), 1);
    assert_eq!(
        history[0].event_type,
        cama_db::moderation::ModerationEventType::Kick
    );
    assert_eq!(history[0].scope, Some(SuspensionScope::Open));
    assert_eq!(history[0].source, ModerationSource::Creator);
    assert_eq!(history[0].actor_id, Some(10));
    assert_eq!(
        history[0].reason.as_deref(),
        Some("repeated ready-check griefing")
    );
    let state = transport.state.lock().expect("transport state");
    assert_eq!(state.direct_messages.len(), 1);
    assert!(
        state.direct_messages[0]
            .1
            .response
            .content
            .contains("repeated ready-check griefing")
    );
    assert!(state.sent.iter().all(|sent| {
        !sent
            .message
            .response
            .content
            .contains("repeated ready-check griefing")
    }));
}

#[tokio::test]
async fn test_admin_kick_clears_both_lobbies_with_a_single_dm() {
    let database = database_with_players(&[(1, "Admin"), (42, "Target"), (99, "Owner")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for_admin(&database, transport.clone(), 1);
    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        create_lobby_and_join_player(&provider, kind, 99, "Owner", 42, "Target").await;
    }

    let responder = dispatch_command(
        &provider,
        "kick",
        1,
        "Admin",
        vec![player_option(42, "Target"), reason_option("queue griefing")],
    )
    .await;

    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        assert!(
            !lobby_snapshot(&provider, kind)
                .players
                .contains(&AppUserId(42))
        );
    }
    let history = ModerationRepository::new(database.path())
        .history(Some(42), Some(42), 50, 0)
        .expect("moderation history");
    assert_eq!(history.len(), 2);
    assert_eq!(
        history.iter().map(|event| event.scope).collect::<Vec<_>>(),
        vec![Some(SuspensionScope::Lowskill), Some(SuspensionScope::Open)]
    );
    assert!(
        history
            .iter()
            .all(|event| event.source == ModerationSource::Admin)
    );
    let state = transport.state.lock().expect("transport state");
    assert_eq!(state.direct_messages.len(), 1);
    let dm = &state.direct_messages[0].1.response.content;
    assert!(dm.contains("queue griefing"));
    assert!(dm.contains(LobbyKind::Open.label()));
    assert!(dm.contains(LobbyKind::LowSkill.label()));
    drop(state);
    let captured = responder.captured.lock().expect("responses");
    assert!(captured.followups.iter().any(|response| {
        response.content.contains(LobbyKind::Open.label())
            && response.content.contains(LobbyKind::LowSkill.label())
    }));
}

#[tokio::test]
async fn test_creator_kick_reaches_only_the_lobby_they_opened() {
    let database = database_with_players(&[(7, "Creator"), (42, "Target"), (99, "Owner")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport);
    create_lobby_and_join_player(&provider, LobbyKind::Open, 7, "Creator", 42, "Target").await;
    create_lobby_and_join_player(&provider, LobbyKind::LowSkill, 99, "Owner", 42, "Target").await;

    let responder = dispatch_command(
        &provider,
        "kick",
        7,
        "Creator",
        vec![player_option(42, "Target")],
    )
    .await;

    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(42))
    );
    assert!(
        lobby_snapshot(&provider, LobbyKind::LowSkill)
            .players
            .contains(&AppUserId(42))
    );
    let captured = responder.captured.lock().expect("responses");
    let response = captured.followups.last().expect("kick response");
    assert!(response.content.contains(LobbyKind::Open.label()));
    assert!(!response.content.contains(LobbyKind::LowSkill.label()));
}

#[tokio::test]
async fn test_non_creator_cannot_kick_from_either_lobby() {
    let database = database_with_players(&[(7, "Member"), (42, "Target"), (99, "Owner")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport);
    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        create_lobby_and_join_player(&provider, kind, 99, "Owner", 7, "Member").await;
        join_via_button(&provider, kind, 42, "Target").await;
    }

    let responder = dispatch_command(
        &provider,
        "kick",
        7,
        "Member",
        vec![player_option(42, "Target")],
    )
    .await;

    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        assert!(
            lobby_snapshot(&provider, kind)
                .players
                .contains(&AppUserId(42))
        );
    }
    let captured = responder.captured.lock().expect("responses");
    assert!(
        captured.followups.iter().any(|response| {
            response.ephemeral && response.content.contains("Permission denied")
        })
    );
}

#[tokio::test]
async fn live_readycheck_reaches_quorum_once_with_explicit_user_allowlists() {
    let database = database_with_players(&[(10, "Creator"), (20, "Second")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    join_via_button(&provider, LobbyKind::Open, 20, "Second").await;
    for (user_id, display_name) in [(10, "Creator"), (20, "Second")] {
        transport.set_member(
            42,
            DiscordGuildMemberSnapshot {
                user_id,
                display_name: display_name.to_owned(),
                presence: DiscordPresence::Online,
                in_voice: false,
                deafened: false,
                activities: Vec::new(),
            },
        );
    }

    dispatch_command(
        &provider,
        "readycheck",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let announcement = format!("{}\n<@10> <@20>", ready_announcement(LobbyKind::Open, 2));
    let sent = transport.sent_messages();
    assert_eq!(
        sent.iter()
            .filter(|sent| sent.message.response.content == announcement)
            .count(),
        1,
        "one readycheck generation emits the quorum announcement exactly once"
    );
    assert!(
        sent.iter().any(|sent| {
            sent.channel_id == 9
                && sent.message.response.content == announcement
                && sent.message.response.allowed_mentions
                    == InteractionAllowedMentions::Users(BTreeSet::from([10, 20]))
        }),
        "the quorum announcement pings the confirmed players"
    );
    assert!(sent.iter().filter(|sent| sent.message.response.content.contains("<@")).all(
        |sent| matches!(sent.message.response.allowed_mentions, InteractionAllowedMentions::Users(ref users) if !users.is_empty())
            || sent.message.response.allowed_mentions == InteractionAllowedMentions::None
    ));
}

#[tokio::test]
async fn readycheck_below_minimum_player_count_is_rejected() {
    let database = database_with_players(&[(10, "Creator"), (20, "Second")]);
    let transport = Arc::new(RecordingTransport::default());
    let mut config = runtime_config();
    config.min_readycheck_players = MINIMUM_READYCHECK_PLAYERS;
    let provider = LobbyRegistrationProvider::new(
        database.path(),
        config,
        Arc::new(DraftStateManager::default()),
        transport.clone(),
    )
    .expect("construct lobby provider with a minimum ready-check floor");
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_command(
        &provider,
        "join",
        20,
        "Second",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let messages_before_readycheck = transport.sent_messages().len();

    let responder = dispatch_command(
        &provider,
        "readycheck",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let captured = responder.captured.lock().expect("responses");
    assert_eq!(captured.followups.len(), 1);
    assert_eq!(
        captured.followups[0].content,
        format!(
            "❌ Need at least {MINIMUM_READYCHECK_PLAYERS} players to ready check — you have 2."
        )
    );
    assert!(captured.followups[0].ephemeral);
    assert_eq!(
        transport.sent_messages().len(),
        messages_before_readycheck,
        "a rejected ready check must not post anything into the lobby thread"
    );
}

#[tokio::test]
async fn readycheck_explains_status_join_age_and_automatic_confirmations() {
    let database = database_with_players(&[
        (10, "Creator"),
        (20, "Voice"),
        (30, "Dota"),
        (40, "Away"),
        (50, "Recent"),
        (60, "Legacy"),
    ]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    for (player_id, name) in [
        (20, "Voice"),
        (30, "Dota"),
        (40, "Away"),
        (50, "Recent"),
        (60, "Legacy"),
    ] {
        join_via_button(&provider, LobbyKind::Open, player_id, name).await;
    }

    let repository = ReadycheckRepository::new(database.path());
    let mut persisted = repository
        .load(scope.lobby_id(), Some(42))
        .expect("load lobby row")
        .expect("persisted lobby");
    let now = unix_now_precise();
    persisted.player_join_times = BTreeMap::from([
        (10, now - 3_605.0),
        (20, now - 1_205.0),
        (30, now - 1_205.0),
        (40, now - 1_205.0),
        (50, now - 305.0),
    ]);
    repository.save(&persisted).expect("age lobby signups");

    let restarted = provider_for(&database, transport.clone());
    for member in [
        DiscordGuildMemberSnapshot {
            user_id: 10,
            display_name: "Creator".to_owned(),
            presence: DiscordPresence::Online,
            in_voice: false,
            deafened: false,
            activities: Vec::new(),
        },
        DiscordGuildMemberSnapshot {
            user_id: 20,
            display_name: "Voice".to_owned(),
            presence: DiscordPresence::Offline,
            in_voice: true,
            deafened: true,
            activities: Vec::new(),
        },
        DiscordGuildMemberSnapshot {
            user_id: 30,
            display_name: "Dota".to_owned(),
            presence: DiscordPresence::Idle,
            in_voice: false,
            deafened: false,
            activities: vec!["Dota 2".to_owned()],
        },
        DiscordGuildMemberSnapshot {
            user_id: 40,
            display_name: "Away".to_owned(),
            presence: DiscordPresence::Offline,
            in_voice: false,
            deafened: false,
            activities: Vec::new(),
        },
        DiscordGuildMemberSnapshot {
            user_id: 50,
            display_name: "Recent".to_owned(),
            presence: DiscordPresence::Offline,
            in_voice: false,
            deafened: false,
            activities: Vec::new(),
        },
        DiscordGuildMemberSnapshot {
            user_id: 60,
            display_name: "Legacy".to_owned(),
            presence: DiscordPresence::Online,
            in_voice: false,
            deafened: false,
            activities: Vec::new(),
        },
    ] {
        transport.set_member(42, member);
    }
    let sent_before = transport.sent_messages().len();

    dispatch_command(
        &restarted,
        "readycheck",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let sent = transport.sent_messages();
    let observed = sent[sent_before..]
        .iter()
        .map(|sent| {
            (
                sent.channel_id,
                sent.message.response.content.clone(),
                sent.message
                    .response
                    .embeds
                    .iter()
                    .filter_map(|embed| embed.title.clone())
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    let embed = sent[sent_before..]
        .iter()
        .flat_map(|sent| &sent.message.response.embeds)
        .find(|embed| {
            embed
                .title
                .as_deref()
                .is_some_and(|title| title.ends_with("All You Can Feed Ready Check"))
        })
        .unwrap_or_else(|| panic!("missing readycheck embed in: {observed:?}"));
    let field = |name: &str| {
        embed
            .fields
            .iter()
            .find(|field| field.name == name)
            .unwrap_or_else(|| panic!("missing readycheck field {name:?}: {:?}", embed.fields))
    };
    assert_eq!(
        field("✅ Likely Active (3)").value,
        "Voice 🔇🔴 (joined 20m ago)\nDota 🎮🟡 (joined 20m ago)\nLegacy 🟢 (join time unknown)"
    );
    assert_eq!(
        field("⚠️ Possibly AFK (1)").value,
        "Away 🔴 (joined 20m ago)"
    );
    assert_eq!(
        field("✅ Confirmed Ready (2)").value,
        "Creator 🟢 (joined 1h ago)\nRecent 🆕🔴 (joined 5m ago)"
    );
}

#[tokio::test]
async fn readycheck_sweep_publicly_names_removed_players_in_the_lobby_thread() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport.clone()).await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let thread_id = to_u64(
        lobby_snapshot(&provider, LobbyKind::Open)
            .message_ids
            .thread_id
            .expect("lobby thread")
            .0,
    )
    .expect("Discord lobby thread");
    let sent_before = transport.sent_messages().len();
    let edits_before = transport.edit_count();

    let removed = provider
        .handler
        .sweep_due_readychecks(unix_now_precise())
        .await;

    assert_eq!(removed, 2);
    assert_eq!(
        lobby_snapshot(&provider, LobbyKind::Open).players,
        BTreeSet::from([AppUserId(10)]),
        "only the confirmed player stays in the lobby"
    );
    let sent = transport.sent_messages();
    assert!(
        sent[sent_before..].iter().all(|sent| !sent
            .message
            .response
            .content
            .to_lowercase()
            .contains("ready check reminder")),
        "a worker waking after expiry must not send the missed halfway reminder"
    );
    let notice = sent[sent_before..]
        .iter()
        .find(|sent| {
            sent.message
                .response
                .content
                .starts_with("🧹 Removed (didn't confirm the last ready check):")
        })
        .expect("public sweep notice");
    assert_eq!(notice.channel_id, thread_id);
    assert_eq!(
        notice.message.response.content,
        "🧹 Removed (didn't confirm the last ready check): Away One (<@20>) Away Two (<@30>) — rejoin All You Can Feed with `/join`."
    );
    assert_eq!(
        notice.message.response.allowed_mentions,
        InteractionAllowedMentions::Users(BTreeSet::from([20, 30]))
    );
    assert_eq!(
        provider
            .handler
            .state
            .readychecks
            .readycheck_generation(scope),
        None,
        "the sweep retires the ready check"
    );
    assert!(
        transport.edit_count() > edits_before,
        "the lobby display must be repainted after the sweep"
    );
    assert!(
        transport
            .state
            .lock()
            .expect("transport state")
            .direct_messages
            .is_empty(),
        "the sweep notice is public-only"
    );

    assert_eq!(
        provider
            .handler
            .sweep_due_readychecks(unix_now_precise() + 3_600.0)
            .await,
        0,
        "one ready check sweeps once"
    );
}

#[tokio::test]
async fn readycheck_sweep_waits_for_the_response_deadline() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport).await;
    dispatch_command(
        &provider,
        "readycheck",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let posted_at = provider
        .handler
        .state
        .readychecks
        .readycheck_generation(LobbyScope::new(AppGuildId(42), LobbyKind::Open))
        .expect("posted ready check")
        .created_at;

    assert_eq!(
        provider
            .handler
            .sweep_due_readychecks(posted_at + 419.0)
            .await,
        0
    );
    assert_eq!(lobby_snapshot(&provider, LobbyKind::Open).players.len(), 3);

    assert_eq!(
        provider
            .handler
            .sweep_due_readychecks(posted_at + 420.0)
            .await,
        2
    );
    assert_eq!(
        lobby_snapshot(&provider, LobbyKind::Open).players,
        BTreeSet::from([AppUserId(10)])
    );
}

#[tokio::test]
async fn halfway_readycheck_reminder_pings_outstanding_members_once_in_the_original_thread() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport.clone()).await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    dispatch_command(
        &provider,
        "readycheck",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let generation = provider
        .handler
        .state
        .readychecks
        .readycheck_generation(scope)
        .unwrap();
    assert_eq!(generation.reacted, BTreeSet::from([AppUserId(10)]));
    // This player was present at publication but has since left the guild.
    transport.state.lock().unwrap().members.remove(&(42, 30));
    let sent_before = transport.sent_messages().len();

    assert_eq!(
        provider
            .handler
            .sweep_due_readychecks(generation.created_at + 209.0)
            .await,
        0
    );
    assert_eq!(transport.sent_messages().len(), sent_before);
    assert_eq!(
        provider
            .handler
            .sweep_due_readychecks(generation.created_at + 210.0)
            .await,
        0
    );
    let sent = transport.sent_messages();
    let [reminder] = &sent[sent_before..] else {
        panic!("expected exactly one public halfway reminder");
    };
    let thread = u64::try_from(generation.channel_id.0).unwrap();
    assert_eq!(reminder.channel_id, thread);
    let content = &reminder.message.response.content;
    assert!(
        content.to_lowercase().contains("ready check reminder"),
        "{content}"
    );
    assert!(
        content.contains(&format!(
            "https://discord.com/channels/42/{thread}/{}",
            generation.message_id.0
        )),
        "{content}"
    );
    assert!(content.contains("<@20>"), "{content}");
    assert!(
        !content.contains("<@10>") && !content.contains("<@30>"),
        "{content}"
    );
    assert_eq!(
        reminder.message.response.allowed_mentions,
        InteractionAllowedMentions::Users(BTreeSet::from([20]))
    );
    let key = format!(
        "readycheck-reminder:{}:{}",
        generation.message_id.0, generation.sweep_due_at as i64
    );
    assert_eq!(
        transport.state.lock().unwrap().delivery_keys[&(thread, key)].message_id,
        reminder.message_id,
    );

    assert_eq!(
        provider
            .handler
            .sweep_due_readychecks(generation.created_at + 211.0)
            .await,
        0
    );
    assert_eq!(
        transport.sent_messages().len(),
        sent.len(),
        "the next wake must not ping again"
    );
    assert_eq!(lobby_snapshot(&provider, LobbyKind::Open).players.len(), 3);
}

#[tokio::test]
async fn halfway_readycheck_reminder_skips_confirmed_players_and_leavers() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport.clone()).await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let state = &provider.handler.state;
    let generation = state.readychecks.readycheck_generation(scope).unwrap();
    assert!(state.readychecks.add_readycheck_reaction(
        scope,
        AppUserId(20),
        generation.message_id,
        unix_now_precise(),
    ));
    assert_eq!(state.service.leave_lobby(AppUserId(30), scope), Ok(true));
    let sent_before = transport.sent_messages().len();

    assert_eq!(
        provider
            .handler
            .sweep_due_readychecks(generation.created_at + 210.0)
            .await,
        0
    );
    assert_eq!(transport.sent_messages().len(), sent_before);
}

#[tokio::test]
async fn readycheck_sweep_keeps_players_reserved_by_an_in_flight_match() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport).await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    assert!(
        provider
            .handler
            .state
            .service
            .reserve_lobby_players(&BTreeSet::from([AppUserId(20)]), scope)
    );

    let removed = provider
        .handler
        .sweep_due_readychecks(unix_now_precise())
        .await;

    assert_eq!(removed, 1);
    assert_eq!(
        lobby_snapshot(&provider, LobbyKind::Open).players,
        BTreeSet::from([AppUserId(10), AppUserId(20)])
    );
}

#[tokio::test]
async fn swept_readycheck_expires_and_stops_updating() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport.clone()).await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let thread_id = to_u64(
        lobby_snapshot(&provider, LobbyKind::Open)
            .message_ids
            .thread_id
            .expect("lobby thread")
            .0,
    )
    .expect("Discord lobby thread");
    let readycheck_edits = || {
        transport
            .state
            .lock()
            .expect("transport state")
            .edits
            .iter()
            .filter(|(channel, message, _)| *channel == thread_id && *message == 5_000)
            .map(|(_, _, message)| message.response.clone())
            .collect::<Vec<_>>()
    };

    provider
        .handler
        .sweep_due_readychecks(unix_now_precise())
        .await;

    let repaints = readycheck_edits();
    assert_eq!(repaints.len(), 1, "the sweep repaints the ready check once");
    let embed = &repaints[0].embeds[0];
    assert_eq!(
        embed.description.as_deref(),
        Some("⌛ This ready check has expired. Run `/readycheck` to start a new one.")
    );
    assert_eq!(
        embed.footer.as_deref(),
        Some("Expired — reactions no longer count")
    );
    assert_eq!(
        embed
            .fields
            .iter()
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>(),
        ["✅ Confirmed Ready (1)"],
        "an expired ready check lists only the players who confirmed"
    );

    // A late joiner and a late reaction must leave the expired message alone.
    join_via_button(&provider, LobbyKind::Open, 20, "Away One").await;
    for kind in [RawReactionKind::Add, RawReactionKind::Remove] {
        provider
            .raw_reaction_observer()
            .observe(RawReactionEvent {
                emoji: RawReactionEmoji::unicode(READY_EMOJI),
                channel_id: thread_id,
                ..raw_radio(kind, 5_000, 20, "Away One")
            })
            .await
            .expect("reaction on an expired ready check is inert");
    }
    assert_eq!(
        readycheck_edits().len(),
        1,
        "an expired ready check must stop updating"
    );
    assert_eq!(
        provider
            .handler
            .state
            .readychecks
            .readycheck_generation(scope),
        None
    );
    assert_eq!(
        provider
            .match_lobby_port()
            .snapshot(42, LobbyKind::Open)
            .expect("lobby snapshot")
            .confirmed_player_ids,
        None,
        "an expired ready check no longer counts toward `/shuffle`"
    );
}

#[tokio::test]
async fn shuffle_marks_the_ready_check_as_shuffled() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport.clone()).await;
    let thread_id = to_u64(
        lobby_snapshot(&provider, LobbyKind::Open)
            .message_ids
            .thread_id
            .expect("lobby thread")
            .0,
    )
    .expect("Discord lobby thread");

    assert!(
        provider
            .match_lobby_port()
            .reset_after_shuffle(42, LobbyKind::Open)
            .await
            .expect("reset shuffled lobby")
    );

    let state = transport.state.lock().expect("transport state");
    let repaints = state
        .edits
        .iter()
        .filter(|(channel, message, _)| *channel == thread_id && *message == 5_000)
        .map(|(_, _, message)| &message.response)
        .collect::<Vec<_>>();
    assert_eq!(
        repaints.len(),
        1,
        "the shuffle repaints the ready check once"
    );
    let embed = &repaints[0].embeds[0];
    assert_eq!(
        embed.description.as_deref(),
        Some("🔀 This lobby has been shuffled.")
    );
    assert_eq!(
        embed.footer.as_deref(),
        Some("Shuffled — reactions no longer count")
    );
    assert_eq!(
        embed
            .fields
            .iter()
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>(),
        ["✅ Confirmed Ready (1)"],
        "a shuffled ready check lists only the players who confirmed"
    );
}

#[tokio::test]
async fn readycheck_after_expiry_posts_a_new_message() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport.clone()).await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    provider
        .handler
        .sweep_due_readychecks(unix_now_precise())
        .await;

    let responder = dispatch_command(
        &provider,
        "readycheck",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let replies = responder
        .captured
        .lock()
        .expect("responses")
        .followups
        .iter()
        .map(|response| response.content.clone())
        .collect::<Vec<_>>();
    assert!(
        replies
            .iter()
            .any(|content| content.contains("All You Can Feed ready check posted!")),
        "an expired ready check is replaced, not refreshed: {replies:?}"
    );
    let generation = provider
        .handler
        .state
        .readychecks
        .readycheck_generation(scope)
        .expect("new ready check");
    assert_ne!(generation.message_id, AppMessageId(5_000));
    assert!(
        transport
            .state
            .lock()
            .expect("transport state")
            .deleted
            .is_empty(),
        "the expired ready check stays in the thread as a record"
    );
}

#[tokio::test]
async fn fully_confirmed_readycheck_still_expires_at_the_deadline() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport.clone()).await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    for player_id in [20, 30] {
        assert!(provider.handler.state.readychecks.add_readycheck_reaction(
            scope,
            AppUserId(player_id),
            AppMessageId(5_000),
            unix_now_precise(),
        ));
    }
    let edits_before = transport.edit_count();

    assert_eq!(
        provider
            .handler
            .sweep_due_readychecks(unix_now_precise())
            .await,
        0
    );

    assert_eq!(lobby_snapshot(&provider, LobbyKind::Open).players.len(), 3);
    assert_eq!(
        provider
            .handler
            .state
            .readychecks
            .readycheck_generation(scope),
        None
    );
    assert_eq!(
        transport.edit_count(),
        edits_before + 1,
        "only the expired ready check is repainted when nobody is removed"
    );
}

/// Message 5,000 is a ready check that player 10 started at `created_at`.
fn seed_readycheck(
    provider: &LobbyRegistrationProvider,
    scope: LobbyScope,
    channel_id: AppChannelId,
    confirm_invoker: bool,
    created_at: f64,
) {
    let readychecks = &provider.handler.state.readychecks;
    let plan = readychecks
        .prepare_command(
            ReadycheckCommandRequest {
                scope,
                invoker_id: AppUserId(10),
                confirm_invoker,
                message_available: false,
                minimum_players: 0,
                now: created_at,
            },
            BTreeMap::new(),
        )
        .expect("start a ready check");
    let ReadycheckPublication::Post { permit, .. } = plan.publication else {
        panic!("expected a new ready check");
    };
    assert_eq!(
        readychecks.commit_publication(
            permit,
            AppMessageId(5_000),
            channel_id,
            BTreeMap::new(),
            created_at,
        ),
        CommitPublicationResult::Applied
    );
}

async fn unconfirmed_readycheck_fixture(
    database: &NamedTempFile,
    transport: Arc<RecordingTransport>,
) -> LobbyRegistrationProvider {
    let provider = provider_for(database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    for (player_id, name) in [(20, "Away One"), (30, "Away Two")] {
        join_via_button(&provider, LobbyKind::Open, player_id, name).await;
    }

    let repository = ReadycheckRepository::new(database.path());
    let mut persisted = repository
        .load(scope.lobby_id(), Some(42))
        .expect("load lobby row")
        .expect("persisted lobby");
    let long_ago = unix_now_precise() - 3_605.0;
    let overdue_check_at = unix_now_precise() - READYCHECK_SWEEP_SECONDS - 1.0;
    persisted.player_join_times = BTreeMap::from([(10, long_ago), (20, long_ago), (30, long_ago)]);
    repository.save(&persisted).expect("age lobby signups");

    let restarted = provider_for(database, transport.clone());
    for (user_id, display_name, presence) in [
        (10, "Creator", DiscordPresence::Online),
        (20, "Away One", DiscordPresence::Offline),
        (30, "Away Two", DiscordPresence::Offline),
    ] {
        transport.set_member(
            42,
            DiscordGuildMemberSnapshot {
                user_id,
                display_name: display_name.to_owned(),
                presence,
                in_voice: false,
                deafened: false,
                activities: Vec::new(),
            },
        );
    }
    let thread_id = lobby_snapshot(&restarted, LobbyKind::Open)
        .message_ids
        .thread_id
        .expect("lobby thread");
    seed_readycheck(&restarted, scope, thread_id, true, overdue_check_at);
    restarted
}

#[tokio::test]
async fn failed_sweep_notice_delivery_does_not_block_the_sweep_and_recovers_once() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport.clone()).await;
    transport.fail_next_pruned_notice();
    let sent_before = transport.sent_messages().len();

    assert_eq!(
        provider
            .handler
            .sweep_due_readychecks(unix_now_precise())
            .await,
        2,
        "the durable notice retry must not block the sweep"
    );

    assert_eq!(
        lobby_snapshot(&provider, LobbyKind::Open).players,
        BTreeSet::from([AppUserId(10)]),
        "the failed Discord notice happens after the durable sweep"
    );
    let notice_count = || {
        transport.sent_messages()[sent_before..]
            .iter()
            .filter(|sent| {
                sent.message
                    .response
                    .content
                    .starts_with("🧹 Removed (didn't confirm the last ready check):")
            })
            .count()
    };
    assert_eq!(notice_count(), 0, "the injected notice send should fail");

    drop(provider);
    let restarted = provider_for(&database, transport.clone());
    let report = restarted
        .gateway_observer()
        .ready_recovery(ReadyRecoveryContext::new(
            Arc::<[u64]>::from([42]),
            Arc::new(NoMembers),
        ))
        .await;
    assert!(report.failures.is_empty(), "recovery failed: {report:?}");
    assert_eq!(
        notice_count(),
        1,
        "restart recovery should deliver the notice"
    );

    let second_report = restarted
        .gateway_observer()
        .ready_recovery(ReadyRecoveryContext::new(
            Arc::<[u64]>::from([42]),
            Arc::new(NoMembers),
        ))
        .await;
    assert!(
        second_report.failures.is_empty(),
        "second recovery failed: {second_report:?}"
    );
    assert_eq!(notice_count(), 1, "acknowledged notice must not repeat");
}

#[tokio::test]
async fn matchmaking_regression_existing_lobby_discards_only_synthetic_seats() {
    let database = database_with_players(&[(10, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 10, "Creator", vec![]).await;
    let repository = ReadycheckRepository::new(database.path());
    let mut lobby = repository.load(1, Some(42)).unwrap().unwrap();
    lobby.players.push(-10);
    lobby.player_join_times.insert(-10, 99.);
    repository.save(&lobby).unwrap();
    let restored = provider_for(&database, transport);
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    assert!(
        !restored
            .handler
            .state
            .service
            .join_lobby(AppUserId(-11), scope)
            .success
    );
    let saved = repository.load(1, Some(42)).unwrap().unwrap();
    assert_eq!(saved.players, vec![10]);
    assert!(!saved.player_join_times.contains_key(&-10));
    assert_eq!(saved.message_id, lobby.message_id);
    assert_eq!(
        lobby_snapshot(&restored, LobbyKind::Open).players,
        BTreeSet::from([AppUserId(10)])
    );
}

#[tokio::test]
async fn matchmaking_regression_transient_fetch_preserves_current_lobby() {
    let database = database_with_players(&[(10, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 10, "Creator", vec![]).await;
    let before = transport.sent_messages().len();
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let ids = provider
        .handler
        .state
        .service
        .get_lobby(scope)
        .unwrap()
        .message_ids;
    transport
        .fail_fetches
        .store(true, std::sync::atomic::Ordering::SeqCst);
    dispatch_command_allowing_failure(&provider, "lobby", 10, "Creator", vec![]).await;
    assert_eq!(transport.sent_messages().len(), before);
    assert_eq!(
        provider
            .handler
            .state
            .service
            .get_lobby(scope)
            .unwrap()
            .message_ids,
        ids
    );
}

#[tokio::test]
async fn matchmaking_regression_notices_handle_long_threads_and_synthetic_ids() {
    let database = database_with_players(&[(10, "Creator"), (20, "Removed")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 10, "Creator", vec![]).await;
    let repository = ReadycheckRepository::new(database.path());
    let lobby = repository.load(1, Some(42)).unwrap().unwrap();
    let channel = lobby.thread_id.unwrap();
    transport
        .long_history
        .store(true, std::sync::atomic::Ordering::SeqCst);
    repository
        .save_with_pruned_notice(&lobby, channel, &BTreeSet::from([20]))
        .unwrap();
    // Previously persisted synthetic-only and mixed rows predate the recovery timestamp.
    let db = rusqlite::Connection::open(database.path()).unwrap();
    for (key, ids) in [("01", "[-2]"), ("02", "[-1,10]")] {
        db.execute(
            "INSERT INTO app_kv(guild_id,key,value) VALUES(42,?1,?2)",
            rusqlite::params![
                format!("readycheck:pruned_notice:1:{key:0>16}"),
                format!(r#"{{"lobby_id":1,"channel_id":{channel},"player_ids":{ids}}}"#)
            ],
        )
        .unwrap();
    }
    provider
        .handler
        .state
        .publish_pending_readycheck_pruned_notices_for_scope(LobbyScope::new(
            AppGuildId(42),
            LobbyKind::Open,
        ))
        .await
        .unwrap();
    assert!(
        repository
            .pending_pruned_notices()
            .unwrap()
            .notices
            .is_empty()
    );
    let messages = transport.sent_messages();
    let notices: Vec<_> = messages
        .iter()
        .map(|message| &message.message.response.content)
        .filter(|content| content.starts_with("🧹 Removed"))
        .collect();
    assert_eq!(notices.len(), 2);
    assert!(notices.iter().any(|content| content.contains("<@20>")));
    assert!(notices.iter().any(|content| content.contains("<@10>")));
    let state = transport.state.lock().unwrap();
    assert_eq!(state.history_searches.len(), 3);
    assert!(
        state
            .history_searches
            .iter()
            .any(|(since, before)| *since > 0 && before.is_none())
    );
    assert!(state.history_searches.contains(&(0, Some(100))));
}

#[tokio::test]
async fn failed_stale_notice_recovery_is_nonfatal_and_remains_retryable() {
    let database = database_with_players(&[(10, "Creator"), (20, "Removed")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let repository = ReadycheckRepository::new(database.path());
    let lobby = repository
        .load(scope.lobby_id(), Some(42))
        .expect("load persisted lobby")
        .expect("persisted lobby");
    let thread_id = lobby.thread_id.expect("persisted lobby thread");
    repository
        .save_with_pruned_notice(&lobby, thread_id, &BTreeSet::from([20]))
        .expect("queue stale-removal notice");
    let sent_before = transport.sent_messages().len();
    transport.fail_next_pruned_notice();

    let first_report = provider
        .gateway_observer()
        .ready_recovery(ReadyRecoveryContext::new(
            Arc::<[u64]>::from([42]),
            Arc::new(NoMembers),
        ))
        .await;

    assert!(
        first_report.failures.is_empty(),
        "a retained notice must not make the runtime unhealthy: {first_report:?}"
    );
    assert_eq!(
        repository
            .pending_pruned_notices()
            .expect("reload retained notice")
            .notices
            .len(),
        1,
        "failed delivery must remain pending"
    );
    let notice_count = || {
        transport.sent_messages()[sent_before..]
            .iter()
            .filter(|sent| {
                sent.message
                    .response
                    .content
                    .starts_with("🧹 Removed (didn't confirm the last ready check):")
            })
            .count()
    };
    assert_eq!(notice_count(), 0, "the injected delivery should fail");

    let retry_report = provider
        .gateway_observer()
        .ready_recovery(ReadyRecoveryContext::new(
            Arc::<[u64]>::from([42]),
            Arc::new(NoMembers),
        ))
        .await;
    assert!(
        retry_report.failures.is_empty(),
        "notice retry failed: {retry_report:?}"
    );
    assert_eq!(notice_count(), 1, "the retained notice should retry once");
    assert!(
        repository
            .pending_pruned_notices()
            .expect("reload acknowledged notices")
            .notices
            .is_empty(),
        "successful retry must acknowledge the notice"
    );

    let final_report = provider
        .gateway_observer()
        .ready_recovery(ReadyRecoveryContext::new(
            Arc::<[u64]>::from([42]),
            Arc::new(NoMembers),
        ))
        .await;
    assert!(
        final_report.failures.is_empty(),
        "post-ack recovery failed: {final_report:?}"
    );
    assert_eq!(notice_count(), 1, "acknowledged notice must not repeat");
}

#[tokio::test]
async fn already_delivered_stale_notice_is_acknowledged_without_a_duplicate_ping() {
    let database = database_with_players(&[(10, "Creator"), (20, "Removed")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let repository = ReadycheckRepository::new(database.path());
    let lobby = repository
        .load(scope.lobby_id(), Some(42))
        .expect("load persisted lobby")
        .expect("persisted lobby");
    let thread_id = lobby.thread_id.expect("persisted lobby thread");
    repository
        .save_with_pruned_notice(&lobby, thread_id, &BTreeSet::from([20]))
        .expect("queue stale-removal notice");
    // The notice message already exists in channel history: the send
    // succeeded on a previous run, but the process crashed before the
    // acknowledgement DELETE, leaving the outbox row behind.
    let notice = repository
        .pending_pruned_notices()
        .expect("reload pending notice")
        .notices
        .pop()
        .expect("queued notice");
    transport.seed_delivery_key(
        u64::try_from(notice.channel_id).expect("notice channel id"),
        notice.delivery_nonce(),
    );
    let sent_before = transport.sent_messages().len();

    let report = provider
        .gateway_observer()
        .ready_recovery(ReadyRecoveryContext::new(
            Arc::<[u64]>::from([42]),
            Arc::new(NoMembers),
        ))
        .await;

    assert!(
        report.failures.is_empty(),
        "recovery of an already-delivered notice failed: {report:?}"
    );
    let duplicate_pings = transport.sent_messages()[sent_before..]
        .iter()
        .filter(|sent| {
            sent.message
                .response
                .content
                .starts_with("🧹 Removed (didn't confirm the last ready check):")
        })
        .count();
    assert_eq!(
        duplicate_pings, 0,
        "an already-delivered notice must not ping the pruned players again"
    );
    assert!(
        repository
            .pending_pruned_notices()
            .expect("reload acknowledged notices")
            .notices
            .is_empty(),
        "the already-delivered notice must still be acknowledged"
    );
}

#[tokio::test]
async fn corrupt_pruned_notice_row_does_not_wedge_recovery_for_valid_notices() {
    let database = database_with_players(&[(10, "Creator"), (20, "Removed")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let repository = ReadycheckRepository::new(database.path());
    let lobby = repository
        .load(scope.lobby_id(), Some(42))
        .expect("load persisted lobby")
        .expect("persisted lobby");
    let thread_id = lobby.thread_id.expect("persisted lobby thread");
    repository
        .save_with_pruned_notice(&lobby, thread_id, &BTreeSet::from([20]))
        .expect("queue stale-removal notice");
    rusqlite::Connection::open(database.path())
        .expect("open lobby database")
        .execute(
            "INSERT INTO app_kv(guild_id,key,value)
             VALUES (42,'readycheck:pruned_notice:1:0000000000000bad','not-json')",
            [],
        )
        .expect("insert corrupted notice row");
    let sent_before = transport.sent_messages().len();

    let report = provider
        .gateway_observer()
        .ready_recovery(ReadyRecoveryContext::new(
            Arc::<[u64]>::from([42]),
            Arc::new(NoMembers),
        ))
        .await;

    assert!(
        report.failures.is_empty(),
        "one corrupt notice row must not wedge recovery: {report:?}"
    );
    let delivered = transport.sent_messages()[sent_before..]
        .iter()
        .filter(|sent| {
            sent.message
                .response
                .content
                .starts_with("🧹 Removed (didn't confirm the last ready check):")
        })
        .count();
    assert_eq!(delivered, 1, "the valid notice must still publish");
    let listing = repository.pending_pruned_notices().expect("reload notices");
    assert!(
        listing.notices.is_empty(),
        "the published notice must be acknowledged"
    );
    assert_eq!(
        listing.skipped_keys,
        ["readycheck:pruned_notice:1:0000000000000bad"],
        "the corrupt row is retained for diagnosis"
    );
}

#[tokio::test]
async fn invalid_stale_notice_recovery_remains_fatal() {
    let database = database_with_players(&[(10, "Creator"), (20, "Removed")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport);
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let repository = ReadycheckRepository::new(database.path());
    let lobby = repository
        .load(scope.lobby_id(), Some(42))
        .expect("load persisted lobby")
        .expect("persisted lobby");
    repository
        .save_with_pruned_notice(&lobby, -1, &BTreeSet::from([20]))
        .expect("queue invalid stale-removal notice");

    let report = provider
        .gateway_observer()
        .ready_recovery(ReadyRecoveryContext::new(
            Arc::<[u64]>::from([42]),
            Arc::new(NoMembers),
        ))
        .await;

    assert_eq!(
        report.failures.len(),
        1,
        "invalid persisted notice: {report:?}"
    );
    assert!(
        report.failures[0]
            .message
            .contains("invalid persisted Discord snowflake -1"),
        "unexpected failure: {report:?}"
    );
    assert_eq!(
        repository
            .pending_pruned_notices()
            .expect("reload invalid notice")
            .notices
            .len(),
        1,
        "invalid notice must remain available for diagnosis"
    );
}

#[tokio::test]
async fn readycheck_sweep_does_not_prune_without_the_durable_notice_outbox() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport).await;
    rusqlite::Connection::open(database.path())
        .expect("open lobby database")
        .execute("DROP TABLE app_kv", [])
        .expect("remove ready-check notice outbox");
    let now = unix_now_precise();

    assert_eq!(provider.handler.sweep_due_readychecks(now).await, 0);

    assert!(
        provider
            .handler
            .state
            .readychecks
            .due_sweep(LobbyScope::new(AppGuildId(42), LobbyKind::Open), now)
            .is_some(),
        "a failed sweep must stay armed for the next wake"
    );
    let expected = BTreeSet::from([AppUserId(10), AppUserId(20), AppUserId(30)]);
    assert_eq!(
        lobby_snapshot(&provider, LobbyKind::Open).players,
        expected,
        "the in-memory lobby must not publish a sweep that cannot queue its notice"
    );
    drop(provider);
    assert_eq!(
        lobby_snapshot(
            &provider_for(&database, Arc::new(RecordingTransport::default())),
            LobbyKind::Open
        )
        .players,
        expected,
        "the durable lobby must remain unchanged when notice persistence fails"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readycheck_push_notification_is_suppressed_for_a_partial_lobby() {
    let database = database_with_players(&[(10, "Solo")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    let push_publisher = Arc::new(RecordingPushPublisher::default());
    let push_provider = PushNotificationRegistrationProvider::with_test_publisher(
        database.path(),
        transport.clone(),
        push_publisher.clone(),
    );
    PushNotificationRepository::new(database.path())
        .set_target(
            10,
            Some(42),
            "cama-000000000000000000000000000000000000000000000010",
            1,
        )
        .expect("configure push target");
    provider
        .attach_push_notification_hooks(push_provider.hooks())
        .expect("attach push hooks");

    dispatch_command(
        &provider,
        "lobby",
        10,
        "Solo",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_command(
        &provider,
        "readycheck",
        10,
        "Solo",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    assert!(
        !push_publisher.wait_for_title("⚔️ Readycheck!").await,
        "a readycheck launched against a partial lobby must not push a notification"
    );
}

/// A two-player Open lobby whose second player is aged out of the
/// "just joined" grace window, with push hooks attached and the second player
/// resolvable as a guild member. Player 20 is the only one who lands in the
/// readycheck's `mention_ids`, so they are the push-notification target.
///
/// The invoker auto-confirms and never lands in `mention_ids`; player 20 must
/// be aged past the grace window or they auto-confirm the same way. The
/// provider is rebuilt after aging because the live in-memory lobby state
/// does not observe a direct repository write.
async fn full_lobby_readycheck_fixture(
    database: &NamedTempFile,
    transport: &Arc<RecordingTransport>,
    push_publisher: Arc<RecordingPushPublisher>,
) -> LobbyRegistrationProvider {
    let provider = provider_for(database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "First",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_command(
        &provider,
        "join",
        20,
        "Second",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let repository = ReadycheckRepository::new(database.path());
    let mut persisted = repository
        .load(scope.lobby_id(), Some(42))
        .expect("load lobby row")
        .expect("persisted lobby");
    persisted
        .player_join_times
        .insert(20, unix_now_precise() - 11.0 * 60.0);
    repository.save(&persisted).expect("age the signup");
    drop(provider);

    let restarted = provider_for(database, transport.clone());
    attach_push_hooks_for_player_20(database, transport, push_publisher, &restarted);
    restarted
}

/// Attaches push hooks to `provider` and makes player 20 a resolvable guild
/// member: only resolvable members land in the `mentionable` set that the
/// readycheck's push notification is filtered against.
fn attach_push_hooks_for_player_20(
    database: &NamedTempFile,
    transport: &Arc<RecordingTransport>,
    push_publisher: Arc<RecordingPushPublisher>,
    provider: &LobbyRegistrationProvider,
) {
    let push_provider = PushNotificationRegistrationProvider::with_test_publisher(
        database.path(),
        transport.clone(),
        push_publisher,
    );
    provider
        .attach_push_notification_hooks(push_provider.hooks())
        .expect("attach push hooks");
    transport.set_member(
        42,
        DiscordGuildMemberSnapshot {
            user_id: 20,
            display_name: "Second".to_owned(),
            presence: DiscordPresence::Online,
            in_voice: false,
            deafened: false,
            activities: Vec::new(),
        },
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readycheck_push_notification_fires_when_the_lobby_is_full() {
    let database = database_with_players(&[(10, "First"), (20, "Second")]);
    let transport = Arc::new(RecordingTransport::default());
    PushNotificationRepository::new(database.path())
        .set_target(
            20,
            Some(42),
            "cama-000000000000000000000000000000000000000000000020",
            1,
        )
        .expect("configure push target");
    let push_publisher = Arc::new(RecordingPushPublisher::default());
    let provider =
        full_lobby_readycheck_fixture(&database, &transport, push_publisher.clone()).await;

    dispatch_command(
        &provider,
        "readycheck",
        10,
        "First",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    assert!(
        push_publisher.wait_for_title("⚔️ Readycheck!").await,
        "a readycheck launched against a full lobby must push a notification to subscribers"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readycheck_push_dm_links_the_readycheck_message() {
    let database = database_with_players(&[(10, "First"), (20, "Second")]);
    let transport = Arc::new(RecordingTransport::default());
    PushNotificationRepository::new(database.path())
        .set_enabled(
            20,
            Some(42),
            PushNotificationKind::Readycheck,
            PushNotificationChannel::DirectMessage,
            true,
            1,
        )
        .expect("configure DM preference");
    let provider = full_lobby_readycheck_fixture(
        &database,
        &transport,
        Arc::new(RecordingPushPublisher::default()),
    )
    .await;

    dispatch_command(
        &provider,
        "readycheck",
        10,
        "First",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    // Locate the readycheck roster message by what Discord received rather
    // than by the provider's own bookkeeping, so a generation holding the
    // wrong IDs would fail here instead of moving the expectation in lockstep.
    let roster = transport
        .sent_messages()
        .into_iter()
        .find(|sent| {
            sent.message.response.embeds.iter().any(|embed| {
                embed
                    .title
                    .as_deref()
                    .is_some_and(|title| title.ends_with(" Ready Check"))
            })
        })
        .expect("readycheck roster message sent");
    let expected_link = format!(
        "https://discord.com/channels/42/{}/{}",
        roster.channel_id, roster.message_id
    );
    let dm = transport
        .wait_for_direct_message(20)
        .await
        .expect("readycheck DM delivered to the subscriber");
    assert!(
        dm.response
            .content
            .starts_with(&format!("**⚔️ Readycheck!** {expected_link}\n")),
        "readycheck DM must link the readycheck message: {}",
        dm.response.content
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readycheck_push_notification_fires_when_a_hydrated_lobby_exceeds_the_threshold() {
    // A persisted lobby can hydrate with more players than the configured
    // threshold after `ready_threshold` is lowered between restarts; the push
    // gate must treat that as a full lobby instead of silently never firing.
    let database = database_with_players(&[(10, "First"), (20, "Second"), (30, "Third")]);
    let transport = Arc::new(RecordingTransport::default());
    let mut wide_config = runtime_config();
    wide_config.ready_threshold = 3;
    let provider = LobbyRegistrationProvider::new(
        database.path(),
        wide_config,
        Arc::new(DraftStateManager::default()),
        transport.clone(),
    )
    .expect("construct wide-threshold lobby provider");

    dispatch_command(
        &provider,
        "lobby",
        10,
        "First",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    for (player_id, name) in [(20, "Second"), (30, "Third")] {
        dispatch_command(
            &provider,
            "join",
            player_id,
            name,
            vec![lobby_option(LobbyKind::Open)],
        )
        .await;
    }

    // Age the signups out of the "just joined" grace window so player 20
    // lands in `mention_ids`, matching the full-lobby push test above.
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let repository = ReadycheckRepository::new(database.path());
    let mut persisted = repository
        .load(scope.lobby_id(), Some(42))
        .expect("load lobby row")
        .expect("persisted lobby");
    for player_id in [20, 30] {
        persisted
            .player_join_times
            .insert(player_id, unix_now_precise() - 11.0 * 60.0);
    }
    repository.save(&persisted).expect("age the signups");
    drop(provider);

    // Restart on the default, lower threshold: three players against two.
    let restarted = provider_for(&database, transport.clone());
    let push_publisher = Arc::new(RecordingPushPublisher::default());
    PushNotificationRepository::new(database.path())
        .set_target(
            20,
            Some(42),
            "cama-000000000000000000000000000000000000000000000020",
            1,
        )
        .expect("configure push target");
    attach_push_hooks_for_player_20(&database, &transport, push_publisher.clone(), &restarted);

    dispatch_command(
        &restarted,
        "readycheck",
        10,
        "First",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    assert!(
        push_publisher.wait_for_title("⚔️ Readycheck!").await,
        "a hydrated lobby larger than a lowered ready threshold must still push"
    );
}

#[tokio::test]
async fn successful_bell_shortcut_advertises_in_the_persisted_origin_channel() {
    let database = database_with_players(&[(10, "Creator"), (20, "Second Player")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_command(
        &provider,
        "join",
        20,
        "Second Player",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let repository = ReadycheckRepository::new(database.path());
    let mut persisted = repository
        .load(scope.lobby_id(), Some(42))
        .expect("load lobby row")
        .expect("persisted lobby");
    persisted
        .player_join_times
        .insert(10, unix_now_precise() - 11.0 * 60.0);
    repository.save(&persisted).expect("age the signup");
    let restarted = provider_for(&database, transport.clone());
    let push_publisher = Arc::new(RecordingPushPublisher::default());
    let push_provider = PushNotificationRegistrationProvider::with_test_publisher(
        database.path(),
        transport.clone(),
        push_publisher.clone(),
    );
    PushNotificationRepository::new(database.path())
        .set_target(
            10,
            Some(42),
            "cama-000000000000000000000000000000000000000000000010",
            1,
        )
        .expect("configure bell push target");
    restarted
        .attach_push_notification_hooks(push_provider.hooks())
        .expect("attach bell push hooks");
    transport.set_member(
        42,
        DiscordGuildMemberSnapshot {
            user_id: 10,
            display_name: "Creator".to_owned(),
            presence: DiscordPresence::Online,
            in_voice: false,
            deafened: false,
            activities: Vec::new(),
        },
    );
    let lobby = lobby_snapshot(&restarted, LobbyKind::Open);
    let message_id = to_u64(lobby.message_ids.message_id.expect("lobby message").0)
        .expect("Discord lobby message");
    let sent_before = transport.sent_messages().len();

    restarted
        .raw_reaction_observer()
        .observe(RawReactionEvent {
            kind: RawReactionKind::Add,
            guild_id: Some(42),
            channel_id: 700,
            message_id,
            user_id: 10,
            actor_is_bot: Some(false),
            actor_display_name: Some("Creator".to_owned()),
            emoji: RawReactionEmoji::unicode(BELL_EMOJI),
        })
        .await
        .expect("bell shortcut");

    let sent = transport.sent_messages();
    assert!(sent[sent_before..].iter().any(|sent| {
        sent.channel_id == 9
            && sent
                .message
                .response
                .content
                .contains("[React in the lobby thread]")
            && sent.message.response.allowed_mentions
                == InteractionAllowedMentions::Users(BTreeSet::from([10]))
    }));
    assert!(
        push_publisher.wait_for_title("⚔️ Readycheck!").await,
        "the bell shortcut must trigger the same push notification as /readycheck"
    );
}

// Join announcements carry a resolved name independently of their silent
// subscription mention. The observer receives the same human-readable name.
#[tokio::test]
async fn lobby_command_join_uses_interaction_display_name_for_the_confirmed_join_event() {
    let database = database_with_players(&[(10, ".pf")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    let observer = Arc::new(RecordingJoinObserver::default());
    provider
        .set_join_observer(observer.clone())
        .expect("install join observer");

    dispatch_command(
        &provider,
        "lobby",
        10,
        "perry feng",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let confirmed = observer.confirmed.lock().expect("join observer");
    assert_eq!(confirmed.len(), 1);
    assert_eq!(confirmed[0].player_display_name, "perry feng");
}

#[tokio::test]
async fn join_button_uses_the_interaction_display_name_for_the_confirmed_join_event() {
    let database = database_with_players(&[(10, "Creator"), (20, "leafael.")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    let observer = Arc::new(RecordingJoinObserver::default());
    provider
        .set_join_observer(observer.clone())
        .expect("install join observer");
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    join_via_button(&provider, LobbyKind::Open, 20, "Leaf | Atharva").await;

    let confirmed = observer.confirmed.lock().expect("join observer");
    assert_eq!(
        confirmed
            .iter()
            .find(|event| event.player_id == 20)
            .map(|event| event.player_display_name.as_str()),
        Some("Leaf | Atharva"),
        "the live server nickname wins over the stored registration name"
    );
    assert!(
        transport
            .sent_messages()
            .iter()
            .any(|sent| sent.message.response.content == "✅ Leaf \\| Atharva joined. <@20>")
    );
}

#[tokio::test]
async fn live_readycheck_reconciles_button_join_and_leave_against_the_active_generation() {
    let database = database_with_players(&[(10, "Creator"), (20, "Recent Join")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    dispatch_command(
        &provider,
        "readycheck",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let before = provider
        .handler
        .state
        .readychecks
        .readycheck_generation(scope)
        .expect("initial readycheck");
    assert_eq!(before.lobby_ids, BTreeSet::from([AppUserId(10)]));

    join_via_button(&provider, LobbyKind::Open, 20, "Recent Join").await;
    let joined = provider
        .handler
        .state
        .readychecks
        .readycheck_generation(scope)
        .expect("updated readycheck");
    assert_eq!(
        joined.lobby_ids,
        BTreeSet::from([AppUserId(10), AppUserId(20)])
    );
    assert!(joined.reacted.contains(&AppUserId(20)));
    assert!(
        transport
            .state
            .lock()
            .expect("transport state")
            .edits
            .iter()
            .any(|(_, message_id, message)| {
                *message_id == to_u64(joined.message_id.0).expect("readycheck message")
                    && message.content_mode
                        == crate::discord_transport::DiscordMessageContentMode::Preserve
            })
    );
    let announcement = ready_announcement(LobbyKind::Open, 2);
    assert_eq!(
        transport
            .sent_messages()
            .iter()
            .filter(|sent| sent.message.response.content.starts_with(&announcement))
            .count(),
        1
    );

    leave_via_button(&provider, LobbyKind::Open, 20, "Recent Join").await;
    let left = provider
        .handler
        .state
        .readychecks
        .readycheck_generation(scope)
        .expect("readycheck remains live");
    assert_eq!(left.lobby_ids, BTreeSet::from([AppUserId(10)]));
    assert!(!left.reacted.contains(&AppUserId(20)));
    assert!(
        transport
            .sent_messages()
            .iter()
            .any(|sent| sent.message.response.content == "🚪 Recent Join left.")
    );
    assert!(
        transport
            .state
            .lock()
            .expect("transport state")
            .removed_reactions
            .iter()
            .any(|(_, message_id, emoji, user_id)| {
                *message_id == to_u64(left.message_id.0).expect("readycheck message")
                    && emoji.name == READY_EMOJI
                    && *user_id == 20
            })
    );
}

#[tokio::test]
async fn readycheck_uses_discord_display_name_without_server_nickname() {
    let database = database_with_players(&[(10, "Stored Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    transport.set_member_without_nickname(
        42,
        DiscordGuildMemberSnapshot {
            user_id: 10,
            display_name: "Global Creator".to_owned(),
            presence: DiscordPresence::Online,
            in_voice: false,
            deafened: false,
            activities: Vec::new(),
        },
    );
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Global Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    let (players, _) = provider
        .handler
        .state
        .classify_readycheck_players(&lobby)
        .await;
    assert_eq!(players[&AppUserId(10)].name, "Global Creator");
}

#[tokio::test]
async fn test_join_blocked_during_active_curfew_window() {
    let database = database_with_players(&[(99, "Creator"), (1, "Sleepy")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let now = chrono::Utc::now();
    let start = now - chrono::Duration::minutes(30);
    let end = now + chrono::Duration::minutes(30);
    CurfewRepository::new(database.path())
        .add_or_replace(&CurfewWindow {
            discord_id: 1,
            guild_id: 42,
            name: "sleep".to_owned(),
            start_hour: start.hour(),
            start_minute: start.minute(),
            end_hour: end.hour(),
            end_minute: end.minute(),
            timezone: Some("UTC".to_owned()),
            days: None,
            mode: cama_domain::curfew::CurfewMode::Default,
        })
        .expect("seed an always-active curfew window");

    let slash = dispatch_command(
        &provider,
        "join",
        1,
        "Sleepy",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    {
        let captured = slash.captured.lock().expect("slash responses");
        let response = captured.followups.last().expect("curfew rejection");
        assert!(response.ephemeral);
        assert!(response.content.to_lowercase().contains("sleep"));
    }
    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
}

#[tokio::test]
async fn test_join_allowed_outside_curfew_window() {
    let database = database_with_players(&[(99, "Creator"), (1, "Player")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    dispatch_command(
        &provider,
        "join",
        1,
        "Player",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
}

#[tokio::test]
async fn test_join_allowed_when_curfew_service_unwired() {
    // The live runtime always wires a CurfewService, so the closest parity
    // with Python's "service absent" case is a player who has a general
    // timezone on file but no curfew windows: the join path must still
    // resolve the curfew lookup to "nothing active" without erroring.
    let database = database_with_players(&[(99, "Creator"), (1, "Player")]);
    {
        let connection =
            rusqlite::Connection::open(database.path()).expect("open database for seeding");
        connection
            .execute(
                "UPDATE players SET timezone = 'America/New_York' WHERE discord_id = 1",
                [],
            )
            .expect("seed general timezone without any curfew window");
    }
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    dispatch_command(
        &provider,
        "join",
        1,
        "Player",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
}

#[tokio::test]
async fn test_curfew_sweep_refreshes_the_lobby_display_after_removing_a_player() {
    // Regression test: a curfew kick must not just mutate in-memory lobby
    // state, it must also re-render the lobby's live Discord embed —
    // otherwise players still show up as queued even though they were
    // actually removed. Mirrors Python's
    // `_deliver_curfew_kick` -> `_sync_lobby_displays` pair.
    let database = database_with_players(&[(99, "Creator"), (1, "Sleepy")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_command(
        &provider,
        "join",
        1,
        "Sleepy",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );

    let now = chrono::Utc::now();
    let start = now - chrono::Duration::minutes(30);
    let end = now + chrono::Duration::minutes(30);
    CurfewRepository::new(database.path())
        .add_or_replace(&CurfewWindow {
            discord_id: 1,
            guild_id: 42,
            name: "sleep".to_owned(),
            start_hour: start.hour(),
            start_minute: start.minute(),
            end_hour: end.hour(),
            end_minute: end.minute(),
            timezone: Some("UTC".to_owned()),
            days: None,
            mode: cama_domain::curfew::CurfewMode::Default,
        })
        .expect("seed an always-active curfew window");

    let edits_before = transport.edit_count();
    let lobby = provider.live_lobby_service();
    let kicks = provider.curfew_service().sweep(&lobby, &[42], now);
    assert_eq!(kicks.len(), 1);
    for kick in &kicks {
        provider
            .curfew_lobby_display()
            .refresh_curfew_lobby(kick.guild_id, kick.lobby_kind)
            .await
            .expect("refresh lobby display after curfew kick");
    }

    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
    assert!(
        transport.edit_count() > edits_before,
        "the lobby's Discord message must be edited after a curfew kick, not just mutated in memory"
    );
}

#[tokio::test]
async fn test_curfew_sweep_removes_the_kicked_player_from_the_active_readycheck() {
    // Regression test: a curfew kick must also sweep the removed player out
    // of an in-flight readycheck — its roster and its confirmation reaction —
    // the same way `/kick` does via `sync_readycheck_with_lobby`. Merely
    // resyncing the internal lobby-membership mirror (what the old
    // `refresh_curfew_lobby` did) left a curfewed player still counted
    // toward the ready quorum and still shown as confirmed.
    let database = database_with_players(&[(99, "Creator"), (1, "Sleepy")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_command(
        &provider,
        "join",
        1,
        "Sleepy",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_command(
        &provider,
        "readycheck",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let before = provider
        .handler
        .state
        .readychecks
        .readycheck_generation(scope)
        .expect("readycheck posted");
    assert!(before.lobby_ids.contains(&AppUserId(1)));
    assert!(
        before.reacted.contains(&AppUserId(1)),
        "a just-joined player auto-confirms as a recent signup"
    );
    let readycheck_message_id = to_u64(before.message_id.0).expect("readycheck Discord message");

    let now = chrono::Utc::now();
    let start = now - chrono::Duration::minutes(30);
    let end = now + chrono::Duration::minutes(30);
    CurfewRepository::new(database.path())
        .add_or_replace(&CurfewWindow {
            discord_id: 1,
            guild_id: 42,
            name: "sleep".to_owned(),
            start_hour: start.hour(),
            start_minute: start.minute(),
            end_hour: end.hour(),
            end_minute: end.minute(),
            timezone: Some("UTC".to_owned()),
            days: None,
            mode: cama_domain::curfew::CurfewMode::Default,
        })
        .expect("seed an always-active curfew window");

    let edits_before = transport.edit_count();
    let lobby = provider.live_lobby_service();
    let kicks = provider.curfew_service().sweep(&lobby, &[42], now);
    assert_eq!(kicks.len(), 1);
    for kick in &kicks {
        provider
            .curfew_lobby_display()
            .refresh_curfew_lobby(kick.guild_id, kick.lobby_kind)
            .await
            .expect("refresh lobby display after curfew kick");
    }

    let after = provider
        .handler
        .state
        .readychecks
        .readycheck_generation(scope)
        .expect("readycheck remains live");
    assert!(
        !after.lobby_ids.contains(&AppUserId(1)),
        "curfew kick must remove the player from the readycheck roster"
    );
    assert!(
        !after.reacted.contains(&AppUserId(1)),
        "curfew kick must drop the player's readycheck confirmation"
    );
    assert!(
        transport
            .state
            .lock()
            .expect("transport state")
            .removed_reactions
            .iter()
            .any(|(_, message_id, emoji, user_id)| {
                *message_id == readycheck_message_id && emoji.name == READY_EMOJI && *user_id == 1
            }),
        "curfew kick must remove the player's physical readycheck reaction"
    );
    assert!(
        transport.edit_count() > edits_before,
        "the readycheck message must be repainted after a curfew kick"
    );
}

#[tokio::test]
async fn test_auto_join_blocked_during_active_curfew_window() {
    let database = database_with_players(&[(99, "Creator"), (1, "Sleepy")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let now = chrono::Utc::now();
    let start = now - chrono::Duration::minutes(30);
    let end = now + chrono::Duration::minutes(30);
    CurfewRepository::new(database.path())
        .add_or_replace(&CurfewWindow {
            discord_id: 1,
            guild_id: 42,
            name: "sleep".to_owned(),
            start_hour: start.hour(),
            start_minute: start.minute(),
            end_hour: end.hour(),
            end_minute: end.minute(),
            timezone: Some("UTC".to_owned()),
            days: None,
            mode: cama_domain::curfew::CurfewMode::Default,
        })
        .expect("seed an always-active curfew window");

    // `/lobby` on an already-created lobby takes the auto-join path
    // (`seat_registered_player`), not the explicit `/join` command's own
    // curfew check — this must be blocked too.
    let slash = dispatch_command(
        &provider,
        "lobby",
        1,
        "Sleepy",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    {
        let captured = slash.captured.lock().expect("slash responses");
        let response = captured.followups.last().expect("curfew rejection");
        assert!(response.content.to_lowercase().contains("sleep"));
    }
    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
}

#[tokio::test]
async fn test_lobby_creation_blocked_during_active_curfew_window() {
    let database = database_with_players(&[(1, "Sleepy")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());

    let now = chrono::Utc::now();
    let start = now - chrono::Duration::minutes(30);
    let end = now + chrono::Duration::minutes(30);
    CurfewRepository::new(database.path())
        .add_or_replace(&CurfewWindow {
            discord_id: 1,
            guild_id: 42,
            name: "sleep".to_owned(),
            start_hour: start.hour(),
            start_minute: start.minute(),
            end_hour: end.hour(),
            end_minute: end.minute(),
            timezone: Some("UTC".to_owned()),
            days: None,
            mode: cama_domain::curfew::CurfewMode::Default,
        })
        .expect("seed an always-active curfew window");

    // Opening a lobby is participation, so curfew blocks it outright rather
    // than publishing a lobby the creator is immediately refused entry to.
    let slash = dispatch_command(
        &provider,
        "lobby",
        1,
        "Sleepy",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    {
        let captured = slash.captured.lock().expect("slash responses");
        let response = captured.followups.last().expect("curfew rejection");
        assert!(
            response.content.contains("can't open a lobby"),
            "unexpected rejection: {}",
            response.content
        );
        assert!(response.content.to_lowercase().contains("sleep"));
    }
    // No lobby was published, and nothing was posted to the channel.
    assert!(
        provider
            .handler
            .state
            .service
            .get_lobby(LobbyScope::new(AppGuildId(42), LobbyKind::Open))
            .is_none()
    );
    assert!(
        transport
            .state
            .lock()
            .expect("transport state")
            .sent
            .is_empty()
    );
}

#[tokio::test]
async fn failed_readycheck_publication_releases_the_permit_for_the_next_attempt() {
    // A stale ready check prunes no-shows and then must repaint the lobby
    // display. That repaint is Required, so a Discord failure aborts the run --
    // but the publication permit was already reserved, and leaking it makes
    // every later /readycheck for the scope report "already being published"
    // until a lobby reset or a restart.
    let database = database_with_players(&[(10, "Creator"), (20, "Afk")]);
    let transport = Arc::new(RecordingTransport::default());
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let long_ago = unix_now_precise() - 3_605.0;
    let stale_check_at = unix_now_precise() - 2_400.0;
    {
        let provider = provider_for(&database, transport.clone());
        create_lobby_and_join_player(&provider, LobbyKind::Open, 10, "Creator", 20, "Afk").await;
    }
    // Age both join times past the sign-up grace window, then hydrate a
    // fresh provider from that persisted state.
    rusqlite::Connection::open(database.path())
        .expect("open lobby database")
        .execute(
            "UPDATE lobby_state SET player_join_times = ?1",
            rusqlite::params![format!("{{\"10\":{long_ago},\"20\":{long_ago}}}")],
        )
        .expect("age persisted join times");
    let provider = provider_for(&database, transport.clone());
    for (user_id, display_name, presence) in [
        (10, "Creator", DiscordPresence::Online),
        (20, "Afk", DiscordPresence::Offline),
    ] {
        transport.set_member(
            42,
            DiscordGuildMemberSnapshot {
                user_id,
                display_name: display_name.to_owned(),
                presence,
                in_voice: false,
                deafened: false,
                activities: Vec::new(),
            },
        );
    }
    // A generation stale enough to replace but recent enough to sweep.
    seed_readycheck(&provider, scope, AppChannelId(9), false, stale_check_at);
    transport.fail_edits();

    let first = dispatch_command_allowing_failure(
        &provider,
        "readycheck",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let second = dispatch_command_allowing_failure(
        &provider,
        "readycheck",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let replies = |responder: &Arc<CapturingResponder>| {
        responder
            .captured
            .lock()
            .expect("responses")
            .followups
            .iter()
            .map(|response| response.content.clone())
            .collect::<Vec<_>>()
    };
    let first_replies = replies(&first);
    assert!(
        first_replies
            .iter()
            .all(|content| !content.starts_with("✅")),
        "the failing lobby repaint must not report success, got {first_replies:?}"
    );
    let in_flight = "⏳ A ready check is already being published. Please try again in a moment.";
    let second_replies = replies(&second);
    assert!(
        !second_replies.iter().any(|content| content == in_flight),
        "the permit must be released after the failed run, got {second_replies:?}"
    );
}

#[tokio::test]
async fn radio_subscription_is_durable_lobby_intent_and_never_joins_playing_roster() {
    let database = database_with_players(&[(10, "Creator"), (20, "Viewer")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    let message = lobby.message_ids.message_id.unwrap().0;
    let mut reaction = raw_radio(RawReactionKind::Add, message as u64, 20, "Viewer");
    provider
        .raw_reaction_observer()
        .observe(reaction.clone())
        .await
        .unwrap();
    let repository = &provider.handler.state.spectators;
    assert_eq!(repository.subscribers(42, message).unwrap(), vec![20]);
    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(20))
    );
    assert!(repository.subscribers(43, message).unwrap().is_empty());
    reaction.kind = RawReactionKind::Remove;
    provider
        .raw_reaction_observer()
        .observe(reaction)
        .await
        .unwrap();
    assert!(repository.subscribers(42, message).unwrap().is_empty());
}
#[tokio::test]
async fn radio_on_foreign_or_non_lobby_messages_does_not_subscribe() {
    let database = database_with_players(&[(10, "Creator")]);
    let provider = provider_for(&database, Arc::new(RecordingTransport::default()));
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let message = lobby_snapshot(&provider, LobbyKind::Open)
        .message_ids
        .message_id
        .unwrap()
        .0;
    let mut reaction = raw_radio(RawReactionKind::Add, message as u64, 20, "Viewer");
    reaction.guild_id = Some(43);
    provider
        .raw_reaction_observer()
        .observe(reaction.clone())
        .await
        .unwrap();
    reaction.guild_id = Some(42);
    reaction.message_id += 999;
    provider
        .raw_reaction_observer()
        .observe(reaction)
        .await
        .unwrap();
    assert!(
        provider
            .handler
            .state
            .spectators
            .subscribers(42, message)
            .unwrap()
            .is_empty()
    );
}

fn pending_radio_match(
    database: &NamedTempFile,
    message: i64,
    hosting: Option<&str>,
) -> cama_db::match_runtime::PendingMatchRecord {
    let mut state = cama_db::match_runtime::PendingMatchState {
        radiant_team_ids: vec![10, 11, 12, 13, 14],
        dire_team_ids: vec![15, 16, 17, 18, 19],
        ..Default::default()
    };
    state.extra.insert(
        "spectator_lobby_message_id".into(),
        serde_json::json!(message),
    );
    if let Some(hosting) = hosting {
        state.extra.insert(
            "dota_hosting".into(),
            serde_json::json!({"hosting":hosting}),
        );
    }
    cama_db::match_runtime::PendingMatchRepository::new(database.path())
        .create_pending_match(42, &state)
        .unwrap()
}

#[tokio::test]
async fn radio_after_shuffle_keeps_subscriptions_working_before_match_id_and_during_game() {
    let database = database_with_players(&[]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    pending_radio_match(&database, 901, Some("bot"));
    assert!(provider.handler.state.service.open_lobbies().is_empty());
    let mut reaction = raw_radio(RawReactionKind::Add, 901, 20, "Viewer");
    let observer = provider.raw_reaction_observer();
    observer.observe(reaction.clone()).await.unwrap();
    observer.observe(reaction.clone()).await.unwrap();
    assert_eq!(
        provider
            .handler
            .state
            .spectators
            .subscribers(42, 901)
            .unwrap(),
        vec![20]
    );
    reaction.kind = RawReactionKind::Remove;
    observer.observe(reaction).await.unwrap();
    assert!(
        provider
            .handler
            .state
            .spectators
            .subscribers(42, 901)
            .unwrap()
            .is_empty()
    );
    let state = transport.state.lock().unwrap();
    assert!(state.sent.is_empty());
    assert!(state.direct_messages.is_empty());
    assert!(state.thread_members.is_empty());
}

#[tokio::test]
async fn radio_after_shuffle_rejects_manual_legacy_unknown_and_cross_guild_messages() {
    let database = database_with_players(&[]);
    let provider = provider_for(&database, Arc::new(RecordingTransport::default()));
    for (message, hosting) in [
        (901, Some("manual")),
        (902, None),
        (903, Some("invalid")),
        (904, Some("bot")),
    ] {
        pending_radio_match(&database, message, hosting);
    }
    for (guild, message) in [(42, 901), (42, 902), (42, 903), (43, 904), (42, 999)] {
        let mut reaction = raw_radio(RawReactionKind::Add, message, 20, "Viewer");
        reaction.guild_id = Some(guild);
        provider
            .raw_reaction_observer()
            .observe(reaction)
            .await
            .unwrap();
        assert!(
            provider
                .handler
                .state
                .spectators
                .subscribers(guild as i64, message as i64)
                .unwrap()
                .is_empty()
        );
    }
    // A manual handoff still permits withdrawing previously registered intent.
    provider
        .handler
        .state
        .spectators
        .update_subscription(42, 901, 20, true, 1)
        .unwrap();
    let reaction = raw_radio(RawReactionKind::Remove, 901, 20, "Viewer");
    provider
        .raw_reaction_observer()
        .observe(reaction)
        .await
        .unwrap();
    assert!(
        provider
            .handler
            .state
            .spectators
            .subscribers(42, 901)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn radio_retained_spectator_record_allows_unsubscribe_but_not_new_admission() {
    let database = database_with_players(&[]);
    let provider = provider_for(&database, Arc::new(RecordingTransport::default()));
    let repository = &provider.handler.state.spectators;
    repository
        .create_or_get(
            42,
            7,
            "owned-test-spectators",
            serde_json::json!({"lobby_message_id":901}),
            1,
        )
        .unwrap();
    repository
        .update_subscription(42, 901, 20, true, 1)
        .unwrap();
    let mut reaction = raw_radio(RawReactionKind::Remove, 901, 20, "Viewer");
    reaction.guild_id = Some(43);
    provider
        .raw_reaction_observer()
        .observe(reaction.clone())
        .await
        .unwrap();
    assert_eq!(repository.subscribers(42, 901).unwrap(), vec![20]);
    reaction.guild_id = Some(42);
    provider
        .raw_reaction_observer()
        .observe(reaction.clone())
        .await
        .unwrap();
    assert!(repository.subscribers(42, 901).unwrap().is_empty());
    reaction.kind = RawReactionKind::Add;
    provider
        .raw_reaction_observer()
        .observe(reaction)
        .await
        .unwrap();
    assert!(repository.subscribers(42, 901).unwrap().is_empty());
}

// ---- lobby Join/Leave buttons ----------------------------------------------

fn button_ids(response: &InteractionResponse) -> Vec<&str> {
    response
        .components
        .iter()
        .flat_map(|row| row.buttons.iter())
        .map(|button| button.custom_id.as_str())
        .collect()
}

fn button_labels(response: &InteractionResponse) -> Vec<&str> {
    response
        .components
        .iter()
        .flat_map(|row| row.buttons.iter())
        .map(|button| button.label.as_str())
        .collect()
}

fn join_button_id(kind: LobbyKind) -> String {
    lobby_button_id(
        LobbyScope::new(AppGuildId(42), kind),
        LobbyButtonAction::Join,
    )
}

fn leave_button_id(kind: LobbyKind) -> String {
    lobby_button_id(
        LobbyScope::new(AppGuildId(42), kind),
        LobbyButtonAction::Leave,
    )
}

/// Click a button on a lobby message.
async fn dispatch_component(
    provider: &LobbyRegistrationProvider,
    custom_id: &str,
    user_id: u64,
    display_name: &str,
) -> Arc<CapturingResponder> {
    dispatch_component_in_channel(provider, custom_id, user_id, display_name, 700).await
}

async fn dispatch_component_in_channel(
    provider: &LobbyRegistrationProvider,
    custom_id: &str,
    user_id: u64,
    display_name: &str,
    channel_id: u64,
) -> Arc<CapturingResponder> {
    let source = parse_lobby_button_id(custom_id)
        .and_then(|(_, scope)| provider.handler.state.service.get_lobby(scope))
        .and_then(|lobby| {
            let ids = lobby.message_ids;
            if ids
                .thread_id
                .is_some_and(|id| to_u64(id.0).ok() == Some(channel_id))
            {
                ids.embed_message_id
            } else {
                ids.message_id
            }
        })
        .and_then(|id| to_u64(id.0).ok())
        .unwrap_or(11);
    dispatch_component_on_message(
        provider,
        custom_id,
        user_id,
        display_name,
        channel_id,
        source,
    )
    .await
}

async fn dispatch_component_on_message(
    provider: &LobbyRegistrationProvider,
    custom_id: &str,
    user_id: u64,
    display_name: &str,
    channel_id: u64,
    source_message_id: u64,
) -> Arc<CapturingResponder> {
    let responder = Arc::new(CapturingResponder {
        source_message_id: Some(source_message_id),
        ..Default::default()
    });
    registry_for(provider)
        .component_handler(custom_id)
        .expect("registered lobby button route")
        .handle(
            InteractionRequest::Component {
                interaction_id: user_id + 1_000,
                custom_id: custom_id.to_owned(),
                user_id,
                user_display_name: display_name.to_owned(),
                guild_id: Some(42),
                channel_id: Some(channel_id),
                member_permissions: None,
                values: Vec::new(),
            },
            responder.clone(),
        )
        .await
        .expect("dispatch lobby button");
    responder
}

/// A failed button click explains the refusal privately.
fn only_ephemeral_followup(responder: &CapturingResponder) -> String {
    let captured = responder.captured.lock().expect("responses");
    assert_eq!(
        captured.deferred.len(),
        1,
        "a button click must be acknowledged exactly once before any work"
    );
    assert_eq!(
        captured.followups.len(),
        1,
        "expected one follow-up, got {:?}",
        captured
            .followups
            .iter()
            .map(|response| &response.content)
            .collect::<Vec<_>>()
    );
    let followup = &captured.followups[0];
    assert!(followup.ephemeral, "button replies must be private");
    followup.content.clone()
}

fn assert_silent_button_success(responder: &CapturingResponder) {
    let captured = responder.captured.lock().expect("responses");
    assert_eq!(captured.deferred.len(), 1, "acknowledge the button once");
    assert!(
        captured.initial.is_empty(),
        "success must not create a reply"
    );
    assert!(
        captured.followups.is_empty(),
        "success must not create a follow-up"
    );
}

fn assert_silent_thread_update(
    provider: &LobbyRegistrationProvider,
    transport: &RecordingTransport,
    content: &str,
) {
    let lobby = lobby_snapshot(provider, LobbyKind::Open);
    let thread_id = to_u64(lobby.message_ids.thread_id.expect("lobby thread").0).unwrap();
    let state = transport.state.lock().expect("transport state");
    let updates: Vec<_> = state
        .sent
        .iter()
        .filter(|sent| sent.channel_id == thread_id && sent.message.response.content == content)
        .collect();
    assert_eq!(updates.len(), 1, "keep one thread update for the action");
    assert_eq!(
        updates[0].message.response.allowed_mentions,
        InteractionAllowedMentions::None
    );
    let message_id = to_u64(lobby.message_ids.message_id.unwrap().0).unwrap();
    assert!(
        state
            .edits
            .iter()
            .any(|(_, id, message)| *id == message_id && !message.response.embeds.is_empty()),
        "the lobby roster must still repaint"
    );
}

fn lobby_message_id(provider: &LobbyRegistrationProvider, kind: LobbyKind) -> u64 {
    to_u64(
        lobby_snapshot(provider, kind)
            .message_ids
            .message_id
            .expect("lobby message")
            .0,
    )
    .expect("Discord message id")
}

#[test]
fn test_lobby_button_ids_round_trip_and_reject_garbage() {
    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        let scope = LobbyScope::new(AppGuildId(42), kind);
        for action in [LobbyButtonAction::Join, LobbyButtonAction::Leave] {
            assert_eq!(
                parse_lobby_button_id(&lobby_button_id(scope, action)),
                Some((action, scope))
            );
        }
    }
    for bad in [
        "lobby_button:join:42",
        "lobby_button:kick:42:open",
        "lobby_button:join:x:open",
        "lobby_button:join:42:ranked",
        "lobby_button:join:42:open:extra",
        "other:join:42:open",
    ] {
        assert_eq!(parse_lobby_button_id(bad), None, "{bad}");
    }
}

#[tokio::test]
async fn test_lobby_registers_the_button_component_route() {
    let database = database_with_players(&[(99, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport);
    let registry = registry_for(&provider);
    assert!(
        registry
            .component_handler(&join_button_id(LobbyKind::Open))
            .is_some()
    );
    assert!(
        registry
            .component_handler(&leave_button_id(LobbyKind::LowSkill))
            .is_some()
    );
}

#[tokio::test]
async fn test_lobby_message_carries_join_and_leave_buttons() {
    let database = database_with_players(&[(99, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let state = transport.state.lock().expect("transport state");
    let lobby_message = &state
        .sent
        .iter()
        .find(|sent| sent.channel_id == 700 && !sent.message.response.embeds.is_empty())
        .expect("lobby message posted to the lobby channel")
        .message
        .response;
    assert_eq!(
        button_ids(lobby_message),
        vec![
            join_button_id(LobbyKind::Open).as_str(),
            leave_button_id(LobbyKind::Open).as_str()
        ]
    );
    assert_eq!(button_labels(lobby_message), vec!["Join", "Leave"]);
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    let thread_id = to_u64(lobby.message_ids.thread_id.unwrap().0).unwrap();
    let thread_message_id = to_u64(lobby.message_ids.embed_message_id.unwrap().0).unwrap();
    assert_ne!(
        lobby.message_ids.embed_message_id,
        lobby.message_ids.message_id
    );
    let thread_message = &state
        .sent
        .iter()
        .find(|sent| sent.channel_id == thread_id && sent.message_id == thread_message_id)
        .expect("a real bot-authored message in the thread")
        .message;
    assert_eq!(
        button_ids(&thread_message.response),
        button_ids(lobby_message)
    );
    assert!(
        thread_message
            .response
            .components
            .iter()
            .flat_map(|row| &row.buttons)
            .all(|button| !button.disabled)
    );
    assert_eq!(
        thread_message.response.allowed_mentions,
        InteractionAllowedMentions::None
    );
}

#[tokio::test]
async fn test_lobby_display_repaint_keeps_the_buttons() {
    let database = database_with_players(&[(99, "Creator"), (1, "Player")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_command(
        &provider,
        "join",
        1,
        "Player",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let message_id = lobby_message_id(&provider, LobbyKind::Open);
    let state = transport.state.lock().expect("transport state");
    let repaint = state
        .edits
        .iter()
        .rev()
        .find(|(_, edited, _)| *edited == message_id)
        .map(|(_, _, message)| &message.response)
        .expect("the join must repaint the lobby message");
    assert!(
        !repaint.embeds.is_empty(),
        "the repaint carries the roster embed"
    );
    assert_eq!(
        button_ids(repaint),
        vec![
            join_button_id(LobbyKind::Open).as_str(),
            leave_button_id(LobbyKind::Open).as_str()
        ],
        "a Discord edit replaces the component rows, so every repaint must re-attach the buttons"
    );
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    let thread_id = to_u64(lobby.message_ids.thread_id.unwrap().0).unwrap();
    let thread_message_id = to_u64(lobby.message_ids.embed_message_id.unwrap().0).unwrap();
    let thread_repaint = &state
        .edits
        .iter()
        .rev()
        .find(|(channel, id, _)| *channel == thread_id && *id == thread_message_id)
        .expect("join refreshes the thread roster")
        .2
        .response;
    assert_eq!(thread_repaint, repaint);
}

#[tokio::test]
async fn test_join_button_seats_a_registered_player() {
    let database = database_with_players(&[(99, "Creator"), (1, "Player")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let responder =
        dispatch_component(&provider, &join_button_id(LobbyKind::Open), 1, "Player").await;

    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
    assert_silent_button_success(&responder);
    assert_silent_thread_update(&provider, &transport, "✅ Player joined. <@1>");
}

#[tokio::test]
async fn test_join_button_twice_reports_already_joined() {
    let database = database_with_players(&[(99, "Creator"), (1, "Player")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_component(&provider, &join_button_id(LobbyKind::Open), 1, "Player").await;

    let responder =
        dispatch_component(&provider, &join_button_id(LobbyKind::Open), 1, "Player").await;

    let content = only_ephemeral_followup(&responder);
    assert!(!content.starts_with("✅"), "{content}");
    assert_eq!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .iter()
            .filter(|id| **id == AppUserId(1))
            .count(),
        1
    );
}

#[tokio::test]
async fn test_join_button_rejects_an_unregistered_player() {
    let database = database_with_players(&[(99, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let responder =
        dispatch_component(&provider, &join_button_id(LobbyKind::Open), 5, "Stranger").await;

    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(5))
    );
    assert!(
        only_ephemeral_followup(&responder).contains("not registered"),
        "unregistered players are told to register"
    );
}

#[tokio::test]
async fn test_join_button_without_a_lobby_explains_how_to_open_one() {
    let database = database_with_players(&[(1, "Player")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());

    let responder =
        dispatch_component(&provider, &join_button_id(LobbyKind::Open), 1, "Player").await;

    let content = only_ephemeral_followup(&responder);
    assert!(content.contains("No active"), "{content}");
    assert!(content.contains("/lobby"), "{content}");
}

#[tokio::test]
async fn test_lobby_command_join_refusal_is_private_and_still_links_the_lobby() {
    // `/lobby` on an existing lobby is a view plus a join. The join's
    // refusal names the curfew window, so it must stay ephemeral and never
    // touch the channel or DMs.
    let database = database_with_players(&[(99, "Creator"), (1, "Sleepy")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let now = chrono::Utc::now();
    let start = now - chrono::Duration::minutes(30);
    let end = now + chrono::Duration::minutes(30);
    CurfewRepository::new(database.path())
        .add_or_replace(&CurfewWindow {
            discord_id: 1,
            guild_id: 42,
            name: "sleep".to_owned(),
            start_hour: start.hour(),
            start_minute: start.minute(),
            end_hour: end.hour(),
            end_minute: end.minute(),
            timezone: Some("UTC".to_owned()),
            days: None,
            mode: cama_domain::curfew::CurfewMode::Default,
        })
        .expect("seed an always-active curfew window");
    let sent_before = transport.state.lock().expect("transport state").sent.len();

    let responder = dispatch_command(
        &provider,
        "lobby",
        1,
        "Sleepy",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
    let content = only_ephemeral_followup(&responder);
    assert!(content.contains("curfew"), "{content}");
    assert!(content.contains("sleep"), "{content}");
    assert!(
        content.contains("[View 🍽️ All You Can Feed]("),
        "the lobby link still comes back: {content}"
    );
    let state = transport.state.lock().expect("transport state");
    assert_eq!(state.sent.len(), sent_before, "nothing is posted publicly");
    assert!(state.direct_messages.is_empty());
}

#[tokio::test]
async fn lobby_scoped_roles_gate_joins_and_appear_on_the_matching_roster() {
    let database = database_with_players(&[(99, "Creator")]);
    cama_db::open_runtime_connection(database.path())
        .unwrap()
        .execute(
            r#"UPDATE players SET preferred_roles=NULL, lowskill_preferred_roles='["3"]'
               WHERE discord_id=99 AND guild_id=42"#,
            [],
        )
        .unwrap();
    let provider = provider_for(&database, Arc::new(RecordingTransport::default()));
    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        dispatch_command(&provider, "lobby", 99, "Creator", vec![lobby_option(kind)]).await;
    }
    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .is_empty()
    );
    let jv = lobby_snapshot(&provider, LobbyKind::LowSkill);
    assert!(jv.players.contains(&AppUserId(99)));
    let embed = provider
        .handler
        .state
        .service
        .build_lobby_embed_with_name_overrides(
            &jv,
            None,
            Some(&BTreeMap::from([(99, "Creator".to_owned())])),
        );
    assert!(embed.fields.iter().any(|field| {
        field
            .value
            .lines()
            .any(|line| line.contains("Creator") && line.contains("🛡️"))
    }));
}

#[tokio::test]
async fn test_lobby_command_creates_publicly_then_reports_a_refused_join_privately() {
    // A creator without roles still gets the lobby created (the public
    // message and thread) and hears about the join refusal privately.
    let database = database_with_players(&[]);
    let mut creator = NewPlayer::new(99, "Creator", Some(42));
    creator.glicko_rating = Some(1_000.0);
    PlayerRepository::new(database.path())
        .add(&creator)
        .expect("register a Dota player with no preferred roles");
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());

    let responder = dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    assert!(
        lobby.message_ids.thread_id.is_some(),
        "the lobby was created"
    );
    assert!(lobby.players.is_empty(), "the creator was not seated");
    let content = only_ephemeral_followup(&responder);
    assert!(
        content.starts_with("✅ 🍽️ All You Can Feed created! [View]("),
        "{content}"
    );
    assert!(
        content.ends_with("\n❌ Set your preferred roles first! Use `/player roles`."),
        "{content}"
    );
}

#[tokio::test]
async fn test_join_button_blocked_during_active_curfew_window_stays_private() {
    let database = database_with_players(&[(99, "Creator"), (1, "Sleepy")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let now = chrono::Utc::now();
    let start = now - chrono::Duration::minutes(30);
    let end = now + chrono::Duration::minutes(30);
    CurfewRepository::new(database.path())
        .add_or_replace(&CurfewWindow {
            discord_id: 1,
            guild_id: 42,
            name: "sleep".to_owned(),
            start_hour: start.hour(),
            start_minute: start.minute(),
            end_hour: end.hour(),
            end_minute: end.minute(),
            timezone: Some("UTC".to_owned()),
            days: None,
            mode: cama_domain::curfew::CurfewMode::Default,
        })
        .expect("seed an always-active curfew window");
    let sent_before = transport.state.lock().expect("transport state").sent.len();

    let responder =
        dispatch_component(&provider, &join_button_id(LobbyKind::Open), 1, "Sleepy").await;

    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
    let content = only_ephemeral_followup(&responder);
    assert!(content.contains("curfew"), "{content}");
    assert!(
        content.contains("sleep"),
        "the private reply names the window: {content}"
    );
    let state = transport.state.lock().expect("transport state");
    assert_eq!(
        state.sent.len(),
        sent_before,
        "a button refusal is ephemeral: nothing is posted to the channel"
    );
    assert!(
        state.direct_messages.is_empty(),
        "no DM is needed when the reply itself is private"
    );
}

#[tokio::test]
async fn test_leave_button_removes_the_player() {
    let database = database_with_players(&[(99, "Creator"), (1, "Player")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_component(&provider, &join_button_id(LobbyKind::Open), 1, "Player").await;
    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );

    let responder =
        dispatch_component(&provider, &leave_button_id(LobbyKind::Open), 1, "Player").await;

    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
    assert_silent_button_success(&responder);
    assert_silent_thread_update(&provider, &transport, "🚪 Player left.");
}

#[tokio::test]
async fn test_leave_button_when_not_in_that_lobby_is_a_private_warning() {
    let database = database_with_players(&[(99, "Creator"), (1, "Player")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let responder =
        dispatch_component(&provider, &leave_button_id(LobbyKind::Open), 1, "Player").await;

    let content = only_ephemeral_followup(&responder);
    assert!(content.contains("not in"), "{content}");
}

#[tokio::test]
async fn test_leave_button_only_leaves_its_own_lobby() {
    let database = database_with_players(&[(99, "Creator"), (1, "Player")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
        dispatch_command(&provider, "lobby", 99, "Creator", vec![lobby_option(kind)]).await;
        dispatch_component(&provider, &join_button_id(kind), 1, "Player").await;
    }

    dispatch_component(&provider, &leave_button_id(LobbyKind::Open), 1, "Player").await;

    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
    assert!(
        lobby_snapshot(&provider, LobbyKind::LowSkill)
            .players
            .contains(&AppUserId(1)),
        "the Leave button on one lobby message must not touch the other lobby"
    );
}

#[tokio::test]
async fn test_lobby_button_with_malformed_custom_id_is_an_error() {
    let database = database_with_players(&[(1, "Player")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    let responder = Arc::new(CapturingResponder::default());
    let result = registry_for(&provider)
        .component_handler("lobby_button:join:42:open")
        .expect("registered lobby button route")
        .handle(
            InteractionRequest::Component {
                interaction_id: 1,
                custom_id: "lobby_button:kick:42:open".to_owned(),
                user_id: 1,
                user_display_name: "Player".to_owned(),
                guild_id: Some(42),
                channel_id: Some(700),
                member_permissions: None,
                values: Vec::new(),
            },
            responder.clone(),
        )
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn thread_join_and_leave_buttons_update_both_rosters() {
    let database = database_with_players(&[(99, "Creator"), (1, "Player")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 99, "Creator", Vec::new()).await;
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    let thread_id = to_u64(lobby.message_ids.thread_id.unwrap().0).unwrap();
    let edits_before = transport.edit_count();
    let joined = dispatch_component_in_channel(
        &provider,
        &join_button_id(LobbyKind::Open),
        1,
        "Player",
        thread_id,
    )
    .await;
    assert_silent_button_success(&joined);
    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
    assert_eq!(transport.edit_count(), edits_before + 2);
    let left = dispatch_component_in_channel(
        &provider,
        &leave_button_id(LobbyKind::Open),
        1,
        "Player",
        thread_id,
    )
    .await;
    assert_silent_button_success(&left);
    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(1))
    );
    assert_eq!(transport.edit_count(), edits_before + 4);
}

#[tokio::test]
async fn recovery_upgrades_legacy_thread_preview_and_reuses_controls_after_restart() {
    let database = database_with_players(&[(99, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 99, "Creator", Vec::new()).await;
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    let thread_id = to_u64(lobby.message_ids.thread_id.unwrap().0).unwrap();
    let thread_message_id = to_u64(lobby.message_ids.embed_message_id.unwrap().0).unwrap();
    // Simulate a lobby persisted by the previous release: only the parent ID.
    transport
        .delete_message(thread_id, thread_message_id)
        .await
        .unwrap();
    transport.state.lock().unwrap().delivery_keys.clear();
    let mut ids = lobby.message_ids.clone();
    ids.embed_message_id = ids.message_id;
    provider
        .handler
        .state
        .service
        .set_lobby_message_ids(lobby.scope, ids)
        .unwrap();
    drop(provider);
    let provider = provider_for(&database, transport.clone());
    let before = transport.sent_messages().len();
    for _ in 0..2 {
        let report = provider
            .gateway_observer()
            .ready_recovery(ReadyRecoveryContext::new(
                Arc::<[u64]>::from([42]),
                Arc::new(NoMembers),
            ))
            .await;
        assert!(report.failures.is_empty(), "{report:?}");
    }
    let updated = lobby_snapshot(&provider, LobbyKind::Open);
    assert_ne!(
        updated.message_ids.embed_message_id,
        updated.message_ids.message_id
    );
    assert_eq!(transport.sent_messages().len(), before + 1);
    drop(provider);
    let restored = provider_for(&database, transport.clone());
    restored
        .handler
        .state
        .sync_lobby_display(lobby.scope)
        .await
        .unwrap();
    assert_eq!(
        lobby_snapshot(&restored, LobbyKind::Open).message_ids,
        updated.message_ids
    );
    assert_eq!(transport.sent_messages().len(), before + 1);
}

#[tokio::test]
async fn reset_removes_controls_from_parent_and_thread() {
    let database = database_with_players(&[(99, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 99, "Creator", Vec::new()).await;
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    dispatch_command(&provider, "resetlobby", 99, "Creator", Vec::new()).await;
    let state = transport.state.lock().unwrap();
    for (channel, id) in [
        (
            lobby.message_ids.channel_id.unwrap(),
            lobby.message_ids.message_id.unwrap(),
        ),
        (
            lobby.message_ids.thread_id.unwrap(),
            lobby.message_ids.embed_message_id.unwrap(),
        ),
    ] {
        let response = &state
            .edits
            .iter()
            .rev()
            .find(|(c, m, _)| *c == to_u64(channel.0).unwrap() && *m == to_u64(id.0).unwrap())
            .expect("closed lobby message")
            .2
            .response;
        assert!(response.components.is_empty());
        assert_eq!(
            response.embeds[0].description.as_deref(),
            Some("This lobby is closed.")
        );
    }
}

#[tokio::test]
async fn shuffle_retires_both_controls_and_keeps_the_match_thread_open() {
    let database = database_with_players(&[(99, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 99, "Creator", Vec::new()).await;
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    assert!(
        provider
            .match_lobby_port()
            .reset_after_shuffle(42, LobbyKind::Open)
            .await
            .unwrap()
    );
    let state = transport.state.lock().unwrap();
    for id in [
        lobby.message_ids.message_id.unwrap(),
        lobby.message_ids.embed_message_id.unwrap(),
    ] {
        let response = &state
            .edits
            .iter()
            .rev()
            .find(|(_, edited, _)| *edited == to_u64(id.0).unwrap())
            .expect("retired lobby controls")
            .2
            .response;
        assert!(response.components.is_empty());
        assert!(
            response.embeds[0]
                .title
                .as_deref()
                .unwrap()
                .contains("Shuffled")
        );
    }
    assert!(
        state.archived.is_empty(),
        "the thread is still used by the match"
    );
}

#[tokio::test]
async fn concurrent_refreshes_recover_a_thread_send_without_duplicate_controls() {
    let database = database_with_players(&[(99, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 99, "Creator", Vec::new()).await;
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    let mut ids = lobby.message_ids.clone();
    ids.embed_message_id = None; // Send succeeded, receipt was not persisted before restart.
    provider
        .handler
        .state
        .service
        .set_lobby_message_ids(lobby.scope, ids)
        .unwrap();
    let before = transport.sent_messages().len();
    let (first, second) = tokio::join!(
        provider.handler.state.sync_lobby_display(lobby.scope),
        provider.handler.state.sync_lobby_display(lobby.scope),
    );
    first.unwrap();
    second.unwrap();
    assert_eq!(transport.sent_messages().len(), before);
    assert_eq!(
        lobby_snapshot(&provider, LobbyKind::Open).message_ids,
        lobby.message_ids
    );
}

#[tokio::test]
async fn recovery_reopens_an_idle_thread_and_reuses_its_controls() {
    let database = database_with_players(&[(99, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 99, "Creator", Vec::new()).await;
    let lobby = lobby_snapshot(&provider, LobbyKind::Open);
    let thread_id = to_u64(lobby.message_ids.thread_id.unwrap().0).unwrap();
    transport
        .archive_thread(thread_id, "Idle lobby", false)
        .await
        .unwrap();
    drop(provider);
    let restored = provider_for(&database, transport.clone());
    let sent_before = transport.sent_messages().len();
    let report = restored
        .gateway_observer()
        .ready_recovery(ReadyRecoveryContext::new(
            Arc::<[u64]>::from([42]),
            Arc::new(NoMembers),
        ))
        .await;
    assert!(report.failures.is_empty(), "{report:?}");
    assert_eq!(report.guilds_refreshed, 1);
    assert_eq!(
        lobby_snapshot(&restored, LobbyKind::Open).message_ids,
        lobby.message_ids
    );
    let state = transport.state.lock().unwrap();
    assert_eq!(state.unarchived, [thread_id]);
    assert!(!state.archived_threads.contains(&thread_id));
    assert_eq!(state.sent.len(), sent_before, "reuse the existing controls");
    let response = &state
        .edits
        .iter()
        .rev()
        .find(|(channel, _, _)| *channel == thread_id)
        .expect("refreshed thread controls")
        .2
        .response;
    assert_eq!(button_labels(response), ["Join", "Leave"]);
}

#[tokio::test]
async fn lobby_rosters_resolve_cold_cache_names_and_reject_historical_identifiers() {
    let database = database_with_players(&[(10, "<@10>"), (20, "20"), (30, "@30")]);
    let transport = Arc::new(RecordingTransport::default());
    transport
        .cold_member_cache
        .store(true, std::sync::atomic::Ordering::SeqCst);
    transport.set_member(
        42,
        DiscordGuildMemberSnapshot {
            user_id: 10,
            display_name: "Live Server Nickname".to_owned(),
            presence: DiscordPresence::Online,
            in_voice: false,
            deafened: false,
            activities: Vec::new(),
        },
    );
    transport.set_user(DiscordUserSnapshot {
        user_id: 20,
        display_name: "Global Display Name".to_owned(),
        account_username: "account_username".to_owned(),
        is_bot: false,
    });
    let provider = provider_for(&database, transport.clone());
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Live Server Nickname",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    join_via_button(&provider, LobbyKind::Open, 20, "Global Display Name").await;
    join_via_button(&provider, LobbyKind::Open, 30, "@30").await;
    let state = transport.state.lock().expect("transport state");
    let response = &state.edits.last().expect("roster repaint").2.response;
    let names = response
        .embeds
        .iter()
        .flat_map(|embed| &embed.fields)
        .map(|field| field.value.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(names.contains("Live Server Nickname"), "{names}");
    assert!(names.contains("Global Display Name"), "{names}");
    assert!(names.contains("Unknown player"), "{names}");
    for identifier in ["<@", "@30", ". 20", ". 30"] {
        assert!(!names.contains(identifier), "{names}");
    }
}

#[tokio::test]
async fn lobby_roster_shows_current_low_priority_only_in_the_assigning_guild() {
    let database = database_with_players(&[(10, "Creator"), (20, "Joiner")]);
    let transport = Arc::new(RecordingTransport::default());
    for (user_id, name) in [(10, "Creator"), (20, "Joiner")] {
        transport.set_user(DiscordUserSnapshot {
            user_id,
            display_name: name.to_owned(),
            account_username: name.to_owned(),
            is_bot: false,
        });
    }
    let low_priority = LowPriorityRepository::new(database.path());
    for (id, guild) in [(10, 42), (20, 43)] {
        low_priority
            .set_low_priority(&SetLowPriorityInput::new(id, Some(guild), 900, None))
            .unwrap();
    }
    rusqlite::Connection::open(database.path()).unwrap().execute(
        "UPDATE low_priority_state SET created_at = datetime('now', '-2 days') WHERE guild_id = 42", [],
    ).unwrap();
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 10, "Creator", Vec::new()).await;
    join_via_button(&provider, LobbyKind::Open, 20, "Joiner").await;
    let roster = || {
        let state = transport.state.lock().unwrap();
        state.edits.last().unwrap().2.response.embeds[0].fields[0]
            .value
            .clone()
    };
    let active = roster();
    assert!(active.contains("Creator 🍅"), "{active}");
    assert!(!active.contains("Low Priority"), "{active}");
    assert!(active.contains("Joiner"), "{active}");
    assert_eq!(active.matches('🍅').count(), 1);

    assert!(
        low_priority
            .clear_low_priority(10, Some(42), 900, None)
            .unwrap()
    );
    let scope = lobby_snapshot(&provider, LobbyKind::Open).scope;
    provider
        .handler
        .state
        .sync_lobby_display(scope)
        .await
        .unwrap();
    let cleared = roster();
    assert!(cleared.contains("Creator"), "{cleared}");
    assert!(!cleared.contains('🍅'), "{cleared}");
}

#[tokio::test]
async fn invalid_cached_lobby_name_is_replaced_by_live_member_lookup() {
    let database = database_with_players(&[(10, "Stored Name")]);
    let transport = Arc::new(RecordingTransport::default());
    transport.set_member(
        42,
        DiscordGuildMemberSnapshot {
            user_id: 10,
            display_name: "Fresh Server Name".to_owned(),
            presence: DiscordPresence::Online,
            in_voice: false,
            deafened: false,
            activities: Vec::new(),
        },
    );
    transport
        .state
        .lock()
        .expect("transport state")
        .server_nicknames
        .insert((42, 10), Some("<@10>".to_owned()));
    let provider = provider_for(&database, transport.clone());
    let names = provider
        .handler
        .state
        .player_name_overrides(AppGuildId(42), &BTreeSet::from([AppUserId(10)]))
        .await;
    assert_eq!(names[&10], "Fresh Server Name");
}

#[test]
fn readycheck_renders_text_names_for_every_group_and_legacy_confirmation() {
    let players = BTreeMap::from([
        (
            AppUserId(10),
            ReadycheckPlayerData {
                name: "Active *Name*".to_owned(),
                group: ReadinessGroup::Ready,
                signals: String::new(),
                joined_at: None,
            },
        ),
        (
            AppUserId(20),
            ReadycheckPlayerData {
                name: "Away Name".to_owned(),
                group: ReadinessGroup::Afk,
                signals: String::new(),
                joined_at: None,
            },
        ),
        (
            AppUserId(30),
            ReadycheckPlayerData {
                name: "Confirmed Name".to_owned(),
                group: ReadinessGroup::Recent,
                signals: String::new(),
                joined_at: None,
            },
        ),
        (
            AppUserId(40),
            ReadycheckPlayerData {
                name: "<@40>".to_owned(),
                group: ReadinessGroup::Ready,
                signals: String::new(),
                joined_at: None,
            },
        ),
    ]);
    let reacted = BTreeSet::from([AppUserId(30), AppUserId(50)]);
    let embed = readycheck_embed(LobbyKind::Open, &players, &reacted, 10);
    let text = embed
        .fields
        .iter()
        .map(|field| field.value.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for name in [
        "Active \\*Name\\*",
        "Away Name",
        "Confirmed Name",
        "Unknown player",
    ] {
        assert!(text.contains(name), "{text}");
    }
    for identifier in ["<@", "30", "40", "50"] {
        assert!(!text.contains(identifier), "{text}");
    }
}

#[tokio::test]
async fn live_lobby_name_is_kept_when_the_registered_player_row_is_missing() {
    let database = database_with_players(&[(10, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport);
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let mut lobby = lobby_snapshot(&provider, LobbyKind::Open);
    lobby.players.insert(AppUserId(99));
    let names = BTreeMap::from([
        (10, "Creator".to_owned()),
        (99, "Unregistered Server Member".to_owned()),
    ]);
    let embed = provider
        .handler
        .state
        .service
        .build_lobby_embed_with_name_overrides(&lobby, None, Some(&names));
    assert!(
        embed
            .fields
            .iter()
            .any(|field| field.value.contains("Unregistered Server Member"))
    );
    assert!(embed.fields.iter().all(|field| !field.value.contains("<@")));
}

#[tokio::test]
async fn test_join_button_rejects_deadlock_wallet_without_dota_registration() {
    let database = database_with_players(&[(99, "Creator")]);
    cama_db::open_runtime_connection(database.path()).unwrap().execute("INSERT INTO players(discord_id,guild_id,discord_username,jopacoin_balance) VALUES(5,42,'Deadlock player',100)",[]).unwrap();
    let provider = provider_for(&database, Arc::new(RecordingTransport::default()));
    dispatch_command(
        &provider,
        "lobby",
        99,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let responder = dispatch_component(
        &provider,
        &join_button_id(LobbyKind::Open),
        5,
        "Deadlock player",
    )
    .await;
    assert!(
        !lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(5))
    );
    assert!(only_ephemeral_followup(&responder).contains("not registered"));
}

#[tokio::test]
async fn old_lobby_controls_cannot_join_or_leave_the_replacement_roster() {
    let database = database_with_players(&[(99, "Creator"), (1, "Player")]);
    let provider = provider_for(&database, Arc::new(RecordingTransport::default()));
    dispatch_command(&provider, "lobby", 99, "Creator", vec![]).await;
    let old = lobby_message_id(&provider, LobbyKind::Open);
    dispatch_command(&provider, "resetlobby", 99, "Creator", vec![]).await;
    dispatch_command(&provider, "lobby", 99, "Creator", vec![]).await;
    assert_ne!(old, lobby_message_id(&provider, LobbyKind::Open));
    for (action, id, name) in [
        (LobbyButtonAction::Join, 1, "Player"),
        (LobbyButtonAction::Leave, 99, "Creator"),
    ] {
        let custom_id = lobby_button_id(LobbyScope::new(AppGuildId(42), LobbyKind::Open), action);
        let result = dispatch_component_on_message(&provider, &custom_id, id, name, 700, old).await;
        assert!(only_ephemeral_followup(&result).contains("older lobby"));
    }
    assert_eq!(
        lobby_snapshot(&provider, LobbyKind::Open).players,
        BTreeSet::from([AppUserId(99)])
    );
}

#[tokio::test]
async fn failed_reset_keeps_the_active_lobby_controls_and_thread() {
    let database = database_with_players(&[(99, "Creator")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    dispatch_command(&provider, "lobby", 99, "Creator", vec![]).await;
    let edits = transport.edit_count();
    rusqlite::Connection::open(database.path()).unwrap().execute_batch(
        "CREATE TRIGGER fail_reset BEFORE DELETE ON lobby_state BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;"
    ).unwrap();
    let reply = dispatch_command(&provider, "resetlobby", 99, "Creator", vec![]).await;
    assert!(only_ephemeral_followup(&reply).contains("Could not persist"));
    assert_eq!(transport.edit_count(), edits);
    let state = transport.state.lock().unwrap();
    assert!(state.archived.is_empty());
    assert!(state.unpinned.is_empty());
    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(99))
    );
}

#[tokio::test]
async fn manual_ready_survives_expiry_and_is_shown_in_the_next_check_without_a_ping() {
    let database = database_with_players(&[(10, "Creator"), (20, "Away One"), (30, "Away Two")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = unconfirmed_readycheck_fixture(&database, transport.clone()).await;
    let scope = LobbyScope::new(AppGuildId(42), LobbyKind::Open);
    let previous = provider
        .handler
        .state
        .readychecks
        .readycheck_generation(scope)
        .unwrap();
    provider
        .raw_reaction_observer()
        .observe(RawReactionEvent {
            kind: RawReactionKind::Add,
            guild_id: Some(42),
            channel_id: u64::try_from(previous.channel_id.0).unwrap(),
            message_id: 5_000,
            user_id: 20,
            actor_is_bot: Some(false),
            actor_display_name: Some("Away One".to_owned()),
            emoji: RawReactionEmoji::unicode(READY_EMOJI),
        })
        .await
        .unwrap();
    assert_eq!(
        provider
            .handler
            .sweep_due_readychecks(unix_now_precise())
            .await,
        1
    );
    assert!(
        provider
            .handler
            .state
            .readychecks
            .readycheck_generation(scope)
            .is_none()
    );
    let sent_before = transport.sent_messages().len();

    dispatch_command(
        &provider,
        "readycheck",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    let generation = provider
        .handler
        .state
        .readychecks
        .readycheck_generation(scope)
        .unwrap();
    assert_eq!(
        generation.reacted,
        BTreeSet::from([AppUserId(10), AppUserId(20)])
    );
    let sent = transport.sent_messages();
    let new_messages = &sent[sent_before..];
    let embed = new_messages
        .iter()
        .flat_map(|sent| &sent.message.response.embeds)
        .find(|embed| {
            embed
                .title
                .as_deref()
                .is_some_and(|title| title.ends_with("Ready Check"))
        })
        .expect("new readycheck embed");
    let confirmed = embed
        .fields
        .iter()
        .find(|field| field.name.starts_with("✅ Confirmed Ready"))
        .expect("confirmed players");
    assert!(confirmed.value.contains("Away One"));
    let announcement = ready_announcement(LobbyKind::Open, 2);
    assert!(
        new_messages
            .iter()
            .filter(|sent| !sent.message.response.content.starts_with(&announcement))
            .all(|sent| !sent.message.response.content.contains("<@20>")),
        "only the quorum announcement may ping an already-confirmed player"
    );
    assert_eq!(
        new_messages
            .iter()
            .filter(|sent| {
                sent.message
                    .response
                    .content
                    .starts_with(&ready_announcement(LobbyKind::Open, 2))
            })
            .count(),
        1
    );
}

fn bait_user_option(player_id: u64, display_name: &str, is_bot: bool) -> InteractionOption {
    InteractionOption {
        name: "user".to_owned(),
        value: InteractionValue::User {
            id: player_id,
            display_name: Some(display_name.to_owned()),
            is_bot: Some(is_bot),
        },
    }
}

fn bait_bounty_option(amount: i64) -> InteractionOption {
    InteractionOption {
        name: "bounty".to_owned(),
        value: InteractionValue::Integer(amount),
    }
}

fn scripted_ai_service(reply: &str) -> (Arc<AIService>, Arc<Mutex<Vec<String>>>) {
    use cama_app::ai_services::{
        AiProvider, ProviderConfig, ProviderCredential, ProviderError, ProviderLoader,
        ProviderRequest, ProviderResponse,
    };

    struct Scripted {
        reply: String,
        prompts: Arc<Mutex<Vec<String>>>,
    }
    impl AiProvider for Scripted {
        fn complete(&self, request: ProviderRequest) -> Result<ProviderResponse, ProviderError> {
            let prompt = request
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n---\n");
            self.prompts.lock().expect("prompts").push(prompt);
            Ok(ProviderResponse {
                content: Some(self.reply.clone()),
                ..ProviderResponse::default()
            })
        }
    }
    struct Loader(Arc<Scripted>);
    impl ProviderLoader for Loader {
        fn load(&self) -> Result<Arc<dyn AiProvider>, ProviderError> {
            Ok(self.0.clone())
        }
    }
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(Scripted {
        reply: reply.to_owned(),
        prompts: Arc::clone(&prompts),
    });
    let config = ProviderConfig::new(
        "test/lobby-bait",
        ProviderCredential::new("test-key").expect("credential"),
        Duration::from_secs(5),
        400,
    )
    .expect("config");
    (
        Arc::new(AIService::new(config, Arc::new(Loader(provider)))),
        prompts,
    )
}

fn set_player_balance(database: &NamedTempFile, player_id: i64, balance: i64) {
    let connection = cama_db::open_runtime_connection(database.path()).expect("open db");
    connection
        .execute(
            "UPDATE players SET jopacoin_balance = ?1 WHERE discord_id = ?2 AND guild_id = 42",
            rusqlite::params![balance, player_id],
        )
        .expect("update balance");
}

fn read_player_balance(database: &NamedTempFile, player_id: i64) -> i64 {
    let connection = cama_db::open_runtime_connection(database.path()).expect("open db");
    connection
        .query_row(
            "SELECT jopacoin_balance FROM players WHERE discord_id = ?1 AND guild_id = 42",
            rusqlite::params![player_id],
            |row| row.get(0),
        )
        .expect("read balance")
}

fn bait_button_ids(sent: &SentMessage) -> Vec<(String, String)> {
    sent.message
        .response
        .components
        .iter()
        .flat_map(|row| {
            row.buttons
                .iter()
                .map(|button| (button.custom_id.clone(), button.label.clone()))
        })
        .collect()
}

fn first_followup_text(responder: &CapturingResponder) -> String {
    responder
        .captured
        .lock()
        .expect("captured")
        .followups
        .first()
        .expect("expected followup")
        .content
        .clone()
}

#[tokio::test]
async fn bait_trap_and_callout_modes_seat_clickers_and_enforce_duck_rules() {
    let database = database_with_players(&[(10, "Creator"), (20, "Debtor"), (30, "Bystander")]);
    set_player_balance(&database, 20, -250);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());
    let (ai, prompts) = scripted_ai_service(
        "HEADLINE: SUBPOENA FOR DEBTOR\n\
         BODY: Debtor owes 250 jopacoin and is ducking Open Lobby. Queue up!\n\
         BUTTON: Claim Free MMR\n\
         DUCK: File Cowardice Form",
    );
    provider.attach_bait_ai(Some(ai)).expect("attach ai");

    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    // Trap mode: ephemeral ack, no ping, no disclaimer footer, single join button seats clicker.
    let before_trap = transport.sent_messages().len();
    let trap_resp = dispatch_command(&provider, "bait", 10, "Creator", vec![]).await;
    assert_eq!(
        trap_resp.captured.lock().expect("captured").deferred,
        vec![true]
    );
    let trap_msg = &transport.sent_messages()[before_trap];
    assert!(trap_msg.message.response.content.is_empty());
    assert_eq!(trap_msg.message.response.embeds[0].footer, None);
    let trap_buttons = bait_button_ids(trap_msg);
    assert_eq!(trap_buttons.len(), 1);

    let click_resp = dispatch_component(&provider, &trap_buttons[0].0, 30, "Bystander").await;
    assert!(
        click_resp
            .captured
            .lock()
            .expect("captured")
            .followups
            .is_empty()
    );
    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(30))
    );

    // Callout mode: passes real debt receipt to LLM, pings only target, target-only idempotent duck, join still works.
    *provider.handler.state.bait_rate_limiter.lock().unwrap() = RateLimiter::new();
    let before_callout = transport.sent_messages().len();
    dispatch_command(
        &provider,
        "bait",
        10,
        "Creator",
        vec![bait_user_option(20, "Debtor", false)],
    )
    .await;
    {
        let captured = prompts.lock().unwrap();
        assert!(captured.last().unwrap().contains("debt_amount: 250"));
    }
    let callout_msg = &transport.sent_messages()[before_callout];
    assert_eq!(callout_msg.message.response.content, "<@20>");
    let callout_buttons = bait_button_ids(callout_msg);
    assert_eq!(callout_buttons.len(), 2);

    let non_target_duck =
        dispatch_component(&provider, &callout_buttons[1].0, 30, "Bystander").await;
    assert!(
        !non_target_duck
            .captured
            .lock()
            .expect("captured")
            .followups
            .is_empty()
    );

    let sent_before_duck = transport.sent_messages().len();
    dispatch_component(&provider, &callout_buttons[1].0, 20, "Debtor").await;
    assert!(transport.sent_messages().len() > sent_before_duck);

    let repeat_duck = dispatch_component(&provider, &callout_buttons[1].0, 20, "Debtor").await;
    assert!(
        !repeat_duck
            .captured
            .lock()
            .expect("captured")
            .followups
            .is_empty()
    );

    dispatch_component(&provider, &callout_buttons[0].0, 20, "Debtor").await;
    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(20))
    );
}

#[tokio::test]
async fn bait_bounty_escrows_pays_on_shuffle_and_refunds_on_reset() {
    let database = database_with_players(&[
        (10, "Rich"),
        (20, "Mercenary"),
        (30, "Other"),
        (40, "Sniper"),
    ]);
    set_player_balance(&database, 10, 300);
    set_player_balance(&database, 20, 10);
    set_player_balance(&database, 30, 10);
    set_player_balance(&database, 40, 10);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());

    dispatch_command(
        &provider,
        "lobby",
        10,
        "Rich",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    dispatch_command(
        &provider,
        "join",
        40,
        "Sniper",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let before = transport.sent_messages().len();

    dispatch_command(&provider, "bait", 10, "Rich", vec![bait_bounty_option(80)]).await;
    assert_eq!(read_player_balance(&database, 10), 220, "bounty escrowed");

    let buttons = bait_button_ids(&transport.sent_messages()[before]);
    // Sniper was already in the lobby when the bounty was posted; leaving and clicking cannot steal it.
    dispatch_command(&provider, "leave", 40, "Sniper", vec![]).await;
    dispatch_component(&provider, &buttons[0].0, 40, "Sniper").await;

    dispatch_component(&provider, &buttons[0].0, 20, "Mercenary").await;
    assert_eq!(
        read_player_balance(&database, 20),
        10,
        "bounty does not pay out before shuffle"
    );

    provider
        .match_lobby_port()
        .reset_after_shuffle(42, LobbyKind::Open)
        .await
        .expect("shuffle reset");
    assert_eq!(read_player_balance(&database, 10), 220);
    assert_eq!(
        read_player_balance(&database, 40),
        10,
        "already-queued player cannot snipe bounty by leaving and clicking"
    );
    assert_eq!(
        read_player_balance(&database, 20),
        90,
        "claimed bounty pays out on shuffle"
    );

    // Reopen lobby, post a targeted bounty, let bystander click (cannot steal), then reset -> refund.
    *provider.handler.state.bait_rate_limiter.lock().unwrap() = RateLimiter::new();
    dispatch_command(
        &provider,
        "lobby",
        10,
        "Rich",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let before_targeted = transport.sent_messages().len();
    dispatch_command(
        &provider,
        "bait",
        10,
        "Rich",
        vec![
            bait_user_option(20, "Mercenary", false),
            bait_bounty_option(50),
        ],
    )
    .await;
    assert_eq!(read_player_balance(&database, 10), 170);
    let targeted_buttons = bait_button_ids(&transport.sent_messages()[before_targeted]);
    // Bystander joins via button, but bounty stays reserved for target 20.
    dispatch_component(&provider, &targeted_buttons[0].0, 30, "Other").await;
    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(30))
    );

    // Resetting the lobby refunds the escrowed 50 JC to Rich.
    dispatch_command(
        &provider,
        "resetlobby",
        10,
        "Rich",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    assert_eq!(
        read_player_balance(&database, 10),
        220,
        "resetlobby refunds escrowed bounty"
    );
    assert_eq!(read_player_balance(&database, 30), 10);

    // Clicking the old bait button after reset is rejected cleanly.
    let stale_click = dispatch_component(&provider, &targeted_buttons[0].0, 20, "Mercenary").await;
    assert!(first_followup_text(&stale_click).contains("older lobby"));
}

#[tokio::test]
async fn bait_abuse_prevention_blocks_self_bot_curfew_loans_and_cooldowns() {
    let database = database_with_players(&[(10, "Poster"), (20, "Target"), (30, "Helper")]);
    set_player_balance(&database, 10, 200);
    set_player_balance(&database, 30, 200);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());

    // No open lobby yet.
    let no_lobby = dispatch_command(&provider, "bait", 10, "Poster", vec![]).await;
    assert!(first_followup_text(&no_lobby).contains("No active lobby"));

    dispatch_command(
        &provider,
        "lobby",
        10,
        "Poster",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;

    // Self-target and bot-target are rejected without consuming cooldown.
    let self_bait = dispatch_command(
        &provider,
        "bait",
        10,
        "Poster",
        vec![bait_user_option(10, "Poster", false)],
    )
    .await;
    assert!(first_followup_text(&self_bait).contains("bait yourself"));

    let bot_bait = dispatch_command(
        &provider,
        "bait",
        10,
        "Poster",
        vec![bait_user_option(999, "Bot", true)],
    )
    .await;
    assert!(first_followup_text(&bot_bait).contains("Bots"));

    // Outstanding loan blocks bounty posting and refunds cooldown.
    {
        let connection = cama_db::open_runtime_connection(database.path()).expect("open db");
        connection
            .execute(
                "INSERT INTO loan_state (discord_id, guild_id, outstanding_principal, outstanding_fee)
                 VALUES (10, 42, 50, 10)",
                [],
            )
            .expect("insert loan");
    }
    let loan_bait = dispatch_command(
        &provider,
        "bait",
        10,
        "Poster",
        vec![bait_bounty_option(25)],
    )
    .await;
    assert!(first_followup_text(&loan_bait).contains("outstanding loan"));

    // Active curfew blocks targeting that user.
    provider
        .curfew_service()
        .add_window(
            20,
            42,
            "sleep",
            0,
            0,
            23,
            59,
            Some("UTC"),
            None,
            None,
            chrono::Utc::now(),
        )
        .expect("add curfew");
    let curfew_bait = dispatch_command(
        &provider,
        "bait",
        10,
        "Poster",
        vec![bait_user_option(20, "Target", false)],
    )
    .await;
    assert!(first_followup_text(&curfew_bait).contains("curfew"));

    // Valid trap succeeds, then immediate repeat by same user or another user hits cooldown.
    let sent_before = transport.sent_messages().len();
    let ok_bait = dispatch_command(&provider, "bait", 10, "Poster", vec![]).await;
    assert!(first_followup_text(&ok_bait).contains("Bait cast"));
    assert_eq!(transport.sent_messages().len(), sent_before + 1);

    let user_cd = dispatch_command(&provider, "bait", 10, "Poster", vec![]).await;
    assert!(first_followup_text(&user_cd).contains("try again in"));

    let lobby_cd = dispatch_command(&provider, "bait", 30, "Helper", vec![]).await;
    assert!(first_followup_text(&lobby_cd).contains("just baited"));
}

#[tokio::test]
async fn ready_recovery_refunds_orphaned_bait_bounties_when_lobby_is_gone() {
    let database = database_with_players(&[(10, "Poster")]);
    set_player_balance(&database, 10, 200);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());

    // Create an orphaned open bounty directly in SQLite (no open lobby exists).
    let repo = cama_db::lobby_bait_repository::LobbyBaitRepository::new(database.path());
    repo.create_bait(&cama_db::lobby_bait_repository::CreateLobbyBaitRequest {
        guild_id: Some(42),
        lobby_kind: LobbyKind::Open,
        lobby_message_id: Some(1234),
        channel_id: 9,
        poster_id: 10,
        target_id: None,
        bounty_amount: 60,
        headline: "ORPHAN".to_owned(),
        body: "Orphaned bounty".to_owned(),
        button_label: "Click".to_owned(),
        duck_label: None,
        embed_color: 0xf1_c4_0f,
        max_active_bounties_per_poster: 1,
        max_active_bounties_per_lobby: 3,
        created_at: 1_786_100_000,
    })
    .expect("create orphaned bounty");
    assert_eq!(read_player_balance(&database, 10), 140);

    provider
        .gateway_observer()
        .ready_recovery(ReadyRecoveryContext::new(vec![42], Arc::new(NoMembers)))
        .await;
    assert_eq!(
        read_player_balance(&database, 10),
        200,
        "startup recovery refunds orphaned bounty"
    );
}

#[tokio::test(start_paused = true)]
async fn bait_catch_announcement_expires_and_fires_once_per_user() {
    let database = database_with_players(&[(10, "Creator"), (20, "Second"), (30, "Repeater")]);
    let transport = Arc::new(RecordingTransport::default());
    let provider = provider_for(&database, transport.clone());

    dispatch_command(
        &provider,
        "lobby",
        10,
        "Creator",
        vec![lobby_option(LobbyKind::Open)],
    )
    .await;
    let before_bait = transport.sent_messages().len();
    dispatch_command(&provider, "bait", 10, "Creator", vec![]).await;
    let bait_msg = transport.sent_messages()[before_bait].clone();
    let join_button = bait_button_ids(&bait_msg)[0].0.clone();

    // First click by Repeater posts a catch announcement and edits the bait card to Caught: 1.
    let sent_before_first = transport.sent_messages().len();
    dispatch_component(&provider, &join_button, 30, "Repeater").await;
    let first_catch = transport.sent_messages()[sent_before_first..]
        .iter()
        .find(|m| m.channel_id == 9)
        .expect("first catch announcement posted")
        .clone();
    let bait_edits_after_first = transport
        .state
        .lock()
        .unwrap()
        .edits
        .iter()
        .filter(|(ch, msg, _)| *ch == bait_msg.channel_id && *msg == bait_msg.message_id)
        .count();
    assert_eq!(bait_edits_after_first, 1);

    // Leave lobby and click the same bait button again: re-seats silently without
    // posting another catch message or incrementing the bait embed.
    dispatch_command(&provider, "leave", 30, "Repeater", vec![]).await;
    let sent_before_repeat = transport.sent_messages().len();
    dispatch_component(&provider, &join_button, 30, "Repeater").await;
    assert!(
        lobby_snapshot(&provider, LobbyKind::Open)
            .players
            .contains(&AppUserId(30))
    );
    assert!(
        !transport.sent_messages()[sent_before_repeat..]
            .iter()
            .any(|m| m.channel_id == 9),
        "repeat click by same user must not post another catch message"
    );
    let bait_edits_after_repeat = transport
        .state
        .lock()
        .unwrap()
        .edits
        .iter()
        .filter(|(ch, msg, _)| *ch == bait_msg.channel_id && *msg == bait_msg.message_id)
        .count();
    assert_eq!(
        bait_edits_after_repeat, 1,
        "repeat click by same user must not increment bait embed"
    );

    // A different user still increments the bait embed once and posts their own expiring catch notice.
    let sent_before_second = transport.sent_messages().len();
    dispatch_component(&provider, &join_button, 20, "Second").await;
    let second_catch = transport.sent_messages()[sent_before_second..]
        .iter()
        .find(|m| m.channel_id == 9)
        .expect("different user still triggers one catch announcement")
        .clone();
    let last_bait_footer = transport
        .state
        .lock()
        .unwrap()
        .edits
        .iter()
        .rev()
        .find(|(ch, msg, _)| *ch == bait_msg.channel_id && *msg == bait_msg.message_id)
        .and_then(|(_, _, msg)| msg.response.embeds.first())
        .and_then(|embed| embed.footer.clone());
    assert_eq!(last_bait_footer.as_deref(), Some("🪝 Caught: 2"));

    // Both catch announcements stay up until the TTL elapses, then auto-delete.
    tokio::time::sleep(bait::BAIT_CATCH_MESSAGE_LIFETIME - Duration::from_millis(1)).await;
    {
        let deleted = &transport.state.lock().unwrap().deleted;
        assert!(!deleted.contains(&(first_catch.channel_id, first_catch.message_id)));
        assert!(!deleted.contains(&(second_catch.channel_id, second_catch.message_id)));
    }
    tokio::time::sleep(Duration::from_millis(2)).await;
    tokio::task::yield_now().await;
    let deleted = transport.state.lock().unwrap().deleted.clone();
    assert!(deleted.contains(&(first_catch.channel_id, first_catch.message_id)));
    assert!(deleted.contains(&(second_catch.channel_id, second_catch.message_id)));
}
