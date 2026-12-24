//! Shared provider-to-Discord port traits and boundary DTOs.
//!
//! Keeping these narrow seams in `cama-runtime-shared` lets the Serenity
//! transport adapter (`cama-runtime-engine`) compile in parallel with all
//! provider domain crates instead of blocking on or recompiling whenever a
//! provider implementation changes. Each provider module re-exports its own
//! port types so external paths remain unchanged.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use cama_app::dig_bonus_events::GuildMember;
use cama_app::predictions::resolve_and_neutralize_discord_mentions;
use cama_app::survey_commands as survey_policy;
use cama_domain::discord_content::UNKNOWN_PLAYER;
use tokio::sync::{OwnedRwLockWriteGuard, RwLock};

use crate::discord_transport::{
    DiscordDestinationStatus, DiscordMessage, DiscordMessageReceipt, DiscordTransport,
    GuildPlayerNameDirectory, resolve_guild_player_names,
};
use crate::first_game_pool_worker::FirstGamePoolGuildSource;
use crate::registration::{
    InteractionMessageReceipt, InteractionResponder, InteractionResponse, InteractionResponseError,
};

// ---------------------------------------------------------------------------
// Dig provider Discord port
// ---------------------------------------------------------------------------

/// Whether a nonce-addressed Discord send was definitely rejected or may
/// have been accepted before the transport failed. Only a definite rejection
/// is safe to redirect to the interaction channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DigPublicSendFailureKind {
    Rejected,
    Ambiguous,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DigPublicSendFailure {
    pub kind: DigPublicSendFailureKind,
    pub message: String,
}

impl DigPublicSendFailure {
    #[must_use]
    pub fn rejected(message: impl Into<String>) -> Self {
        Self {
            kind: DigPublicSendFailureKind::Rejected,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn ambiguous(message: impl Into<String>) -> Self {
        Self {
            kind: DigPublicSendFailureKind::Ambiguous,
            message: message.into(),
        }
    }
}

/// A narrow Discord seam for `/dig`'s channel and media policy.
///
/// The provider intentionally does not retain Serenity objects.  The live
/// adapter resolves channels from the cache/HTTP boundary and tests can model
/// the Python `require_dig_channel` fallback without a Discord client.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DigChannelSnapshot {
    pub id: i64,
    pub guild_id: Option<i64>,
    pub parent_id: Option<i64>,
    pub can_send: bool,
    pub is_text: bool,
}

/// One public message returned by Discord's bounded channel-history lookup.
/// Discord preserves a message nonce in the HTTP message model, so receipt
/// recovery does not need to leak an internal marker into user-visible copy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DigPublicHistoryMessage {
    pub message_id: u64,
    pub author_id: u64,
    pub nonce: Option<String>,
    /// Present for interaction responses/followups, whose webhook transport
    /// cannot set a Discord nonce. Together with the immutable response body
    /// this is the equivalent stable identity for the canonical fallback.
    pub interaction_id: Option<u64>,
    pub content: String,
    pub embed_titles: Vec<Option<String>>,
    pub embed_descriptions: Vec<Option<String>>,
}

/// Bounded history used to reconcile an accepted Discord send whose SQLite
/// delivery CAS was interrupted before it could be persisted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DigPublicHistory {
    pub bot_user_id: u64,
    pub messages: Vec<DigPublicHistoryMessage>,
}

#[async_trait]
pub trait DigDiscordPort: Send + Sync {
    async fn dig_channel(&self, channel_id: i64) -> Result<Option<DigChannelSnapshot>, String>;

    async fn dig_channel_is_gamba(&self, guild_id: i64, channel_id: i64) -> Result<bool, String>;

    async fn dig_user_avatar_url(
        &self,
        guild_id: i64,
        user_id: i64,
    ) -> Result<Option<String>, String>;

    /// Send a public Dig result into the selected channel.  The interaction
    /// responder remains responsible for the initial acknowledgement and
    /// private replies.
    async fn dig_send_public(
        &self,
        channel_id: i64,
        response: InteractionResponse,
    ) -> Result<(), String>;

    /// Send with Discord's nonce de-duplication enabled and return the
    /// accepted message identity. `nonce` is stable for one committed Dig
    /// action part across retry and process restart.
    async fn dig_send_public_once(
        &self,
        channel_id: i64,
        response: InteractionResponse,
        nonce: &str,
    ) -> Result<InteractionMessageReceipt, DigPublicSendFailure>;

