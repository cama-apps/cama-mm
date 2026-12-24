//! Discord HTTP/cache operations needed outside an interaction response.
//!
//! Command policy depends on this narrow boundary rather than Serenity. The
//! production adapter is attached to the live Serenity context before ready
//! recovery or interaction dispatch; tests use a deterministic recording port.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use cama_domain::discord_content::{UNKNOWN_PLAYER, readable_player_name};
use futures_util::StreamExt;

use crate::registration::{InteractionAllowedMentions, InteractionResponse};

pub type DiscordGuildMemberRenderNames = BTreeMap<u64, String>;

#[async_trait]
pub trait ScoutChannelPort: Send + Sync {
    /// Whether this guild channel, or its thread parent, belongs to `dota-mm`.
    async fn scout_channel_is_dota_mm(
        &self,
        guild_id: i64,
        channel_id: i64,
    ) -> Result<bool, String>;
}

/// A confirmed deleted attached thread requires a new map/thread pair, because
/// attached thread IDs reuse their starter and old join receipts are invalid.
pub const SPECTATOR_THREAD_DELETED: &str =
    "Previously confirmed spectator commentary thread was deleted.";

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GuildPlayerNameDirectory {
    members: Option<BTreeMap<i64, String>>,
    /// Last names stored for players Discord could not name live. They fill
    /// rendering gaps only and never count as guild membership.
    last_seen: BTreeMap<i64, String>,
}

impl GuildPlayerNameDirectory {
    #[must_use]
    pub fn new(members: Option<DiscordGuildMemberRenderNames>) -> Self {
        Self {
            members: members.map(readable_names),
            last_seen: BTreeMap::new(),
        }
    }

    /// Layer stored last-seen names beneath the live ones.
    #[must_use]
    pub fn with_last_seen(mut self, names: DiscordGuildMemberRenderNames) -> Self {
        self.last_seen = readable_names(names);
        self
    }

    #[must_use]
    pub fn resolve(&self, discord_id: i64) -> String {
        self.cached_name(discord_id)
            .unwrap_or_else(|| UNKNOWN_PLAYER.to_owned())
    }

    /// Prefer a live name, then a readable supplied name. Never expose an ID
    /// or depend on the Discord client to resolve mention markup.
    #[must_use]
    pub fn resolve_or(&self, discord_id: i64, stored_name: &str) -> String {
        self.cached_name(discord_id).unwrap_or_else(|| {
            readable_player_name(stored_name)
                .unwrap_or(UNKNOWN_PLAYER)
                .to_owned()
        })
    }

    /// The live or last-seen readable name, if the directory has one.
    #[must_use]
    pub fn cached_name(&self, discord_id: i64) -> Option<String> {
        self.members
            .as_ref()
            .and_then(|members| members.get(&discord_id))
            .or_else(|| self.last_seen.get(&discord_id))
            .cloned()
    }

    #[must_use]
    pub fn contains(&self, discord_id: i64) -> bool {
        self.members
            .as_ref()
            .is_some_and(|members| members.contains_key(&discord_id))
    }
}

/// Names available without a Discord request: the live member cache, with
/// stored last-seen names beneath it. For async rosters prefer
/// [`resolve_guild_player_names`], which also fetches cache misses.
#[must_use]
pub fn cached_guild_player_names(
    transport: &dyn DiscordTransport,
    guild_id: u64,
    user_ids: &[u64],
) -> GuildPlayerNameDirectory {
    if guild_id == 0 {
        return GuildPlayerNameDirectory::default();
    }
    let live = transport
        .cached_guild_member_render_names(guild_id, user_ids)
        .ok()
        .flatten();
    GuildPlayerNameDirectory::new(live)
        .with_last_seen(transport.last_seen_player_names(guild_id, user_ids))
}

fn readable_names(names: DiscordGuildMemberRenderNames) -> BTreeMap<i64, String> {
    names
        .into_iter()
        .filter_map(|(discord_id, name)| {
            let name = readable_player_name(&name)?.to_owned();
            i64::try_from(discord_id)
                .ok()
                .map(|discord_id| (discord_id, name))
        })
        .collect()
}