    /// Ask Discord whether `channel_id` is permanently gone for this bot.
    /// Consulted only after a delivery failed, so the success path never
    /// pays for it. The default proves nothing, which keeps every alternate
    /// transport on the retry contract.
    async fn dig_destination_status(&self, _channel_id: i64) -> DiscordDestinationStatus {
        DiscordDestinationStatus::Unknown
    }

    /// Tell a player privately why a committed result was closed without a
    /// post. Transports without direct messages report an error so the
    /// caller logs the dropped notice instead of assuming it was seen.
    async fn dig_send_direct(
        &self,
        _user_id: i64,
        _response: InteractionResponse,
    ) -> Result<(), String> {
        Err("Dig transport does not support direct messages".to_owned())
    }

    /// Add one of the authored result reactions to a committed Dig message.
    ///
    /// This is deliberately best-effort at the provider boundary: the Dig
    /// transaction and its public message are already durable by the time a
    /// reaction is attempted.  The default keeps isolated transports source
    /// compatible; the Serenity adapter delegates to the existing
    /// [`DiscordTransport`] reaction operation.
    async fn dig_add_reaction(
        &self,
        _channel_id: i64,
        _message_id: u64,
        _emoji: &str,
    ) -> Result<(), String> {
        Ok(())
    }

    /// Read at most `limit` recent messages at or after the supplied time.
    /// Implementations must retain the Discord nonce and author identity.
    async fn dig_public_history(
        &self,
        channel_id: i64,
        after_unix_seconds: i64,
        limit: usize,
    ) -> Result<DigPublicHistory, String>;
}

// ---------------------------------------------------------------------------
// Dig bonus runtime Discord port
// ---------------------------------------------------------------------------

/// Narrow Discord seam for Dig rare bonus delivery.
///
/// The Serenity adapter supplies cached/HTTP guild member snapshots and
/// message edits, while tests can model the exact interaction receipt/owner
/// boundary without a Discord client.
#[async_trait]
pub trait DigBonusDiscordPort: Send + Sync {
    async fn guild_members(&self, guild_id: i64) -> Result<Vec<GuildMember>, String>;

    /// Send a bonus follow-up. A failure is always treated as ambiguous:
    /// Discord may have accepted the message, so the durable wheel, deal or
    /// trivia claim behind it must not be released for a retry.
    async fn send_bonus(
        &self,
        responder: Arc<dyn InteractionResponder>,
        response: InteractionResponse,
    ) -> Result<InteractionMessageReceipt, String>;

    async fn edit_bonus_message(
        &self,
        receipt: InteractionMessageReceipt,
        response: InteractionResponse,
    ) -> Result<(), String>;
}