/// Resolve display text on the server, including members absent from a partial
/// gateway cache. A failed lookup never becomes a numeric name or a mention.
/// Order: member cache, member fetch, stored last-seen name, global user.
pub async fn resolve_guild_player_names(
    transport: &dyn DiscordTransport,
    guild_id: Option<u64>,
    discord_ids: &[i64],
) -> GuildPlayerNameDirectory {
    let user_ids = discord_ids
        .iter()
        .filter_map(|id| u64::try_from(*id).ok().filter(|id| *id != 0))
        .collect::<BTreeSet<_>>();
    let guild_id = guild_id.filter(|id| *id != 0);
    let cached = guild_id.and_then(|guild_id| {
        transport
            .cached_guild_member_render_names(
                guild_id,
                &user_ids.iter().copied().collect::<Vec<_>>(),
            )
            .ok()
            .flatten()
    });
    let requested = user_ids.iter().copied().collect::<Vec<_>>();
    let last_seen = guild_id.map_or_else(BTreeMap::new, |guild_id| {
        readable_names(transport.last_seen_player_names(guild_id, &requested))
    });
    let mut names = GuildPlayerNameDirectory::new(cached);
    let missing = user_ids
        .into_iter()
        .filter_map(|user_id| {
            let discord_id = i64::try_from(user_id).expect("converted from i64 above");
            (!names.contains(discord_id)).then_some((discord_id, user_id))
        })
        .collect::<Vec<_>>();
    // Cold caches can miss a whole roster; fetch a few members at a time
    // instead of paying every REST round trip back to back.
    let resolved = futures_util::stream::iter(missing)
        .map(|(discord_id, user_id)| {
            let last_seen = &last_seen;
            async move {
                fetch_player_name(transport, guild_id, user_id, last_seen.get(&discord_id))
                    .await
                    .map(|name| (discord_id, name))
            }
        })
        .buffer_unordered(MISSING_NAME_FETCH_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
    for (discord_id, name) in resolved.into_iter().flatten() {
        names
            .members
            .get_or_insert_with(BTreeMap::new)
            .insert(discord_id, name);
    }
    names
}

const MISSING_NAME_FETCH_CONCURRENCY: usize = 4;

async fn fetch_player_name(
    transport: &dyn DiscordTransport,
    guild_id: Option<u64>,
    user_id: u64,
    last_seen: Option<&String>,
) -> Option<String> {
    let member_name = if let Some(guild_id) = guild_id {
        match transport.guild_member(guild_id, user_id).await {
            Ok(member) => member
                .and_then(|member| readable_player_name(&member.display_name).map(str::to_owned)),
            Err(error) => {
                tracing::warn!(%error, guild_id, user_id, "player display name lookup failed");
                None
            }
        }
    } else {
        None
    };
    if member_name.is_some() {
        return member_name;
    }
    if let Some(name) = last_seen {
        return Some(name.clone());
    }
    transport
        .user(user_id)
        .await
        .ok()
        .flatten()
        .and_then(|user| {
            readable_player_name(&user.display_name)
                .or_else(|| readable_player_name(&user.account_username))
                .map(str::to_owned)
        })
}

#[async_trait]
pub trait GuildPlayerNameResolver: Send + Sync {
    fn names_for_guild(
        &self,
        guild_id: i64,
        player_ids: &[i64],
    ) -> Result<GuildPlayerNameDirectory, String>;

    /// One player's name from the cached directory.
    fn player_name(&self, guild_id: i64, player_id: i64) -> String {
        self.names_for_guild(guild_id, &[player_id])
            .unwrap_or_default()
            .resolve(player_id)
    }

    /// Names for async rendering paths. Resolvers backed by a live transport
    /// also fetch members missing from the cache; the default is the cached
    /// directory, and a failed lookup yields no names rather than an ID.
    async fn resolve_names(&self, guild_id: i64, player_ids: &[i64]) -> GuildPlayerNameDirectory {
        self.names_for_guild(guild_id, player_ids)
            .unwrap_or_default()
    }
}

#[derive(Default)]
pub struct DiscordIdPlayerNameResolver;

impl GuildPlayerNameResolver for DiscordIdPlayerNameResolver {
    fn names_for_guild(
        &self,
        _guild_id: i64,
        _player_ids: &[i64],
    ) -> Result<GuildPlayerNameDirectory, String> {
        Ok(GuildPlayerNameDirectory::default())
    }
}

#[derive(Clone)]
pub struct DiscordGuildPlayerNameResolver {
    discord: Arc<dyn DiscordTransport>,
}

impl DiscordGuildPlayerNameResolver {
    #[must_use]
    pub fn new(discord: Arc<dyn DiscordTransport>) -> Self {
        Self { discord }
    }
}

#[async_trait]
impl GuildPlayerNameResolver for DiscordGuildPlayerNameResolver {
    async fn resolve_names(&self, guild_id: i64, player_ids: &[i64]) -> GuildPlayerNameDirectory {
        resolve_guild_player_names(
            self.discord.as_ref(),
            u64::try_from(guild_id).ok(),
            player_ids,
        )
        .await
    }

    fn names_for_guild(
        &self,
        guild_id: i64,
        player_ids: &[i64],
    ) -> Result<GuildPlayerNameDirectory, String> {
        let Some(guild_id) = u64::try_from(guild_id)
            .ok()
            .filter(|guild_id| *guild_id != 0)
        else {
            return Ok(GuildPlayerNameDirectory::default());
        };
        let user_ids = player_ids
            .iter()
            .filter_map(|player_id| u64::try_from(*player_id).ok())
            .collect::<Vec<_>>();
        let last_seen = self.discord.last_seen_player_names(guild_id, &user_ids);
        self.discord
            .cached_guild_member_render_names(guild_id, &user_ids)
            .map(|names| GuildPlayerNameDirectory::new(names).with_last_seen(last_seen))
    }
}

/// Neon's cache-only player names: the live guild cache, then the last name
/// the bot saw. Neon falls back to a neutral label when neither exists.
pub struct GuildCacheNeonNames(pub Arc<dyn GuildPlayerNameResolver>);

impl cama_app::neon_degen::NeonPlayerNames for GuildCacheNeonNames {
    fn cached_display_name(&self, guild_id: i64, discord_id: i64) -> Option<String> {
        self.0
            .names_for_guild(guild_id, &[discord_id])
            .ok()?
            .cached_name(discord_id)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscordMessage {
    pub response: InteractionResponse,
    pub content_mode: DiscordMessageContentMode,
    /// Suppress push and desktop notifications on creation while retaining
    /// explicitly allowed mentions. Discord may still show a mention badge.
    pub suppress_notifications: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DiscordMessageContentMode {
    #[default]
    Replace,
    Preserve,
    /// Replace components while preserving the existing content, embeds, and
    /// attachments. This is used by restart recovery that only needs to
    /// restore a persistent Discord view.
    PreserveBody,
}

impl DiscordMessage {
    /// Send with Discord's normal mention parsing, for deliberately public copy.
    #[must_use]
    pub fn default_mentions(response: InteractionResponse) -> Self {
        Self::with_mentions(response, InteractionAllowedMentions::Default)
    }

    /// Send without pinging anyone.
    #[must_use]
    pub fn silent(response: InteractionResponse) -> Self {
        Self::with_mentions(response, InteractionAllowedMentions::None)
    }

    /// Send pinging only `users`.
    #[must_use]
    pub fn mentioning(response: InteractionResponse, users: BTreeSet<u64>) -> Self {
        Self::with_mentions(response, InteractionAllowedMentions::Users(users))
    }

    fn with_mentions(
        mut response: InteractionResponse,
        allowed_mentions: InteractionAllowedMentions,
    ) -> Self {
        response.allowed_mentions = allowed_mentions;
        Self {
            response,
            content_mode: DiscordMessageContentMode::Replace,
            suppress_notifications: false,
        }
    }

    /// Keep parsed mentions (including private-thread invitations) without
    /// generating push or desktop notifications. This applies only to sends;
    /// Discord does not allow this flag to be changed through a message edit.
    #[must_use]
    pub const fn suppressing_notifications(mut self) -> Self {
        self.suppress_notifications = true;
        self
    }

    /// Edit embeds/components without changing the message's existing text.
    /// Discord create/send calls ignore this flag; it only affects edits.
    #[must_use]
    pub const fn preserving_content(mut self) -> Self {
        self.content_mode = DiscordMessageContentMode::Preserve;
        self
    }

    /// Edit only the component rows, leaving the rendered message body intact.
    #[must_use]
    pub const fn preserving_body(mut self) -> Self {
        self.content_mode = DiscordMessageContentMode::PreserveBody;
        self
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscordMessageReceipt {
    pub channel_id: u64,
    pub message_id: u64,
    pub jump_url: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscordEmoji {
    pub name: String,
    pub id: Option<u64>,
}

impl DiscordEmoji {
    #[must_use]
    pub fn unicode(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            id: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscordMessageSnapshot {
    pub receipt: DiscordMessageReceipt,
    pub reactions: Vec<DiscordEmoji>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscordPresence {
    Online,
    Idle,
    DoNotDisturb,
    Offline,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscordGuildMemberSnapshot {
    pub user_id: u64,
    pub display_name: String,
    pub presence: DiscordPresence,
    pub in_voice: bool,
    pub deafened: bool,
    pub activities: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscordUserSnapshot {
    pub user_id: u64,
    pub display_name: String,
    pub account_username: String,
    pub is_bot: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscordDirectMessageErrorKind {
    Forbidden,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscordDirectMessageError {
    pub kind: DiscordDirectMessageErrorKind,
    pub message: String,
}

impl DiscordDirectMessageError {
    #[must_use]
    pub fn from_message(message: impl Into<String>) -> Self {
        let message = message.into();
        let lower = message.to_ascii_lowercase();
        let kind = if lower.contains("forbidden")
            || lower.contains("cannot send messages to this user")
            || lower.contains("status code: 403")
        {
            DiscordDirectMessageErrorKind::Forbidden
        } else {
            DiscordDirectMessageErrorKind::Unavailable
        };
        Self { kind, message }
    }
}

/// Result of searching a bounded slice of Discord message history.
pub enum DeliveryHistoryPage {
    Found(DiscordMessageReceipt),
    Exhausted,
    ContinueBefore(u64),
}

/// Failure of a keyed delivery. Only a confirmed destination rejection permits
/// the caller to abandon that destination and retry elsewhere.
#[derive(Debug, thiserror::Error)]
pub enum DiscordDeliveryError {
    #[error("{0}")]
    Undeliverable(String),
    #[error("{0}")]
    Retryable(String),
}

impl From<String> for DiscordDeliveryError {
    fn from(message: String) -> Self {
        Self::Retryable(message)
    }
}

/// Whether a frozen Discord destination can still receive a message.
///
/// A durable finalization plan freezes its channel ids at link time, so a
/// destination Discord itself reports as gone or inaccessible can never be
/// retried into success. Only that proof may turn a required delivery into a
/// recorded skip; every other failure stays ambiguous and retryable.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DiscordDestinationStatus {
    /// Discord answered that the channel does not exist, or that this bot has
    /// no access to it.
    Undeliverable,
    /// Deliverable, or not provable either way -- a transport error, a rate
    /// limit, or a transport with no probe. Callers must keep retrying.
    #[default]
    Unknown,
}

/// Whether a named destination permits surrounding emoji or punctuation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscordChannelName<'a> {
    Exact(&'a str),
    Decorated(&'a str),
}

#[async_trait]
pub trait DiscordTransport: Send + Sync {
    /// Resolve an existing guild text channel by configured ID or fallback name.
    async fn resolve_named_text_channel(
        &self,
        _guild_id: u64,
        _configured: Option<u64>,
        _known: Option<u64>,
        _name: DiscordChannelName<'_>,
    ) -> Result<u64, String> {
        Err("Text channel lookup is unavailable on this transport.".into())
    }

    /// Discover only this bot's queue panels with the exact join/leave controls.
    async fn find_deadlock_lobby_messages(
        &self,
        _channel_id: u64,
    ) -> Result<Vec<DiscordMessageReceipt>, String> {
        Ok(Vec::new())
    }
    /// Recover and delete owned channels after an unacknowledged create request.
    async fn delete_spectator_channels_by_marker(
        &self,
        _guild_id: u64,
        _marker: &str,
    ) -> Result<(), String> {
        Err("Private spectator channel recovery cleanup is unavailable on this transport.".into())
    }

    /// Create/reconcile an owned private spectator thread under the match source.
    #[allow(clippy::too_many_arguments)]
    async fn ensure_spectator_channel(
        &self,
        _guild_id: u64,
        _source_channel_id: u64,
        _marker: &str,
        _name: &str,
        _participants: &[u64],
        _viewers: &[u64],
        _known_channel: Option<u64>,
    ) -> Result<u64, String> {
        Err("Private spectator channels are unavailable on this transport.".into())
    }

    /// Revalidate ownership and current REST permissions before a live batch.
    async fn audit_spectator_channel(
        &self,
        _guild_id: u64,
        _marker: &str,
        _participants: &[u64],
        _viewers: &[u64],
        _channel_id: u64,
    ) -> Result<(), String> {
        Err("Private spectator channel auditing is unavailable on this transport.".into())
    }

    /// Return the private room itself for commentary, or the attached thread
    /// for an existing legacy private-channel layout.
    #[allow(clippy::too_many_arguments)]
    async fn ensure_spectator_thread(
        &self,
        _guild_id: u64,
        _parent_channel_id: u64,
        _map_message_id: u64,
        _marker: &str,
        _name: &str,
        _participants: &[u64],
        _viewers: &[u64],
        _known_thread_id: Option<u64>,
    ) -> Result<u64, String> {
        Err("Spectator commentary threads are unavailable on this transport.".into())
    }

    /// Freshly verify the private room and its bot-authored map message.
    #[allow(clippy::too_many_arguments)]
    async fn audit_spectator_thread(
        &self,
        _guild_id: u64,
        _parent_channel_id: u64,
        _map_message_id: u64,
        _thread_id: u64,
        _marker: &str,
        _participants: &[u64],
        _viewers: &[u64],
    ) -> Result<(), String> {
        Err("Spectator commentary thread auditing is unavailable on this transport.".into())
    }

    /// Read actual Discord membership before confirming spectator subscriptions.
    async fn spectator_thread_members(&self, _thread_id: u64) -> Result<BTreeSet<u64>, String> {
        Err("Spectator thread membership lookup is unavailable on this transport.".into())
    }

    /// Delete only an owned spectator room bearing this exact marker.
    async fn delete_spectator_channel(
        &self,
        _guild_id: u64,
        _channel_id: u64,
        _marker: &str,
    ) -> Result<(), String> {
        Err("Private spectator channel cleanup is unavailable on this transport.".into())
    }

    async fn fetch_message(
        &self,
        channel_id: u64,
        message_id: u64,
    ) -> Result<Option<DiscordMessageSnapshot>, String>;

    async fn send_message(
        &self,
        channel_id: u64,
        message: DiscordMessage,
    ) -> Result<DiscordMessageReceipt, String>;

    /// Send one durable outbox delivery under a deterministic Discord nonce.
    ///
    /// The default preserves source compatibility for older transports, but
    /// production adapters that can express Discord's nonce/enforce-nonce
    /// contract should override it.  Draft finalization recovery uses this
    /// boundary for every message whose receipt is not known before a crash.
    async fn send_message_with_delivery_key(
        &self,
        channel_id: u64,
        delivery_key: &str,
        message: DiscordMessage,
    ) -> Result<DiscordMessageReceipt, String> {
        let _ = delivery_key;
        self.send_message(channel_id, message).await
    }

    async fn send_classified_keyed_message(
        &self,
        channel_id: u64,
        delivery_key: &str,
        message: DiscordMessage,
    ) -> Result<DiscordMessageReceipt, DiscordDeliveryError> {
        self.send_message_with_delivery_key(channel_id, delivery_key, message)
            .await
            .map_err(DiscordDeliveryError::Retryable)
    }

    /// Find a bot-authored message carrying the exact delivery nonce.  This
    /// is the recovery fallback for an ambiguous send: Discord may have
    /// accepted a nonce-bearing request even when the HTTP response or the
    /// following progress CAS was lost.  Implementations must bound both the
    /// history window and page count; a missing result is safe to resend.
    async fn find_message_by_delivery_key(
        &self,
        _channel_id: u64,
        _delivery_key: &str,
        _after_unix_seconds: i64,
        _limit: usize,
    ) -> Result<Option<DiscordMessageReceipt>, String> {
        Ok(None)
    }

    /// Continue an exact nonce lookup past the first page when reconciling
    /// previously stored deliveries. Simple transports search their entire history.
    async fn delivery_history_page(
        &self,
        channel_id: u64,
        delivery_key: &str,
        after_unix_seconds: i64,
        _before_message_id: Option<u64>,
        limit: usize,
    ) -> Result<DeliveryHistoryPage, String> {
        Ok(self
            .find_message_by_delivery_key(channel_id, delivery_key, after_unix_seconds, limit)
            .await?
            .map_or(DeliveryHistoryPage::Exhausted, DeliveryHistoryPage::Found))
    }

    /// Ask Discord whether `channel_id` is permanently undeliverable for this
    /// bot. This is consulted only after a delivery has already failed, so it
    /// costs nothing on the success path. The default proves nothing, which
    /// keeps every alternate transport on the retry contract.
    async fn destination_status(&self, _channel_id: u64) -> DiscordDestinationStatus {
        DiscordDestinationStatus::Unknown
    }

    /// Send a message as an inline reply to an existing message in a thread.
    /// The default keeps older transports source-compatible while preserving
    /// delivery if they cannot express Discord's reply reference.
    async fn send_thread_reply(
        &self,
        thread_id: u64,
        parent_message_id: u64,
        message: DiscordMessage,
    ) -> Result<DiscordMessageReceipt, String> {
        let _ = parent_message_id;
        self.send_message(thread_id, message).await
    }

    async fn edit_message(
        &self,
        channel_id: u64,
        message_id: u64,
        message: DiscordMessage,
    ) -> Result<(), String>;

    async fn delete_message(&self, channel_id: u64, message_id: u64) -> Result<(), String>;

    async fn create_public_thread(
        &self,
        channel_id: u64,
        message_id: u64,
        name: &str,
    ) -> Result<u64, String>;

    /// Create a private thread and add the requested users to it.
    ///
    /// The default is an explicit failure.  Private Mafia conversations must
    /// never silently degrade into public threads when an older transport has
    /// not implemented this operation yet.
    async fn create_private_thread(
        &self,
        _channel_id: u64,
        _name: &str,
        _member_ids: &[u64],
    ) -> Result<u64, String> {
        Err("Discord transport does not support private threads".to_owned())
    }

    /// Add users to an existing private thread, with the implementation's
    /// bounded REST policy.  The default is an explicit failure so callers do
    /// not mistake an unimplemented adapter for a synchronized graveyard.
    async fn add_private_thread_members(
        &self,
        _thread_id: u64,
        _member_ids: &[u64],
    ) -> Result<(), String> {
        Err("Discord transport does not support private-thread membership".to_owned())
    }

    /// Whether a guild channel is present and can receive a Mafia post.
    /// Implementations should include their cache/permission policy here so
    /// the command gate and the announcement worker select the same channel.
    async fn mafia_channel_available(
        &self,
        _guild_id: u64,
        _channel_id: u64,
    ) -> Result<bool, String> {
        Ok(false)
    }

    /// First sendable text channel whose name contains `gamba`, matching the
    /// Python fallback used when the configured Mafia channel is absent.
    async fn mafia_gamba_channel_id(&self, _guild_id: u64) -> Result<Option<u64>, String> {
        Ok(None)
    }

    /// Whether this channel, or its thread parent, is an allowed gamba venue.
    ///
    /// The compatibility default retains the legacy single-destination
    /// behavior for alternate transports. Production overrides this with
    /// name-based channel resolution so every `gamba` channel is accepted.
    async fn channel_is_gamba(&self, guild_id: u64, channel_id: u64) -> Result<bool, String> {
        let gamba_channel = self.mafia_gamba_channel_id(guild_id).await?;
        if gamba_channel == Some(channel_id) {
            return Ok(true);
        }
        Ok(self
            .channel_parent_id(guild_id, channel_id)
            .await?
            .is_some_and(|parent_id| gamba_channel == Some(parent_id)))
    }

    /// Whether a channel is present in the guild's resolved channel cache.
    ///
    /// This deliberately answers only the same lookup question as Discord.py
    /// `Guild.get_channel`: callers decide their own permission policy and
    /// fall back when a configured ID is stale or unavailable.
    async fn guild_channel_exists(&self, _guild_id: u64, _channel_id: u64) -> Result<bool, String> {
        Ok(false)
    }

    async fn pin_message(&self, channel_id: u64, message_id: u64) -> Result<(), String>;

    async fn archive_thread(&self, thread_id: u64, name: &str, locked: bool) -> Result<(), String>;

    /// Reopen an archived thread without changing its name, lock state, or
    /// any other thread metadata. This is used by recovery before editing a
    /// bot-authored message in a lobby thread.
    async fn unarchive_thread(&self, _thread_id: u64) -> Result<(), String> {
        Err("Discord transport does not support unarchiving threads".to_owned())
    }

    /// Edit a thread's live lifecycle state without forcing archival.
    ///
    /// The legacy boundary only exposed `archive_thread`, so alternate/test
    /// transports remain source compatible. Production overrides this method
    /// to support the match shuffle's rename-and-lock operation while leaving
    /// the thread unarchived.
    async fn edit_thread(
        &self,
        thread_id: u64,
        name: &str,
        archived: bool,
        locked: bool,
    ) -> Result<(), String> {
        if archived {
            self.archive_thread(thread_id, name, locked).await
        } else {
            Err("Discord transport does not support editing an active thread".to_owned())
        }
    }

    async fn add_reaction(
        &self,
        channel_id: u64,
        message_id: u64,
        emoji: &DiscordEmoji,
    ) -> Result<(), String>;

    async fn remove_reaction(
        &self,
        channel_id: u64,
        message_id: u64,
        emoji: &DiscordEmoji,
        user_id: u64,
    ) -> Result<(), String>;

    async fn clear_reaction(
        &self,
        channel_id: u64,
        message_id: u64,
        emoji: &DiscordEmoji,
    ) -> Result<(), String>;

    async fn unpin_message(&self, channel_id: u64, message_id: u64) -> Result<(), String>;

    async fn send_direct_message(
        &self,
        user_id: u64,
        message: DiscordMessage,
    ) -> Result<(), String>;

    /// Send a DM and retain the receipt so a preflight can be rewritten to its
    /// final durable outcome. Older transports remain source compatible.
    async fn send_direct_message_with_receipt(
        &self,
        user_id: u64,
        message: DiscordMessage,
    ) -> Result<DiscordMessageReceipt, DiscordDirectMessageError> {
        self.send_direct_message(user_id, message)
            .await
            .map_err(DiscordDirectMessageError::from_message)?;
        Err(DiscordDirectMessageError {
            kind: DiscordDirectMessageErrorKind::Unavailable,
            message: "Discord transport did not return a DM receipt".to_owned(),
        })
    }

    async fn edit_direct_message(
        &self,
        _receipt: &DiscordMessageReceipt,
        _message: DiscordMessage,
    ) -> Result<(), String> {
        Err("Discord transport does not support DM edits".to_owned())
    }

    async fn reaction_users(
        &self,
        _channel_id: u64,
        _message_id: u64,
        _emoji: &DiscordEmoji,
    ) -> Result<Vec<DiscordUserSnapshot>, String> {
        Ok(Vec::new())
    }

    async fn bot_user_id(&self) -> Result<Option<u64>, String> {
        Ok(None)
    }

    /// Resolve a guild's display name. DMs are global while most player state
    /// is per-guild, so a notice delivered outside any server needs this to say
    /// which one it is about. Transports that cannot resolve it stay source
    /// compatible and the caller falls back to unqualified copy.
    async fn guild_name(&self, _guild_id: u64) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// Resolve a raw-event actor outside a guild member payload. Production
    /// uses Serenity's user cache before HTTP, matching Python's
    /// `get_user`/`fetch_user` fallback; existing test transports remain
    /// source-compatible.
    async fn user(&self, _user_id: u64) -> Result<Option<DiscordUserSnapshot>, String> {
        Ok(None)
    }

    async fn guild_member(
        &self,
        guild_id: u64,
        user_id: u64,
    ) -> Result<Option<DiscordGuildMemberSnapshot>, String>;

    /// Return an authoritative member-ID snapshot only when the entire guild
    /// member cache is available. A missing or partial cache is `None`; an
    /// empty complete guild is `Some(empty)`. This avoids REST lookups for
    /// departed members without treating an incomplete cache as absence.
    fn cached_guild_member_ids(&self, _guild_id: u64) -> Result<Option<BTreeSet<u64>>, String> {
        Ok(None)
    }

    /// Snapshot render names for the requested cached guild members. Each name
    /// uses the guild-specific nickname first, then the Discord display name.
    ///
    /// `Ok(None)` means the guild itself is unavailable from this transport's
    /// cache. Use `resolve_guild_player_names` for player-facing rosters so
    /// cache misses are fetched and never become numeric display names.
    fn cached_guild_member_render_names(
        &self,
        _guild_id: u64,
        _user_ids: &[u64],
    ) -> Result<Option<DiscordGuildMemberRenderNames>, String> {
        Ok(None)
    }

    /// The last display name the bot saw for each requested player in this
    /// guild, kept across restarts. A fallback beneath live names only: a
    /// stored name does not mean the player is still a guild member.
    fn last_seen_player_names(
        &self,
        _guild_id: u64,
        _user_ids: &[u64],
    ) -> DiscordGuildMemberRenderNames {
        DiscordGuildMemberRenderNames::new()
    }

    /// Resolve a channel's thread parent when the interaction happened in a
    /// thread. Older transports return `None`, preserving source compatibility.
    async fn channel_parent_id(
        &self,
        _guild_id: u64,
        _channel_id: u64,
    ) -> Result<Option<u64>, String> {
        Ok(None)
    }

    /// Return the requested members who are actively using Discord Go Live.
    ///
    /// Go Live is a voice-state flag (`self_stream`), not a presence activity:
    /// a Twitch/YouTube "Streaming" rich presence is a different feature and
    /// must not qualify. Transports without a voice-state cache deliberately
    /// return an empty set.
    async fn streaming_member_ids(
        &self,
        _guild_id: u64,
        _user_ids: &[u64],
    ) -> Result<BTreeSet<u64>, String> {
        Ok(BTreeSet::new())
    }
}

/// Test-only disconnected `DiscordTransport` matching an unattached
/// `SerenityDiscordTransport::default()` without pulling Serenity into
/// provider crate test builds.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Default)]
pub struct DisconnectedDiscordTransport;

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl DiscordTransport for DisconnectedDiscordTransport {
    async fn fetch_message(
        &self,
        _channel_id: u64,
        _message_id: u64,
    ) -> Result<Option<DiscordMessageSnapshot>, String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn send_message(
        &self,
        _channel_id: u64,
        _message: DiscordMessage,
    ) -> Result<DiscordMessageReceipt, String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn edit_message(
        &self,
        _channel_id: u64,
        _message_id: u64,
        _message: DiscordMessage,
    ) -> Result<(), String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn delete_message(&self, _channel_id: u64, _message_id: u64) -> Result<(), String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn create_public_thread(
        &self,
        _channel_id: u64,
        _message_id: u64,
        _name: &str,
    ) -> Result<u64, String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn pin_message(&self, _channel_id: u64, _message_id: u64) -> Result<(), String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn archive_thread(
        &self,
        _thread_id: u64,
        _name: &str,
        _locked: bool,
    ) -> Result<(), String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn add_reaction(
        &self,
        _channel_id: u64,
        _message_id: u64,
        _emoji: &DiscordEmoji,
    ) -> Result<(), String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn remove_reaction(
        &self,
        _channel_id: u64,
        _message_id: u64,
        _emoji: &DiscordEmoji,
        _user_id: u64,
    ) -> Result<(), String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn clear_reaction(
        &self,
        _channel_id: u64,
        _message_id: u64,
        _emoji: &DiscordEmoji,
    ) -> Result<(), String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn unpin_message(&self, _channel_id: u64, _message_id: u64) -> Result<(), String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn send_direct_message(
        &self,
        _user_id: u64,
        _message: DiscordMessage,
    ) -> Result<(), String> {
        Err("Discord gateway context is not ready".to_owned())
    }

    async fn guild_member(
        &self,
        _guild_id: u64,
        _user_id: u64,
    ) -> Result<Option<DiscordGuildMemberSnapshot>, String> {
        Err("Discord gateway context is not ready".to_owned())
    }
}

#[cfg(test)]
mod player_render_name_tests {
    use std::collections::BTreeMap;

    use super::GuildPlayerNameDirectory;

    #[test]
    fn cached_render_name_wins_and_missing_member_uses_readable_placeholder() {
        let names = GuildPlayerNameDirectory::new(Some(BTreeMap::from([(
            7,
            "Server Nickname".to_owned(),
        )])));

        assert_eq!(names.resolve(7), "Server Nickname");
        assert_eq!(names.resolve(8), "Unknown player");
        assert_eq!(names.resolve(9), "Unknown player");
    }

    #[test]
    fn unavailable_member_cache_uses_readable_placeholder() {
        let names = GuildPlayerNameDirectory::new(None);

        assert_eq!(names.resolve(7), "Unknown player");
    }

    #[test]
    fn readable_stored_name_fills_the_gap_when_cache_is_missing() {
        let names = GuildPlayerNameDirectory::new(Some(BTreeMap::from([(
            7,
            "Server Nickname".to_owned(),
        )])));

        assert_eq!(names.resolve_or(7, "stored-seven"), "Server Nickname");
        assert_eq!(names.resolve_or(8, "stored-eight"), "stored-eight");
        assert_eq!(names.resolve_or(9, ""), "Unknown player");

        let unavailable = GuildPlayerNameDirectory::new(None);
        assert_eq!(unavailable.resolve_or(7, "stored-seven"), "stored-seven");
    }

    #[test]
    fn last_seen_names_fill_gaps_without_implying_membership() {
        let names =
            GuildPlayerNameDirectory::new(Some(BTreeMap::from([(7, "Live Seven".to_owned())])))
                .with_last_seen(BTreeMap::from([
                    (7, "Old Seven".to_owned()),
                    (8, "Departed Eight".to_owned()),
                    (9, "<@9>".to_owned()),
                ]));

        assert_eq!(names.resolve(7), "Live Seven");
        assert_eq!(names.resolve(8), "Departed Eight");
        assert_eq!(names.resolve(9), "Unknown player");
        assert!(names.contains(7));
        assert!(
            !names.contains(8),
            "a stored name must not keep a departed player on member-only lists"
        );
    }

    #[test]
    fn corrupt_cached_and_stored_names_never_render_identifiers() {
        for value in [
            "",
            "   ",
            "123456789012345678",
            "@123456789012345678",
            "<@123456789012345678>",
            "<@!123456789012345678>",
        ] {
            let names =
                GuildPlayerNameDirectory::new(Some(BTreeMap::from([(7, value.to_owned())])));
            assert!(!names.contains(7), "{value:?}");
            assert_eq!(names.resolve(7), "Unknown player");
            assert_eq!(names.resolve_or(7, value), "Unknown player");
            assert_eq!(
                names.resolve_or(7, "Readable fallback"),
                "Readable fallback"
            );
        }
    }
}