// ---------------------------------------------------------------------------
// Duel challenges worker Discord port
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DuelChannelKind {
    Text,
    Thread,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DuelChannelSnapshot {
    pub id: i64,
    pub guild_id: Option<i64>,
    pub name: String,
    pub kind: DuelChannelKind,
    pub can_send: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DuelGuildSnapshot {
    pub id: i64,
    pub text_channels: Vec<DuelChannelSnapshot>,
}

/// Narrow async Discord boundary used by the background worker.
///
/// Keeping discovery here lets tests model cache misses and HTTP fetches while
/// the production implementation continues to use the context already held by
/// `SerenityDiscordTransport`.
#[async_trait]
pub trait DuelDiscordPort: FirstGamePoolGuildSource + Send + Sync {
    async fn guild_snapshot(&self, guild_id: i64) -> Result<Option<DuelGuildSnapshot>, String>;

    async fn cached_channel(&self, channel_id: i64) -> Result<Option<DuelChannelSnapshot>, String>;

    async fn fetch_channel(&self, channel_id: i64) -> Result<Option<DuelChannelSnapshot>, String>;

    async fn send_message(&self, channel_id: i64, message: DiscordMessage) -> Result<(), String>;

    async fn edit_message(
        &self,
        channel_id: i64,
        message_id: i64,
        message: DiscordMessage,
    ) -> Result<(), String>;

    /// Readable duelist names for lifecycle embeds; never IDs or mentions.
    async fn player_names(&self, guild_id: i64, discord_ids: &[i64]) -> GuildPlayerNameDirectory;
}

// ---------------------------------------------------------------------------
// Mana provider Discord port
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManaGuildMember {
    pub user_id: i64,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub role_names: Vec<String>,
}

impl ManaGuildMember {
    #[must_use]
    pub fn is_ash_fan(&self) -> bool {
        self.role_names
            .iter()
            .any(|role| role.to_ascii_lowercase().contains("ash"))
    }
}

/// Live Discord cache/HTTP operations that are specific to `/mana`.
#[async_trait]
pub trait ManaDiscordPort: Send + Sync {
    /// True when the channel itself, or a thread's parent, contains `gamba`.
    async fn mana_channel_is_gamba(&self, guild_id: i64, channel_id: i64) -> Result<bool, String>;

    /// Return the guild member cache used by Python for Ash roles and names.
    fn mana_guild_members(&self, guild_id: i64) -> Result<Vec<ManaGuildMember>, String>;

    /// Like [`Self::mana_guild_members`], but `None` unless the cache holds
    /// every member of the guild. A partially chunked large guild is missing
    /// its offline members, so callers that lock in a day's Ash-role weighting
    /// must wait for the complete list.
    fn mana_complete_guild_members(
        &self,
        guild_id: i64,
    ) -> Result<Option<Vec<ManaGuildMember>>, String>;

    /// Resolve a selected target through the guild cache or Discord HTTP.
    async fn mana_guild_member(
        &self,
        guild_id: i64,
        user_id: i64,
    ) -> Result<Option<ManaGuildMember>, String>;
}

// ---------------------------------------------------------------------------
// Pet sweep worker Discord port
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PetSweepDeliveryError {
    Forbidden,
    Transient(String),
}

/// Cache/HTTP boundary used by the worker. Channel discovery is deliberately
/// cache-only and guild-scoped, matching `bot.get_guild().get_channel()`.
#[async_trait]
pub trait PetSweepDiscordPort: FirstGamePoolGuildSource + Send + Sync {
    async fn cached_text_channel(
        &self,
        guild_id: i64,
        configured_channel_id: i64,
    ) -> Result<Option<i64>, String>;

    async fn send_channel(
        &self,
        channel_id: i64,
        message: DiscordMessage,
    ) -> Result<(), PetSweepDeliveryError>;

    async fn send_dm(&self, user_id: i64, message: DiscordMessage) -> Result<(), String>;

    /// Readable owner display text for announcements, or `Unknown player`;
    /// never an ID or mention.
    async fn player_name(&self, _guild_id: i64, _user_id: i64) -> String {
        UNKNOWN_PLAYER.to_owned()
    }
}

// ---------------------------------------------------------------------------
// Player trivia provider Discord port
// ---------------------------------------------------------------------------

#[async_trait]
pub trait PlayerTriviaDiscordPort: Send + Sync {
    /// True when the channel itself, or its thread parent, contains `gamba`.
    async fn player_trivia_channel_is_gamba(
        &self,
        guild_id: i64,
        channel_id: i64,
    ) -> Result<bool, String>;

    /// The current cached non-bot membership, or `None` when unavailable.
    fn player_trivia_non_bot_member_ids(
        &self,
        guild_id: i64,
    ) -> Result<Option<BTreeSet<i64>>, String>;

    /// Equivalent to discord.py's guild-aware `display_avatar.url`.
    async fn player_trivia_user_avatar_url(
        &self,
        user_id: i64,
        guild_id: i64,
    ) -> Result<Option<String>, String>;

    /// Edit a follow-up/channel-fallback receipt after its answer timer fires.
    async fn edit_player_trivia_message(
        &self,
        receipt: InteractionMessageReceipt,
        response: InteractionResponse,
    ) -> Result<(), InteractionResponseError>;
}

// ---------------------------------------------------------------------------
// Prediction command & worker Discord ports
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PredictionMarketSurface {
    pub channel_message_id: i64,
    pub thread_id: i64,
    pub embed_message_id: i64,
}

#[async_trait]
pub trait PredictionCommandDiscordPort: Send + Sync {
    /// True when the channel itself or a thread's parent contains `gamba`.
    async fn prediction_channel_is_gamba(
        &self,
        guild_id: i64,
        channel_id: i64,
    ) -> Result<bool, String>;

    /// Resolve cached/HTTP Discord mentions into non-notifying display names.
    async fn prediction_display_text(&self, guild_id: i64, text: &str) -> Result<String, String>;

    /// Ordered announcement -> one-week public thread -> market message -> pin.
    async fn create_prediction_market_surface(
        &self,
        channel_id: i64,
        announcement: DiscordMessage,
        thread_name: &str,
        market_message: DiscordMessage,
    ) -> Result<PredictionMarketSurface, String>;

    /// Fetch-before-unarchive and replace the full message, including buttons.
    async fn edit_prediction_command_message(
        &self,
        thread_id: i64,
        message_id: i64,
        message: DiscordMessage,
    ) -> Result<(), String>;

    async fn reopen_prediction_thread(&self, thread_id: i64) -> Result<(), String>;

    /// Lock+archive, with Python's forbidden fallback to archive-only.
    async fn archive_prediction_thread(&self, thread_id: i64) -> Result<(), String>;
}

#[async_trait]
pub trait PredictionDiscordPort: FirstGamePoolGuildSource + Send + Sync {
    /// Fetch the persisted message before reviving its thread, then render the
    /// live market embed/chart while retaining the existing persistent view.
    async fn edit_prediction_market_message(
        &self,
        thread_id: i64,
        message_id: i64,
        message: DiscordMessage,
    ) -> Result<(), String>;

    /// Revive an archived market thread with the one-week archive window and
    /// send its activity summary.
    async fn send_prediction_thread_message(
        &self,
        thread_id: i64,
        message: DiscordMessage,
    ) -> Result<(), String>;

    /// Market text with mentions rendered as readable player and role
    /// names, never as IDs or mention markup.
    async fn prediction_market_text(&self, guild_id: i64, text: &str) -> String;

    /// Readable names for the traders listed on a market message.
    async fn prediction_player_names(
        &self,
        guild_id: i64,
        player_ids: &[i64],
    ) -> GuildPlayerNameDirectory;

    /// Whether Discord reports a market thread deleted or inaccessible.
    /// Asked only after a delivery failed; only that proof lets a
    /// publication be acknowledged without being delivered.
    async fn prediction_thread_status(&self, thread_id: i64) -> DiscordDestinationStatus;
}

pub fn summary_mention_users(content: &str) -> Vec<u64> {
    let mut users = Vec::new();
    let mut remaining = content;
    while let Some(start) = remaining.find("<@") {
        remaining = &remaining[start + 2..];
        let raw = remaining.strip_prefix('!').unwrap_or(remaining);
        let Some(end) = raw.find('>') else {
            break;
        };
        if let Ok(user_id) = raw[..end].parse() {
            users.push(user_id);
        }
        remaining = &raw[end + 1..];
    }
    users
}

/// Render prediction text for display: user mentions become player names
/// resolved like rosters (cache, member fetch, last-seen name, then
/// `Unknown player`) and role mentions use `role_name`.
pub async fn resolve_prediction_text<R>(
    transport: &dyn DiscordTransport,
    guild_id: i64,
    text: &str,
    role_name: R,
) -> String
where
    R: Fn(i64) -> Option<String>,
{
    let player_ids = summary_mention_users(text)
        .into_iter()
        .filter_map(|id| i64::try_from(id).ok())
        .collect::<Vec<_>>();
    let names =
        resolve_guild_player_names(transport, u64::try_from(guild_id).ok(), &player_ids).await;
    resolve_and_neutralize_discord_mentions(text, |id| Some(names.resolve(id)), role_name)
}

/// Display text for when Discord cannot be asked for names at all: mentions
/// become placeholders rather than IDs or mention markup.
pub fn unresolved_prediction_text(text: &str) -> String {
    resolve_and_neutralize_discord_mentions(
        text,
        |_| Some(UNKNOWN_PLAYER.to_owned()),
        |_| Some("unknown-role".to_owned()),
    )
}

// ---------------------------------------------------------------------------
// Shop provider Discord port
// ---------------------------------------------------------------------------

#[async_trait]
pub trait ShopDiscordPort: Send + Sync {
    async fn shop_user_avatar_url(
        &self,
        guild_id: i64,
        user_id: i64,
    ) -> Result<Option<String>, String>;
}

// ---------------------------------------------------------------------------
// Survey provider Discord port
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SurveyDmHistory {
    pub channel_id: i64,
    pub bot_user_id: i64,
    pub messages: Vec<survey_policy::HistoryMessage>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurveyDmErrorKind {
    Forbidden,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SurveyDmError {
    pub kind: SurveyDmErrorKind,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurveyEditErrorKind {
    Forbidden,
    NotFound,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SurveyEditError {
    pub kind: SurveyEditErrorKind,
    pub message: String,
}

/// Survey-specific live Discord operations. The concrete Serenity adapter
/// supplies the send nonce/history behavior unavailable on the generic port.
#[async_trait]
pub trait SurveyDiscordPort: Send + Sync {
    async fn survey_guild_snapshot(
        &self,
        guild_id: i64,
    ) -> Result<survey_policy::GuildSnapshot, String>;

    async fn survey_role_snapshot(
        &self,
        guild_id: i64,
        role_id: i64,
    ) -> Result<Option<survey_policy::RoleSnapshot>, String>;

    async fn survey_send_dm(
        &self,
        discord_id: i64,
        message: DiscordMessage,
        nonce: &str,
    ) -> Result<DiscordMessageReceipt, SurveyDmError>;

    async fn survey_dm_history(
        &self,
        discord_id: i64,
        after_unix_seconds: i64,
        limit: usize,
    ) -> Result<SurveyDmHistory, String>;

    async fn survey_edit_dm(
        &self,
        channel_id: i64,
        message_id: i64,
        message: DiscordMessage,
    ) -> Result<(), SurveyEditError>;
}

// ---------------------------------------------------------------------------
// Trivia provider Discord port & transfer guard
// ---------------------------------------------------------------------------

#[async_trait]
pub trait TriviaDiscordPort: Send + Sync {
    /// True when this channel, or its thread parent, contains `gamba`.
    async fn trivia_channel_is_gamba(&self, guild_id: i64, channel_id: i64)
    -> Result<bool, String>;

    /// Equivalent to discord.py's `display_avatar.url` for embed authors.
    async fn trivia_user_avatar_url(
        &self,
        user_id: i64,
        guild_id: i64,
    ) -> Result<Option<String>, String>;

    async fn edit_trivia_message(
        &self,
        channel_id: u64,
        message_id: u64,
        response: InteractionResponse,
    ) -> Result<(), InteractionResponseError>;

    async fn delete_trivia_message(&self, channel_id: u64, message_id: u64) -> Result<(), String>;
}

type TriviaPlayerLocks = BTreeMap<i64, Weak<RwLock<()>>>;

/// A question in any guild holds its player's read guard from admission through
/// the final leaderboard write. Recovery needs both players exclusively.
#[derive(Clone, Default)]
pub struct ClassicTriviaTransferGuard {
    players: Arc<Mutex<TriviaPlayerLocks>>,
}

impl ClassicTriviaTransferGuard {
    pub fn player(&self, user_id: i64) -> Arc<RwLock<()>> {
        let mut players = self
            .players
            .lock()
            .expect("trivia player lock map poisoned");
        players.retain(|_, lock| lock.strong_count() != 0);
        if let Some(lock) = players.get(&user_id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(RwLock::new(()));
        players.insert(user_id, Arc::downgrade(&lock));
        lock
    }

    pub fn reserve_transfer(&self, old: i64, new: i64) -> Option<[OwnedRwLockWriteGuard<()>; 2]> {
        Some([
            self.player(old).try_write_owned().ok()?,
            self.player(new).try_write_owned().ok()?,
        ])
    }
}

// ---------------------------------------------------------------------------
// Wrapped provider Discord port
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WrappedDiscordProfile {
    pub display_name: String,
}

/// Narrow live Discord seam used for Wrapped's bounded name prefetch.
#[async_trait]
pub trait WrappedDiscordPort: Send + Sync {
    async fn wrapped_profile(
        &self,
        guild_id: u64,
        user_id: u64,
    ) -> Result<Option<WrappedDiscordProfile>, String>;
}

// ---------------------------------------------------------------------------
// Admin provider Discord control port
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdminDiscordHealth {
    pub guild_count: usize,
    pub latency_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdminCommandSyncResult {
    pub command_count: usize,
    pub guild_count: usize,
}

/// READY-attached Serenity cache/registry operations used by health and sync.
#[async_trait]
pub trait AdminDiscordControl: Send + Sync {
    async fn health(&self) -> AdminDiscordHealth;
    async fn sync_commands(&self) -> Result<AdminCommandSyncResult, String>;
}
