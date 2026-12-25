//! Production `/lobby` command, recovery, and raw-reaction composition.
//!
//! This module is the lift-and-shift boundary: it composes existing-schema
//! SQLite repositories with the application lobby/readycheck policies and a
//! transport-neutral Discord port. Construction hydrates durable `lobby_state`
//! before any gateway connection.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::Duration;

use crate::blocking::{blocking, offload};
use crate::replies::{followup, followup_ephemeral, respond_ephemeral};
use async_trait::async_trait;
use cama_app::ai_services::AIService;
use cama_app::curfew_service::CurfewService;
use cama_app::draft::DraftStateManager;
use cama_app::embeds::LobbyPlayer;
use cama_app::lobby_bait::LobbyBaitGenerator;
use cama_app::lobby_runtime::{
    LobbyCommandRuntime, LobbyRuntimeTransport, ResetLobbyOutcome, ResetLobbyRequest,
    ResetPendingMatchPort, ScopedPendingMatch, format_lobby_labels, is_left_over_from_last_night,
};
use cama_app::lobby_service::{
    FirstGamePoolPreviewPort, FirstGamePoolPreviews, JoinContext, JoinFailure, LobbyCreationError,
    LobbyMessageIds, LobbyModerationPort, LobbyPersistencePort, LobbyPlayerPort, LobbyRestriction,
    LobbyScope, LobbyService, LobbySnapshot, PendingMatchPort, PendingMatchState, SystemLobbyClock,
};
use cama_app::moderation::{
    ModerationService, RecordKick, suspension_scope_label, suspension_terms,
};
use cama_app::readycheck::{
    CommitPublicationResult, MINIMUM_READYCHECK_PLAYERS, READYCHECK_SWEEP_SECONDS, ReadinessGroup,
    ReadycheckCommandFailure, ReadycheckCommandPlan, ReadycheckCommandRequest,
    ReadycheckGeneration, ReadycheckPermit, ReadycheckPlayerData, ReadycheckPublication,
    ReadycheckService, ready_announcement, readycheck_description,
};
use cama_db::core_repositories::PlayerRepository;
use cama_db::curfew::CurfewRepository;
use cama_db::dota_bet_seed_repository::DotaBetSeedRepository;
use cama_db::lobby_bait_repository::LobbyBaitRepository;
use cama_db::low_priority_repository::LowPriorityRepository;
use cama_db::moderation::{ModerationRepository, ModerationSource};
use cama_db::pending_lobby::PendingLobbyRepository;
use cama_db::readycheck_repository::{
    PersistedLobbyState, ReadycheckPrunedNotice, ReadycheckRepository,
};
use cama_domain::clock::unix_now_precise;
use cama_domain::discord_content::{UNKNOWN_PLAYER, readable_player_name};
use cama_domain::dota_lobby::{AMBIGUOUS_LOBBY_MESSAGE, LOWSKILL_RATING_CUTOFF, LobbyKind};
use cama_domain::embed_safety::EmbedModel;
use cama_domain::formatting::{
    JOPACOIN_EMOJI_ID, JOPACOIN_EMOTE, escape_discord_text, format_duration_short,
};
use cama_domain::guild::{
    ChannelId as AppChannelId, GuildId as AppGuildId, MessageId as AppMessageId,
    UserId as AppUserId,
};
use cama_domain::permissions::manages_guild;
use cama_domain::rate_limiter::RateLimiter;
use thiserror::Error;
use tracing::{debug, warn};

use crate::application_config::ApplicationConfig;
use crate::curfew_sweep_worker::CurfewLobbyDisplayPort;
use crate::discord_transport::{
    DiscordEmoji, DiscordGuildPlayerNameResolver, DiscordMessage, DiscordPresence,
    DiscordTransport, GuildPlayerNameDirectory, GuildPlayerNameResolver,
    resolve_guild_player_names,
};
use crate::first_game_pool_worker::FirstGamePoolDisplayPort;
use crate::gateway_events::{
    GatewayEventObserver, ReadyRecoveryContext, ReadyRecoveryFailure, ReadyRecoveryReport,
};
use crate::lobby_daily_reset_worker::LobbyDailyResetPort;
use crate::option_ext::{lobby_choice_option, selected_lobby};
use crate::player_context::ProductionPlayerContext;
use crate::push_notification_provider::PushNotificationHooks;
use crate::raw_reactions::{RawReactionEvent, RawReactionKind, RawReactionObserver};
use crate::readycheck_sweep_worker::ReadycheckSweepPort;
use crate::registration::{
    CommandOptionKind, CommandOptionSpec, CommandSpec, ComponentRoute, InteractionActionRow,
    InteractionButton, InteractionButtonStyle, InteractionEmbed, InteractionHandler,
    InteractionHandlerError, InteractionOption, InteractionRequest, InteractionResponder,
    InteractionResponse, InteractionValue, RegistrationError, RegistrationProvider,
    RegistryBuilder,
};
use crate::runtime_ports::{
    AdminLobbyControl, AdminLobbyEjectionRequest, AdminLobbyEjectionResult,
};
pub use crate::runtime_ports::{
    ConfirmedLobbyJoin, LobbyGambaSpectator, LobbyJoinObserver, MatchLobbySnapshot,
};

mod bait;

const LEGACY_FROGLING_EMOJI_ID: u64 = 1_463_270_458_848_842_003;
const LEGACY_SWORD_EMOJI: &str = "⚔️";
const READY_EMOJI: &str = "✅";
const READYCHECK_EXPIRED_DESCRIPTION: &str =
    "⌛ This ready check has expired. Run `/readycheck` to start a new one.";
const READYCHECK_EXPIRED_FOOTER: &str = "Expired — reactions no longer count";
const READYCHECK_SHUFFLED_DESCRIPTION: &str = "🔀 This lobby has been shuffled.";
const READYCHECK_SHUFFLED_FOOTER: &str = "Shuffled — reactions no longer count";
const BELL_EMOJI: &str = "🔔";
const CLIPBOARD_EMOJI: &str = "📋";
const SPECTATOR_EMOJI: &str = "📻";
const RECONCILE_ATTEMPTS: usize = 3;
const LOBBY_MEMBERSHIP_RATE_LIMIT: usize = 3;
const LOBBY_MEMBERSHIP_RATE_LIMIT_WINDOW: u64 = 30;
const LOBBY_MEMBERSHIP_RATE_LIMIT_SCOPE: &str = "lobby-membership";

pub type LiveLobbyService =
    LobbyService<SqliteLobbyPlayers, SqlitePendingMatches, SystemLobbyClock>;
type LiveLobbyRuntime =
    LobbyCommandRuntime<SqliteLobbyPlayers, SqlitePendingMatches, SystemLobbyClock>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LobbyRuntimeConfig {
    pub lobby_channel_id: Option<u64>,
    pub low_skill_lobby_channel_id: Option<u64>,
    pub admin_user_ids: BTreeSet<u64>,
    pub ready_threshold: usize,
    pub max_players: usize,
    pub first_game_pool_daily_amount: i64,
    /// A ready check against too small a lobby wastes everyone's react.
    /// Fixed for now rather than a per-guild setting.
    pub min_readycheck_players: usize,
}

impl LobbyRuntimeConfig {
    pub fn from_application_config(
        config: &ApplicationConfig,
    ) -> Result<Self, LobbyProviderBuildError> {
        Ok(Self {
            lobby_channel_id: optional_snowflake(config.channels.lobby, "LOBBY_CHANNEL_ID")?,
            low_skill_lobby_channel_id: optional_snowflake(
                config.channels.low_skill_lobby,
                "LOWSKILL_LOBBY_CHANNEL_ID",
            )?,
            admin_user_ids: config
                .identities
                .admin_user_ids
                .iter()
                .copied()
                .map(|value| snowflake(value, "ADMIN_USER_IDS"))
                .collect::<Result<_, _>>()?,
            ready_threshold: positive_usize(
                config.values.lobby_ready_threshold,
                "LOBBY_READY_THRESHOLD",
            )?,
            max_players: positive_usize(config.values.lobby_max_players, "LOBBY_MAX_PLAYERS")?,
            first_game_pool_daily_amount: config.values.first_game_pool_daily_amount,
            min_readycheck_players: MINIMUM_READYCHECK_PLAYERS,
        })
    }
}

fn positive_usize(value: i64, name: &'static str) -> Result<usize, LobbyProviderBuildError> {
    usize::try_from(value)
        .ok()
        .filter(|value| *value > 0)
        .ok_or(LobbyProviderBuildError::InvalidConfig(name))
}

fn optional_snowflake(
    value: Option<i64>,
    name: &'static str,
) -> Result<Option<u64>, LobbyProviderBuildError> {
    value.map(|value| snowflake(value, name)).transpose()
}

fn snowflake(value: i64, name: &'static str) -> Result<u64, LobbyProviderBuildError> {
    u64::try_from(value).map_err(|_| LobbyProviderBuildError::InvalidConfig(name))
}

#[derive(Debug, Error)]
pub enum LobbyProviderBuildError {
    #[error("invalid positive/snowflake value for {0}")]
    InvalidConfig(&'static str),
    #[error("could not hydrate persisted lobby state: {0}")]
    Persistence(String),
}

#[derive(Clone, Debug)]
struct SqliteLobbyPersistence {
    repository: ReadycheckRepository,
}

impl SqliteLobbyPersistence {
    fn new(path: impl AsRef<Path>) -> Self {
        Self {
            repository: ReadycheckRepository::new(path),
        }
    }
}

impl LobbyPersistencePort for SqliteLobbyPersistence {
    fn load_all_lobbies(&self) -> Result<Vec<PersistedLobbyState>, String> {
        self.repository
            .load_all()
            .map_err(|error| error.to_string())
    }

    fn save_lobby(&self, lobby: &PersistedLobbyState) -> Result<(), String> {
        self.repository
            .save(lobby)
            .map_err(|error| error.to_string())
    }

    fn save_lobby_with_readycheck_pruned_notice(
        &self,
        lobby: &PersistedLobbyState,
        channel_id: AppChannelId,
        player_ids: &BTreeSet<AppUserId>,
    ) -> Result<(), String> {
        self.repository
            .save_with_pruned_notice(
                lobby,
                channel_id.0,
                &player_ids.iter().map(|player_id| player_id.0).collect(),
            )
            .map_err(|error| error.to_string())
    }

    fn clear_lobby(&self, scope: LobbyScope) -> Result<bool, String> {
        self.repository
            .clear(scope.lobby_id(), Some(scope.guild_id.0))
            .map_err(|error| error.to_string())
    }
}

#[derive(Clone, Debug)]
pub struct SqliteLobbyPlayers {
    repository: PlayerRepository,
    low_priority: LowPriorityRepository,
}

impl SqliteLobbyPlayers {
    fn new(path: impl AsRef<Path>) -> Self {
        Self {
            repository: PlayerRepository::new(path.as_ref()),
            low_priority: LowPriorityRepository::new(path),
        }
    }

    fn player(
        &self,
        player_id: AppUserId,
        guild_id: AppGuildId,
    ) -> Result<Option<cama_domain::player::Player>, String> {
        self.repository
            .get_by_id(player_id.0, Some(guild_id.0))
            .map_err(|error| error.to_string())
    }
}

impl LobbyPlayerPort for SqliteLobbyPlayers {
    fn glicko_rating(&self, player_id: AppUserId, guild_id: AppGuildId) -> Option<f64> {
        self.player(player_id, guild_id)
            .ok()
            .flatten()
            .and_then(|player| player.glicko_rating)
    }

    fn get_by_ids(&self, player_ids: &[AppUserId], scope: LobbyScope) -> Vec<LobbyPlayer> {
        let ids = player_ids
            .iter()
            .map(|player_id| player_id.0)
            .collect::<Vec<_>>();
        self.repository
            .get_by_ids(&ids, Some(scope.guild_id.0))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|player| {
                let discord_id = player.discord_id?;
                let preferred_roles = scope
                    .kind
                    .preferred_roles(&player)
                    .into_iter()
                    .flatten()
                    .filter_map(|role| role.parse::<u8>().ok())
                    .collect();
                Some(LobbyPlayer {
                    discord_id,
                    name: player.name,
                    low_priority: false,
                    glicko_rating: player.glicko_rating,
                    mmr: player.mmr.and_then(|mmr| i32::try_from(mmr).ok()),
                    preferred_roles,
                    guild_id: player.guild_id,
                })
            })
            .collect()
    }

    fn active_low_priority_ids(&self, player_ids: &[i64], guild_id: AppGuildId) -> HashSet<i64> {
        self.low_priority
            .get_active_ids(player_ids, Some(guild_id.0))
            .unwrap_or_else(|error| {
                warn!(%error, guild_id = guild_id.0, "could not load low-priority lobby badges");
                HashSet::new()
            })
    }
}

#[derive(Clone, Debug)]
pub struct SqlitePendingMatches {
    repository: PendingLobbyRepository,
}

#[derive(Clone, Debug)]
struct SqliteLobbyModeration {
    low_priority: LowPriorityRepository,
    repository: ModerationRepository,
}

impl SqliteLobbyModeration {
    fn new(path: impl AsRef<Path>) -> Self {
        Self {
            low_priority: LowPriorityRepository::new(path.as_ref()),
            repository: ModerationRepository::new(path),
        }
    }
}

impl LobbyModerationPort for SqliteLobbyModeration {
    fn active_suspension(
        &self,
        player_id: AppUserId,
        scope: LobbyScope,
        now: i64,
    ) -> Result<Option<LobbyRestriction>, String> {
        if let Some(suspension) = ModerationService::new(self.repository.clone())
            .get_active_suspension(player_id.0, Some(scope.guild_id.0), Some(scope.kind), now)
            .map_err(|error| format!("{error:?}"))?
        {
            return Ok(Some(suspension.into()));
        }
        let Some(state) = self
            .low_priority
            .get_state(player_id.0, Some(scope.guild_id.0))
            .map_err(|error| error.to_string())?
        else {
            return Ok(None);
        };
        state
            .queue_blocked_until(now)
            .map(|until| until.map(|until| LobbyRestriction::LowPriority { until }))
            .map_err(|error| error.to_string())
    }

    fn any_suspended(
        &self,
        player_ids: &BTreeSet<AppUserId>,
        scope: LobbyScope,
        now: i64,
    ) -> Result<bool, String> {
        let active = self
            .repository
            .list_suspensions(Some(scope.guild_id.0), true)
            .map_err(|error| error.to_string())?;
        for record in active
            .into_iter()
            .filter(|record| player_ids.contains(&AppUserId(record.discord_id)))
        {
            if record.is_active_at(now) {
                if record.scope.covers(scope.kind) {
                    return Ok(true);
                }
            } else if self
                .active_suspension(AppUserId(record.discord_id), scope, now)?
                .is_some()
            {
                // The ordinary expiry path records completion and handles a concurrent replacement.
                return Ok(true);
            }
        }
        for state in self
            .low_priority
            .list_active(Some(scope.guild_id.0))
            .map_err(|error| error.to_string())?
        {
            if player_ids.contains(&AppUserId(state.discord_id))
                && state
                    .queue_blocked_until(now)
                    .map_err(|error| error.to_string())?
                    .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl SqlitePendingMatches {
    fn new(path: impl AsRef<Path>) -> Self {
        Self {
            repository: PendingLobbyRepository::new(path),
        }
    }
}

impl PendingMatchPort for SqlitePendingMatches {
    fn pending_match_for_player(
        &self,
        guild_id: AppGuildId,
        player_id: AppUserId,
    ) -> Option<PendingMatchState> {
        self.try_pending_match_for_player(guild_id, player_id)
            .ok()
            .flatten()
    }

    fn try_pending_match_for_player(
        &self,
        guild_id: AppGuildId,
        player_id: AppUserId,
    ) -> Result<Option<PendingMatchState>, String> {
        self.repository
            .for_player(guild_id.0, player_id.0)
            .map(|pending| {
                pending.map(|pending| PendingMatchState {
                    pending_match_id: pending.pending_match_id,
                    shuffle_message_jump_url: pending.shuffle_message_jump_url,
                })
            })
            .map_err(|error| error.to_string())
    }
}

#[async_trait]
impl ResetPendingMatchPort for SqlitePendingMatches {
    async fn pending_matches(
        &self,
        guild_id: AppGuildId,
    ) -> Result<Vec<ScopedPendingMatch>, String> {
        let repository = self.repository.clone();
        offload("pending matches", move || {
            repository.all_for_guild(guild_id.0)
        })
        .await?
        .map(|pending| {
            pending
                .into_iter()
                .map(|pending| ScopedPendingMatch {
                    lobby_kind: pending.lobby_kind,
                    shuffle_message_jump_url: pending.shuffle_message_jump_url,
                })
                .collect()
        })
        .map_err(|error| error.to_string())
    }
}

/// Custom-id prefix for the Join/Leave buttons on a lobby message:
/// `lobby_button:<join|leave>:<guild_id>:<open|lowskill>`. Stateless, so a
/// button survives a restart and lands in the same handler as `/join` and
/// `/leave`.
const LOBBY_BUTTON_PREFIX: &str = "lobby_button:";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LobbyButtonAction {
    Join,
    Leave,
}

impl LobbyButtonAction {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Join => "join",
            Self::Leave => "leave",
        }
    }
}

fn lobby_button_id(scope: LobbyScope, action: LobbyButtonAction) -> String {
    format!(
        "{LOBBY_BUTTON_PREFIX}{}:{}:{}",
        action.as_str(),
        scope.guild_id.0,
        scope.kind.as_str()
    )
}

fn parse_lobby_button_id(custom_id: &str) -> Option<(LobbyButtonAction, LobbyScope)> {
    let rest = custom_id.strip_prefix(LOBBY_BUTTON_PREFIX)?;
    let mut parts = rest.split(':');
    let action = match parts.next()? {
        "join" => LobbyButtonAction::Join,
        "leave" => LobbyButtonAction::Leave,
        _ => return None,
    };
    let guild_id: i64 = parts.next()?.parse().ok()?;
    let kind = LobbyKind::parse(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((action, LobbyScope::new(AppGuildId(guild_id), kind)))
}

fn lobby_buttons(scope: LobbyScope) -> InteractionActionRow {
    InteractionActionRow::buttons(vec![
        InteractionButton::new(lobby_button_id(scope, LobbyButtonAction::Join), "Join")
            .style(InteractionButtonStyle::Success),
        InteractionButton::new(lobby_button_id(scope, LobbyButtonAction::Leave), "Leave")
            .style(InteractionButtonStyle::Secondary),
    ])
}

/// The lobby message body: the roster embed plus its Join/Leave buttons.
/// Every post and every repaint of the lobby message goes through here,
/// because a Discord edit replaces the component rows wholesale — an edit
/// that only carried the embed would silently strip the buttons.
fn lobby_display_response(scope: LobbyScope, embed: InteractionEmbed) -> InteractionResponse {
    InteractionResponse::message("")
        .embed(embed)
        .action_row(lobby_buttons(scope))
}

fn private_suspension_message(restriction: &LobbyRestriction) -> String {
    let suspension = match restriction {
        LobbyRestriction::Suspension(suspension) => suspension,
        LobbyRestriction::LowPriority { until } => {
            return format!(
                "You cannot queue during the first 24 hours of low priority. Queue reopens <t:{until}:F> (<t:{until}:R>)."
            );
        }
    };
    let scope = suspension_scope_label(suspension.scope);
    let terms = suspension_terms(suspension);
    format!(
        "You are suspended from {scope} {terms}. Reason: {}",
        suspension.reason
    )
}

fn interaction_embed(embed: EmbedModel) -> InteractionEmbed {
    InteractionEmbed {
        title: embed.title,
        description: embed.description,
        footer: embed.footer,
        fields: embed
            .fields
            .into_iter()
            .map(|field| crate::registration::InteractionEmbedField {
                name: field.name,
                value: field.value,
                inline: field.inline,
            })
            .collect(),
        ..InteractionEmbed::default()
    }
}

struct LobbyRuntimeState {
    players: SqliteLobbyPlayers,
    pending_matches: SqlitePendingMatches,
    service: Arc<LiveLobbyService>,
    readycheck_persistence: Arc<SqliteLobbyPersistence>,
    spectators: cama_db::dota_spectator_repository::DotaSpectatorRepository,
    spectator_matches: cama_db::match_runtime::PendingMatchRepository,
    commands: Arc<LiveLobbyRuntime>,
    readychecks: ReadycheckService,
    drafts: Arc<DraftStateManager>,
    transport: Arc<dyn DiscordTransport>,
    config: LobbyRuntimeConfig,
    first_game_previews: RuntimeFirstGamePoolPreviews,
    moderation: ModerationRepository,
    curfew: CurfewService,
    join_observer: RwLock<Option<Arc<dyn LobbyJoinObserver>>>,
    push_notifications: RwLock<Option<PushNotificationHooks>>,
    membership_rate_limiter: StdMutex<RateLimiter>,
    bait_rate_limiter: StdMutex<RateLimiter>,
    bait_initial_players: StdMutex<BTreeMap<i64, BTreeSet<i64>>>,
    baits: LobbyBaitRepository,
    bait_generator: RwLock<Arc<LobbyBaitGenerator>>,
    player_context: Arc<ProductionPlayerContext>,
    bait_moderation: Arc<SqliteLobbyModeration>,
    display_locks: StdMutex<BTreeMap<LobbyScope, Arc<tokio::sync::Mutex<()>>>>,
}

#[derive(Debug, Error)]
enum ReadycheckNoticePublishError {
    #[error("{0}")]
    Delivery(String),
    #[error("{0}")]
    Fatal(String),
}

#[derive(Clone, Copy, Debug)]
struct LobbyMembershipRateLimitClaim {
    at: f64,
    guild_id: i64,
    user_id: i64,
}

struct LobbyMembershipRateLimitLease {
    state: Arc<LobbyRuntimeState>,
    claim: Option<LobbyMembershipRateLimitClaim>,
}

impl LobbyMembershipRateLimitLease {
    fn new(state: Arc<LobbyRuntimeState>, claim: LobbyMembershipRateLimitClaim) -> Self {
        Self {
            state,
            claim: Some(claim),
        }
    }

    fn take_claim(&mut self) -> Option<LobbyMembershipRateLimitClaim> {
        self.claim.take()
    }
}

impl Drop for LobbyMembershipRateLimitLease {
    fn drop(&mut self) {
        if let Some(claim) = self.claim.take() {
            self.state.refund_membership_change(claim);
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum LobbyMembershipRateLimitDecision {
    Allowed(LobbyMembershipRateLimitClaim),
    RetryAfter(u64),
}

impl LobbyRuntimeState {
    fn claim_membership_change(
        &self,
        guild_id: AppGuildId,
        user_id: AppUserId,
    ) -> Result<LobbyMembershipRateLimitDecision, String> {
        let at = unix_now_precise();
        let decision = self
            .membership_rate_limiter
            .lock()
            .map_err(|_| "lobby membership rate-limit lock was poisoned".to_owned())?
            .check_at(
                at,
                LOBBY_MEMBERSHIP_RATE_LIMIT_SCOPE,
                guild_id.0,
                user_id.0,
                LOBBY_MEMBERSHIP_RATE_LIMIT,
                LOBBY_MEMBERSHIP_RATE_LIMIT_WINDOW,
            );
        if decision.allowed {
            Ok(LobbyMembershipRateLimitDecision::Allowed(
                LobbyMembershipRateLimitClaim {
                    at,
                    guild_id: guild_id.0,
                    user_id: user_id.0,
                },
            ))
        } else {
            Ok(LobbyMembershipRateLimitDecision::RetryAfter(
                decision.retry_after_seconds,
            ))
        }
    }

    fn refund_membership_change(&self, claim: LobbyMembershipRateLimitClaim) {
        match self.membership_rate_limiter.lock() {
            Ok(mut limiter) => {
                if !limiter.refund_at(
                    claim.at,
                    LOBBY_MEMBERSHIP_RATE_LIMIT_SCOPE,
                    claim.guild_id,
                    claim.user_id,
                ) {
                    debug!(
                        guild_id = claim.guild_id,
                        user_id = claim.user_id,
                        "lobby membership rate-limit claim already expired"
                    );
                }
            }
            Err(error) => {
                warn!(%error, "could not refund lobby membership rate-limit claim");
            }
        }
    }
}

#[derive(Clone, Debug)]
struct RuntimeFirstGamePoolPreviews {
    repository: DotaBetSeedRepository,
    daily_amount: i64,
}

impl RuntimeFirstGamePoolPreviews {
    fn load(&self, guild_id: AppGuildId, game_date: &str) -> Result<FirstGamePoolPreviews, String> {
        self.repository
            .first_game_player_pool_previews(Some(guild_id.0), Some(game_date), self.daily_amount)
            .map(|balances| FirstGamePoolPreviews {
                open: balances.open,
                low_skill: balances.low_skill,
            })
            .map_err(|error| error.to_string())
    }
}

impl FirstGamePoolPreviewPort for RuntimeFirstGamePoolPreviews {
    fn first_game_pool_previews(&self, guild_id: AppGuildId) -> FirstGamePoolPreviews {
        self.load(guild_id, &cama_domain::game_date::get_game_date())
            .unwrap_or_else(|error| {
                warn!(%error, guild_id = guild_id.0, "first-game pool preview read failed");
                FirstGamePoolPreviews {
                    open: 0,
                    low_skill: 0,
                }
            })
    }
}

struct LoadedFirstGamePoolPreviews(FirstGamePoolPreviews);

impl FirstGamePoolPreviewPort for LoadedFirstGamePoolPreviews {
    fn first_game_pool_previews(&self, _guild_id: AppGuildId) -> FirstGamePoolPreviews {
        self.0
    }
}

impl LobbyRuntimeState {
    async fn render_player_name(
        &self,
        guild_id: AppGuildId,
        player_id: AppUserId,
        supplied_name: Option<&str>,
    ) -> String {
        resolve_guild_player_names(
            self.transport.as_ref(),
            u64::try_from(guild_id.0).ok().filter(|id| *id != 0),
            &[player_id.0],
        )
        .await
        .resolve_or(player_id.0, supplied_name.unwrap_or_default())
    }

    async fn player_name_overrides(
        &self,
        guild_id: AppGuildId,
        player_ids: &BTreeSet<AppUserId>,
    ) -> BTreeMap<i64, String> {
        let player_ids = player_ids
            .iter()
            .map(|player_id| player_id.0)
            .collect::<Vec<_>>();
        let names = resolve_guild_player_names(
            self.transport.as_ref(),
            u64::try_from(guild_id.0).ok().filter(|id| *id != 0),
            &player_ids,
        )
        .await;
        player_ids
            .into_iter()
            .map(|id| (id, names.resolve(id)))
            .collect()
    }

    async fn classify_readycheck_players(
        &self,
        lobby: &LobbySnapshot,
    ) -> (
        BTreeMap<AppUserId, ReadycheckPlayerData>,
        BTreeSet<AppUserId>,
    ) {
        let now = unix_now_precise();
        let guild_names = resolve_guild_player_names(
            self.transport.as_ref(),
            u64::try_from(lobby.scope.guild_id.0).ok(),
            &lobby.players.iter().map(|id| id.0).collect::<Vec<_>>(),
        )
        .await;
        let mut data = BTreeMap::new();
        let mut mentionable = BTreeSet::new();
        for player_id in &lobby.players {
            let member = match (to_u64(lobby.scope.guild_id.0), to_u64(player_id.0)) {
                (Ok(guild_id), Ok(player_id)) => self
                    .transport
                    .guild_member(guild_id, player_id)
                    .await
                    .ok()
                    .flatten(),
                _ => None,
            };
            let joined_at = lobby.player_join_times.get(player_id).copied();
            let recent = joined_at.is_some_and(|joined_at| now - joined_at < 10.0 * 60.0);
            let (name, group, signals) = member.map_or_else(
                || {
                    (
                        guild_names.resolve(player_id.0),
                        if recent {
                            ReadinessGroup::Recent
                        } else {
                            ReadinessGroup::Afk
                        },
                        if recent { "🆕" } else { "🔴" }.to_owned(),
                    )
                },
                |member| {
                    mentionable.insert(*player_id);
                    let playing_dota = member
                        .activities
                        .iter()
                        .any(|activity| activity.to_lowercase().contains("dota"));
                    let group = if recent {
                        ReadinessGroup::Recent
                    } else if playing_dota {
                        ReadinessGroup::PlayingDota
                    } else if member.in_voice
                        || matches!(
                            member.presence,
                            DiscordPresence::Online | DiscordPresence::DoNotDisturb
                        )
                    {
                        ReadinessGroup::Ready
                    } else {
                        ReadinessGroup::Afk
                    };
                    let mut signals = String::new();
                    if recent {
                        signals.push('🆕');
                    }
                    if member.in_voice {
                        signals.push_str(if member.deafened { "🔇" } else { "🔊" });
                    }
                    if playing_dota {
                        signals.push('🎮');
                    }
                    signals.push_str(match member.presence {
                        DiscordPresence::Online | DiscordPresence::DoNotDisturb => "🟢",
                        DiscordPresence::Idle => "🟡",
                        DiscordPresence::Offline | DiscordPresence::Unknown => "🔴",
                    });
                    let name = if guild_names.contains(player_id.0) {
                        guild_names.resolve(player_id.0)
                    } else {
                        GuildPlayerNameDirectory::new(Some(BTreeMap::from([(
                            member.user_id,
                            member.display_name,
                        )])))
                        .resolve(player_id.0)
                    };
                    (name, group, signals)
                },
            );
            data.insert(
                *player_id,
                ReadycheckPlayerData {
                    name,
                    group,
                    signals,
                    joined_at: joined_at.map(|joined_at| joined_at as i64),
                },
            );
        }
        (data, mentionable)
    }

    async fn pending_readycheck_pruned_notices(
        &self,
    ) -> Result<Vec<ReadycheckPrunedNotice>, String> {
        let persistence = Arc::clone(&self.readycheck_persistence);
        let listing = blocking("pending readycheck pruned notices", move || {
            persistence.repository.pending_pruned_notices()
        })
        .await?;
        for key in &listing.skipped_keys {
            warn!(%key, "skipping undecodable ready-check removal notice");
        }
        Ok(listing.notices)
    }

    async fn publish_readycheck_pruned_notice(
        &self,
        notice: ReadycheckPrunedNotice,
    ) -> Result<(), ReadycheckNoticePublishError> {
        let scope = readycheck_notice_scope(&notice).ok_or_else(|| {
            ReadycheckNoticePublishError::Fatal(format!(
                "invalid ready-check removal notice lobby id {}",
                notice.lobby_id
            ))
        })?;
        let users = notice
            .player_ids
            .iter()
            .filter_map(|id| u64::try_from(*id).ok().filter(|id| *id != 0))
            .collect::<BTreeSet<_>>();
        let channel_id = to_u64(notice.channel_id).map_err(ReadycheckNoticePublishError::Fatal)?;
        // Discord's nonce dedup window is only minutes wide, while this outbox
        // is at-least-once: a send whose acknowledgement DELETE was lost (busy
        // database, crash before ack) is retried on the next Ready/Resume.
        // History is checked for the durable delivery key first so an
        // already-delivered notice is acknowledged without pinging the pruned
        // players a second time.
        if !users.is_empty()
            && !self
                .pruned_notice_already_delivered(channel_id, &notice)
                .await?
        {
            let names = resolve_guild_player_names(
                self.transport.as_ref(),
                u64::try_from(scope.guild_id.0).ok(),
                &notice.player_ids.iter().copied().collect::<Vec<_>>(),
            )
            .await;
            self.transport
                .send_message_with_delivery_key(
                    channel_id,
                    notice.delivery_nonce(),
                    readycheck_pruned_players_message(scope.kind, &users, &names),
                )
                .await
                .map_err(ReadycheckNoticePublishError::Delivery)?;
        }
        let persistence = Arc::clone(&self.readycheck_persistence);
        let acknowledged = tokio::task::spawn_blocking(move || {
            persistence
                .repository
                .acknowledge_pruned_notice(&notice)
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| ReadycheckNoticePublishError::Fatal(error.to_string()))?
        .map_err(ReadycheckNoticePublishError::Fatal)?;
        if !acknowledged {
            debug!(
                ?scope,
                "ready-check removal notice was already acknowledged"
            );
        }
        Ok(())
    }

    async fn pruned_notice_already_delivered(
        &self,
        channel_id: u64,
        notice: &ReadycheckPrunedNotice,
    ) -> Result<bool, ReadycheckNoticePublishError> {
        use crate::discord_transport::DeliveryHistoryPage;
        // Legacy rows have no timestamp. Walk back to the beginning for
        // those rows so an old acknowledgement loss cannot cause another ping.
        let since = notice.created_at.unwrap_or(0);
        let mut before = None;
        loop {
            match self
                .transport
                .delivery_history_page(channel_id, notice.delivery_nonce(), since, before, 500)
                .await
                .map_err(ReadycheckNoticePublishError::Delivery)?
            {
                DeliveryHistoryPage::Found(_) => return Ok(true),
                DeliveryHistoryPage::Exhausted => return Ok(false),
                DeliveryHistoryPage::ContinueBefore(cursor) => before = Some(cursor),
            }
        }
    }

    async fn publish_pending_readycheck_pruned_notices_for_scope(
        &self,
        scope: LobbyScope,
    ) -> Result<(), String> {
        let persistence = Arc::clone(&self.readycheck_persistence);
        let listing = blocking(
            "publish pending readycheck pruned notices for scope",
            move || {
                persistence
                    .repository
                    .pending_pruned_notices_for(scope.lobby_id(), scope.guild_id.0)
            },
        )
        .await?;
        for key in &listing.skipped_keys {
            warn!(%key, ?scope, "skipping undecodable ready-check removal notice");
        }
        for notice in listing.notices {
            match self.publish_readycheck_pruned_notice(notice).await {
                Ok(()) => {}
                Err(ReadycheckNoticePublishError::Delivery(error)) => {
                    warn!(
                        %error,
                        ?scope,
                        "ready-check removal notice delivery failed; retained for retry"
                    );
                }
                Err(ReadycheckNoticePublishError::Fatal(error)) => return Err(error),
            }
        }
        Ok(())
    }

    /// Mirror Python's `sync_readycheck_with_lobby`: an active generation is
    /// reconciled against the post-mutation roster, recent signups are
    /// state-auto-confirmed unless they explicitly withdrew, stale physical
    /// reactions are removed best effort, and the generation is repainted.
    async fn sync_readycheck_with_lobby(&self, scope: LobbyScope) {
        self.sync_ready_lobby(scope);
        let Some(previous) = self.readychecks.readycheck_generation(scope) else {
            return;
        };
        let Some(lobby) = self.service.get_lobby(scope) else {
            return;
        };
        let (player_data, _) = self.classify_readycheck_players(&lobby).await;
        let lobby_ids = player_data.keys().copied().collect::<BTreeSet<_>>();
        let declined = previous.declined;
        let auto_confirm = player_data
            .iter()
            .filter_map(|(player_id, data)| {
                (data.group == ReadinessGroup::Recent && !declined.contains(player_id))
                    .then_some(*player_id)
            })
            .collect::<BTreeSet<_>>();
        let departed_confirmations = previous
            .reacted
            .iter()
            .copied()
            .filter(|player_id| !lobby_ids.contains(player_id));
        let new_unconfirmed = lobby_ids
            .difference(&previous.lobby_ids)
            .copied()
            .filter(|player_id| !previous.reacted.contains(player_id))
            .filter(|player_id| !auto_confirm.contains(player_id));
        for player_id in departed_confirmations.chain(new_unconfirmed) {
            let (Ok(channel_id), Ok(message_id), Ok(user_id)) = (
                to_u64(previous.channel_id.0),
                to_u64(previous.message_id.0),
                to_u64(player_id.0),
            ) else {
                continue;
            };
            if let Err(error) = self
                .transport
                .remove_reaction(
                    channel_id,
                    message_id,
                    &DiscordEmoji::unicode(READY_EMOJI),
                    user_id,
                )
                .await
            {
                debug!(%error, ?scope, user_id, "readycheck roster reaction cleanup failed");
            }
        }
        if !self
            .readychecks
            .update_readycheck_data(scope, player_data, previous.message_id)
        {
            return;
        }
        for player_id in auto_confirm {
            self.readychecks
                .auto_confirm_readycheck_player(scope, player_id, previous.message_id);
        }
        let Some(generation) = self.readychecks.readycheck_generation(scope) else {
            return;
        };
        let embed = readycheck_embed(
            scope.kind,
            &generation.player_data,
            &generation.reacted,
            self.config.ready_threshold,
        );
        match (
            to_u64(generation.channel_id.0),
            to_u64(generation.message_id.0),
        ) {
            (Ok(channel_id), Ok(message_id)) => {
                if let Err(error) = self
                    .transport
                    .edit_message(
                        channel_id,
                        message_id,
                        DiscordMessage::silent(InteractionResponse::message("").embed(embed))
                            .preserving_content(),
                    )
                    .await
                {
                    warn!(%error, ?scope, "readycheck roster repaint failed");
                }
            }
            _ => warn!(?scope, "readycheck roster repaint has invalid Discord IDs"),
        }
        self.notify_readycheck_completion(scope, generation.message_id)
            .await;
    }

    /// Repaint a retired ready check so its message stops inviting reactions
    /// that no longer count. Only the players who confirmed are kept.
    async fn publish_retired_readycheck(
        &self,
        scope: LobbyScope,
        generation: &ReadycheckGeneration,
        description: &str,
        footer: &str,
    ) {
        let confirmed = generation
            .player_data
            .iter()
            .filter(|(player_id, _)| generation.reacted.contains(player_id))
            .map(|(player_id, data)| (*player_id, data.clone()))
            .collect();
        let embed = readycheck_embed(
            scope.kind,
            &confirmed,
            &generation.reacted,
            self.config.ready_threshold,
        )
        .description(description)
        .color(0x95_a5_a6)
        .footer(footer);
        match (
            to_u64(generation.channel_id.0),
            to_u64(generation.message_id.0),
        ) {
            (Ok(channel_id), Ok(message_id)) => {
                if let Err(error) = self
                    .transport
                    .edit_message(
                        channel_id,
                        message_id,
                        DiscordMessage::silent(InteractionResponse::message("").embed(embed))
                            .preserving_content(),
                    )
                    .await
                {
                    warn!(%error, ?scope, "retired readycheck repaint failed");
                }
            }
            _ => warn!(?scope, "retired readycheck repaint has invalid Discord IDs"),
        }
    }

    /// Best-effort push-notification fan-out for a freshly launched
    /// readycheck. `mention_ids` already excludes anyone who does not need to
    /// react (an auto-confirmed invoker, a recently-ready player), matching
    /// the same set Discord mentions in the readycheck message. Only fires
    /// when the readycheck's full invited roster has reached the ready
    /// threshold: a readycheck run against a partial lobby is not the
    /// "everyone's here, go respond" moment players want pushed to their phone.
    fn notify_readycheck_launched(&self, scope: LobbyScope, mention_ids: &BTreeSet<AppUserId>) {
        let Ok(guild_id) = to_u64(scope.guild_id.0) else {
            return;
        };
        let Some(generation) = self.readychecks.readycheck_generation(scope) else {
            return;
        };
        if generation.lobby_ids.len() < self.config.ready_threshold {
            return;
        }
        let jump_url =
            discord_jump_url(scope.guild_id, generation.channel_id, generation.message_id).ok();
        if let Ok(hooks) = self.push_notifications.read()
            && let Some(hooks) = hooks.as_ref()
        {
            hooks.notify_readycheck_launched(
                guild_id,
                mention_ids
                    .iter()
                    .filter_map(|player_id| u64::try_from(player_id.0).ok()),
                jump_url,
            );
        }
    }

    async fn notify_readycheck_completion(&self, scope: LobbyScope, message_id: AppMessageId) {
        if !self.readychecks.take_completion_notification_at_threshold(
            scope,
            message_id,
            self.config.ready_threshold,
        ) {
            return;
        }
        let Some(generation) = self.readychecks.readycheck_generation(scope) else {
            return;
        };
        let lobby = self.service.get_lobby(scope);
        let target_channel_id = lobby
            .as_ref()
            .and_then(|lobby| lobby.message_ids.origin_channel_id)
            .unwrap_or(generation.channel_id);
        let Ok(channel_id) = to_u64(target_channel_id.0) else {
            warn!(
                ?scope,
                "readycheck completion has invalid origin/fallback channel id"
            );
            self.readychecks
                .release_completion_notification(scope, message_id);
            return;
        };
        // Ping the confirmed players still in the lobby: they are the roster
        // `/shuffle` will use.
        let confirmed = generation
            .reacted
            .iter()
            .filter(|player_id| {
                lobby
                    .as_ref()
                    .is_none_or(|lobby| lobby.players.contains(player_id))
            })
            .filter_map(|player_id| u64::try_from(player_id.0).ok())
            .collect::<BTreeSet<_>>();
        let mut content = ready_announcement(scope.kind, self.config.ready_threshold);
        if !confirmed.is_empty() {
            let tags = confirmed
                .iter()
                .map(|user_id| format!("<@{user_id}>"))
                .collect::<Vec<_>>()
                .join(" ");
            content.push('\n');
            content.push_str(&tags);
        }
        let result = self
            .transport
            .send_message(
                channel_id,
                DiscordMessage::mentioning(
                    InteractionResponse::message(content)
                        .with_user_mentions(confirmed.iter().copied()),
                    confirmed,
                ),
            )
            .await;
        if let Err(error) = result {
            warn!(%error, ?scope, "readycheck completion notification failed");
            self.readychecks
                .release_completion_notification(scope, message_id);
        }
    }

    fn sync_ready_lobby(&self, scope: LobbyScope) {
        if let Some(lobby) = self.service.get_lobby(scope) {
            self.readychecks
                .put_lobby(scope, lobby.players, lobby.message_ids.thread_id);
        } else {
            self.readychecks.reset_lobby(scope);
        }
    }

    fn scope_for_lobby_message(
        &self,
        guild_id: Option<u64>,
        message_id: u64,
    ) -> Option<LobbyScope> {
        let guild_id = i64::try_from(guild_id?).ok()?;
        let message_id = i64::try_from(message_id).ok()?;
        self.service.open_lobbies().into_iter().find_map(|lobby| {
            (lobby.scope.guild_id == AppGuildId(guild_id)
                && lobby.message_ids.message_id == Some(AppMessageId(message_id)))
            .then_some(lobby.scope)
        })
    }

    fn scope_for_readycheck_message(
        &self,
        guild_id: Option<u64>,
        message_id: u64,
    ) -> Option<LobbyScope> {
        let guild_id = i64::try_from(guild_id?).ok()?;
        let message_id = i64::try_from(message_id).ok()?;
        [LobbyKind::Open, LobbyKind::LowSkill]
            .into_iter()
            .map(|kind| LobbyScope::new(AppGuildId(guild_id), kind))
            .find(|scope| {
                self.readychecks
                    .readycheck_generation(*scope)
                    .is_some_and(|generation| generation.message_id == AppMessageId(message_id))
            })
    }

    fn display_lock(&self, scope: LobbyScope) -> Arc<tokio::sync::Mutex<()>> {
        self.display_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(scope)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    async fn sync_lobby_display(&self, scope: LobbyScope) -> Result<(), String> {
        let lock = self.display_lock(scope);
        let _guard = lock.lock().await;
        let lobby = self
            .service
            .get_lobby(scope)
            .ok_or_else(|| "lobby no longer exists".to_owned())?;
        let service = Arc::clone(&self.service);
        let previews = self.first_game_previews.clone();
        let name_overrides = self
            .player_name_overrides(scope.guild_id, &lobby.players)
            .await;
        let lobby_for_embed = lobby.clone();
        let embed = offload("lobby display render", move || {
            interaction_embed(service.build_lobby_embed_with_name_overrides(
                &lobby_for_embed,
                Some(&previews),
                Some(&name_overrides),
            ))
        })
        .await?;
        self.publish_lobby_display(
            &lobby,
            DiscordMessage::silent(lobby_display_response(scope, embed)),
        )
        .await
    }

    /// Caller holds the display lock. Discord's thread starter is a preview of
    /// the parent message, so its buttons cannot be clicked inside the thread.
    /// Persist a separate bot-authored message there and repaint both surfaces.
    async fn publish_lobby_display(
        &self,
        lobby: &LobbySnapshot,
        message: DiscordMessage,
    ) -> Result<(), String> {
        let ids = &lobby.message_ids;
        let channel_id = ids.channel_id.ok_or("lobby has no channel id")?;
        let message_id = ids.message_id.ok_or("lobby has no message id")?;
        let parent_result = self
            .transport
            .edit_message(
                to_u64(channel_id.0)?,
                to_u64(message_id.0)?,
                message.clone().preserving_content(),
            )
            .await;
        // A deleted parent must not prevent the thread controls from refreshing.
        let thread_result = self.publish_thread_display(lobby, message).await;
        parent_result.and(thread_result)
    }

    async fn publish_thread_display(
        &self,
        lobby: &LobbySnapshot,
        message: DiscordMessage,
    ) -> Result<(), String> {
        let Some(thread_id) = lobby.message_ids.thread_id else {
            return Ok(());
        };
        let channel_id = to_u64(thread_id.0)?;
        if let Some(message_id) = lobby
            .message_ids
            .embed_message_id
            .filter(|id| Some(*id) != lobby.message_ids.message_id)
        {
            let result = self
                .edit_thread_display(
                    channel_id,
                    to_u64(message_id.0)?,
                    message.clone().preserving_content(),
                )
                .await;
            // Only replace a message when Discord confirms it is missing.
            if result.is_ok()
                || self
                    .transport
                    .fetch_message(channel_id, to_u64(message_id.0)?)
                    .await?
                    .is_some()
            {
                return result;
            }
        }
        let parent_id = lobby
            .message_ids
            .message_id
            .ok_or("lobby has no message id")?;
        let delivery_key = format!("lobby:{}", parent_id.0);
        let receipt = match self
            .transport
            .find_message_by_delivery_key(
                channel_id,
                &delivery_key,
                lobby.created_at_ns / 1_000_000_000,
                100,
            )
            .await?
        {
            Some(receipt) => {
                self.edit_thread_display(
                    channel_id,
                    receipt.message_id,
                    message.preserving_content(),
                )
                .await?;
                receipt
            }
            None => {
                self.transport
                    .send_message_with_delivery_key(channel_id, &delivery_key, message)
                    .await?
            }
        };
        let mut ids = lobby.message_ids.clone();
        ids.embed_message_id = Some(AppMessageId(
            i64::try_from(receipt.message_id).map_err(|_| "thread lobby message id overflow")?,
        ));
        let service = Arc::clone(&self.service);
        let scope = lobby.scope;
        let saved = blocking("thread lobby persistence", move || {
            service.set_lobby_message_ids(scope, ids)
        })
        .await?;
        if !saved {
            let _ = self
                .transport
                .delete_message(channel_id, receipt.message_id)
                .await;
            return Err("lobby closed before thread controls were saved".to_owned());
        }
        Ok(())
    }

    async fn edit_thread_display(
        &self,
        thread_id: u64,
        message_id: u64,
        message: DiscordMessage,
    ) -> Result<(), String> {
        let result = self
            .transport
            .edit_message(thread_id, message_id, message.clone())
            .await;
        if result.is_err() && self.transport.unarchive_thread(thread_id).await.is_ok() {
            // Existing controls can survive a restart in an idle, archived
            // thread. Reopen it without changing its name or lock settings.
            return self
                .transport
                .edit_message(thread_id, message_id, message)
                .await;
        }
        result
    }

    async fn close_lobby_display(
        &self,
        scope: LobbyScope,
        ids: &LobbyMessageIds,
        reason: &str,
    ) -> Result<(), String> {
        let lock = self.display_lock(scope);
        let _guard = lock.lock().await;
        let message = DiscordMessage::silent(
            InteractionResponse::message("").embed(
                InteractionEmbed::titled(format!("{} — {reason}", scope.kind.label()))
                    .description("This lobby is closed.")
                    .color(0xe7_4c_3c),
            ),
        )
        .preserving_content();
        let mut errors = Vec::new();
        for (channel_id, message_id) in ids.channel_id.zip(ids.message_id).into_iter().chain(
            ids.thread_id.zip(
                ids.embed_message_id
                    .filter(|id| Some(*id) != ids.message_id),
            ),
        ) {
            let result = if Some(channel_id) == ids.thread_id {
                self.edit_thread_display(
                    to_u64(channel_id.0)?,
                    to_u64(message_id.0)?,
                    message.clone(),
                )
                .await
            } else {
                self.transport
                    .edit_message(
                        to_u64(channel_id.0)?,
                        to_u64(message_id.0)?,
                        message.clone(),
                    )
                    .await
            };
            if let Err(error) = result {
                errors.push(error);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

fn to_u64(value: i64) -> Result<u64, String> {
    u64::try_from(value).map_err(|_| format!("invalid persisted Discord snowflake {value}"))
}

#[derive(Clone)]
pub struct LobbyRegistrationProvider {
    handler: Arc<LobbyInteractionHandler>,
    gateway_observer: Arc<LobbyGatewayObserver>,
    reaction_observer: Arc<LobbyRawReactionObserver>,
}

/// Read-only draft facts needed by `/shuffle` preflight policy.
///
/// The match extension deliberately receives this projection from the live
/// lobby provider instead of a second [`DraftStateManager`]. That keeps the
/// captain/admin restart hint tied to the same process-local draft generation
/// used by `/lobby` and `/draft`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatchActiveDraft {
    pub lobby_kind: LobbyKind,
    pub captain_ids: BTreeSet<i64>,
}

pub enum NewMatchReservation {
    Reserved,
    Unavailable,
    Pending(Vec<i64>),
}

/// Cloneable bridge from `/match` to the single production lobby runtime.
///
/// Constructing another `LobbyService` would create independent in-flight
/// reservations and operation locks over the same durable lobby rows. This
/// handle intentionally retains the existing `Arc<LobbyRuntimeState>` so
/// shuffle, join, leave, readycheck, and reset serialize on exactly one state
/// graph.
#[derive(Clone)]
pub struct MatchLobbyPort {
    state: Arc<LobbyRuntimeState>,
}

#[derive(Clone)]
struct LobbyAdminControl {
    state: Arc<LobbyRuntimeState>,
}

#[async_trait]
impl AdminLobbyControl for LobbyAdminControl {
    async fn eject_suspended_player(
        &self,
        request: AdminLobbyEjectionRequest,
    ) -> Result<AdminLobbyEjectionResult, String> {
        let guild_id = AppGuildId(request.guild_id);
        let player_id = AppUserId(request.player_id);
        let kinds = self
            .state
            .service
            .get_lobby_kinds_for_player(player_id, guild_id)
            .into_iter()
            .filter(|kind| request.scope.covers(*kind))
            .collect::<Vec<_>>();
        let mut result = AdminLobbyEjectionResult {
            applicable_lobbies: kinds.iter().map(|kind| kind.label().to_owned()).collect(),
            evicted_lobbies: Vec::new(),
        };
        for kind in kinds {
            let scope = LobbyScope::new(guild_id, kind);
            let operation_lock = self.state.commands.scope_operation_lock(scope);
            let _guard = operation_lock.lock().await;
            let state = Arc::clone(&self.state);
            let removed = blocking("suspension lobby", move || {
                state.service.leave_lobby(player_id, scope)
            })
            .await?;
            if !removed {
                continue;
            }
            result.evicted_lobbies.push(kind.label().to_owned());
            self.state.sync_readycheck_with_lobby(scope).await;
            self.best_effort_display_refresh(scope, "suspension").await;
            let Some(name) = &request.announcement_name else {
                continue;
            };
            if let Some(thread_id) = self
                .state
                .service
                .get_lobby(scope)
                .and_then(|lobby| lobby.message_ids.thread_id)
                .and_then(|thread_id| to_u64(thread_id.0).ok())
                && let Err(error) = self
                    .state
                    .transport
                    .send_message(
                        thread_id,
                        DiscordMessage::silent(InteractionResponse::message(format!(
                            "⛔ **{name}** was temporarily suspended from matchmaking by an admin."
                        ))),
                    )
                    .await
            {
                warn!(%error, ?scope, "suspension lobby activity publication failed");
            }
        }
        Ok(result)
    }
}

impl LobbyAdminControl {
    async fn best_effort_display_refresh(&self, scope: LobbyScope, operation: &'static str) {
        let has_display = self.state.service.get_lobby(scope).is_some_and(|lobby| {
            lobby.message_ids.channel_id.is_some() && lobby.message_ids.message_id.is_some()
        });
        if has_display && let Err(error) = self.state.sync_lobby_display(scope).await {
            warn!(%error, ?scope, operation, "admin lobby display refresh failed");
        }
    }
}

impl MatchLobbyPort {
    #[must_use]
    pub fn lobby_kinds_for_player(&self, guild_id: i64, player_id: i64) -> Vec<LobbyKind> {
        self.state
            .service
            .get_lobby_kinds_for_player(AppUserId(player_id), AppGuildId(guild_id))
    }

    /// Return the same per-scope mutex used by every live lobby mutation.
    #[must_use]
    pub fn operation_lock(
        &self,
        guild_id: i64,
        lobby_kind: LobbyKind,
    ) -> Arc<tokio::sync::Mutex<()>> {
        self.state
            .commands
            .scope_operation_lock(LobbyScope::new(AppGuildId(guild_id), lobby_kind))
    }

    #[must_use]
    pub fn snapshot(&self, guild_id: i64, lobby_kind: LobbyKind) -> Option<MatchLobbySnapshot> {
        let scope = LobbyScope::new(AppGuildId(guild_id), lobby_kind);
        let lobby = self.state.service.get_lobby(scope)?;
        let confirmed_player_ids =
            self.state
                .readychecks
                .readycheck_generation(scope)
                .map(|generation| {
                    generation
                        .reacted
                        .into_iter()
                        .map(|player_id| player_id.0)
                        .collect()
                });
        Some(MatchLobbySnapshot {
            guild_id,
            lobby_kind,
            created_by: lobby.created_by.map(|player_id| player_id.0),
            player_ids: lobby
                .players
                .into_iter()
                .map(|player_id| player_id.0)
                .collect(),
            player_join_times: lobby
                .player_join_times
                .into_iter()
                .map(|(player_id, joined_at)| (player_id.0, joined_at))
                .collect(),
            confirmed_player_ids,
            ready_threshold: self.state.config.ready_threshold,
            lobby_channel_id: lobby
                .message_ids
                .channel_id
                .and_then(|channel_id| u64::try_from(channel_id.0).ok()),
            lobby_message_id: lobby
                .message_ids
                .message_id
                .and_then(|message_id| u64::try_from(message_id.0).ok()),
            origin_channel_id: lobby
                .message_ids
                .origin_channel_id
                .and_then(|channel_id| u64::try_from(channel_id.0).ok()),
            thread_id: lobby
                .message_ids
                .thread_id
                .and_then(|thread_id| u64::try_from(thread_id.0).ok()),
        })
    }

    #[must_use]
    pub fn active_draft(&self, guild_id: i64) -> Option<MatchActiveDraft> {
        let handle = self.state.drafts.get_state(Some(guild_id))?;
        let draft = handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(MatchActiveDraft {
            lobby_kind: draft.lobby_kind,
            captain_ids: [draft.captain1_id, draft.captain2_id]
                .into_iter()
                .flatten()
                .collect(),
        })
    }

    pub async fn reserve_new_match_players(
        &self,
        guild_id: i64,
        lobby_kind: LobbyKind,
        player_ids: &BTreeSet<i64>,
        pending: &cama_db::match_runtime::PendingMatchRepository,
    ) -> Result<NewMatchReservation, String> {
        let lobby = self.clone();
        let ids = player_ids.clone();
        let pending = pending.clone();
        offload("reserve new match players", move || {
            if !lobby.reserve_players_blocking(guild_id, lobby_kind, &ids) {
                return Ok(NewMatchReservation::Unavailable);
            }
            // A sibling can commit a pending match and release its reservation
            // while this caller is preparing its roster. Check once we hold it.
            let taken = pending.all_pending_player_ids(guild_id);
            if let Ok(taken) = &taken
                && ids.is_disjoint(taken)
            {
                return Ok(NewMatchReservation::Reserved);
            }
            lobby.release_players(guild_id, lobby_kind, &ids);
            taken
                .map(|taken| {
                    NewMatchReservation::Pending(ids.intersection(&taken).copied().collect())
                })
                .map_err(|error| error.to_string())
        })
        .await?
    }

    // Rehydrate a previously reserved draft pool without applying new-match admission.
    pub async fn reserve_players(
        &self,
        guild_id: i64,
        lobby_kind: LobbyKind,
        player_ids: &BTreeSet<i64>,
    ) -> bool {
        let lobby = self.clone();
        let ids = player_ids.clone();
        tokio::task::spawn_blocking(move || {
            lobby.reserve_players_blocking(guild_id, lobby_kind, &ids)
        })
        .await
        .unwrap_or_else(|error| {
            warn!(%error, guild_id, "lobby reservation task failed");
            false
        })
    }

    fn reserve_players_blocking(
        &self,
        guild_id: i64,
        lobby_kind: LobbyKind,
        player_ids: &BTreeSet<i64>,
    ) -> bool {
        let ids = player_ids.iter().copied().map(AppUserId).collect();
        self.state
            .service
            .reserve_lobby_players(&ids, LobbyScope::new(AppGuildId(guild_id), lobby_kind))
    }

    pub fn release_players(
        &self,
        guild_id: i64,
        lobby_kind: LobbyKind,
        player_ids: &BTreeSet<i64>,
    ) {
        let player_ids = player_ids.iter().copied().map(AppUserId).collect();
        self.state.service.release_lobby_players(
            &player_ids,
            LobbyScope::new(AppGuildId(guild_id), lobby_kind),
        );
    }

    /// Remove only the ten matched players from the sibling queue.
    ///
    /// Callers invoke this while the source reservation is still held. The
    /// sibling display is best effort, matching Python's rule that a durable
    /// match is never unwound by later lobby presentation failure.
    pub async fn evict_from_other_lobby(
        &self,
        guild_id: i64,
        source_kind: LobbyKind,
        matched_player_ids: &BTreeSet<i64>,
    ) -> Result<BTreeSet<i64>, String> {
        let other_kind = match source_kind {
            LobbyKind::Open => LobbyKind::LowSkill,
            LobbyKind::LowSkill => LobbyKind::Open,
        };
        let scope = LobbyScope::new(AppGuildId(guild_id), other_kind);
        let player_ids = matched_player_ids.iter().copied().map(AppUserId).collect();
        let state = Arc::clone(&self.state);
        let removed = blocking("sibling lobby eviction", move || {
            state.service.remove_players_from_lobby(&player_ids, scope)
        })
        .await?;
        if removed.is_empty() {
            return Ok(BTreeSet::new());
        }
        // Evicted players must leave the live ready check too, exactly as the
        // kick and leave paths do; otherwise the generation keeps counting
        // people who are no longer in the lobby.
        self.state.sync_readycheck_with_lobby(scope).await;
        if let Err(error) = self.state.sync_lobby_display(scope).await {
            warn!(%error, ?scope, "sibling lobby display sync after shuffle failed");
        }
        Ok(removed.into_iter().map(|player_id| player_id.0).collect())
    }

    pub async fn unpin_source_message(&self, snapshot: &MatchLobbySnapshot) -> Result<(), String> {
        let (Some(channel_id), Some(message_id)) =
            (snapshot.lobby_channel_id, snapshot.lobby_message_id)
        else {
            return Ok(());
        };
        self.state
            .transport
            .unpin_message(channel_id, message_id)
            .await
    }

    /// Durably clear only the shuffled source generation and notify the shared
    /// registration observer so generation-scoped rally/ready cooldowns reset.
    pub async fn reset_after_shuffle(
        &self,
        guild_id: i64,
        lobby_kind: LobbyKind,
    ) -> Result<bool, String> {
        let scope = LobbyScope::new(AppGuildId(guild_id), lobby_kind);
        let pre_shuffle = self.state.service.get_lobby(scope);
        let shuffled_players: BTreeSet<i64> = pre_shuffle
            .as_ref()
            .map(|lobby| lobby.players.iter().map(|id| id.0).collect())
            .unwrap_or_default();
        let notice_channel = pre_shuffle
            .as_ref()
            .and_then(|lobby| lobby.message_ids.thread_id.or(lobby.message_ids.channel_id))
            .and_then(|id| to_u64(id.0).ok());
        if let Some(lobby) = pre_shuffle
            && let Err(error) = self
                .state
                .close_lobby_display(scope, &lobby.message_ids, "Shuffled")
                .await
        {
            warn!(%error, ?scope, "failed to retire shuffled lobby controls");
        }
        let state = Arc::clone(&self.state);
        let reset = blocking("lobby reset", move || state.service.reset_lobby(scope)).await?;
        if !reset {
            return Ok(false);
        }
        self.state
            .settle_baits_after_shuffle(scope, &shuffled_players, notice_channel)
            .await;
        let shuffled_readycheck = self.state.readychecks.readycheck_generation(scope);
        self.state.readychecks.reset_lobby(scope);
        if let Some(generation) = shuffled_readycheck {
            self.state
                .publish_retired_readycheck(
                    scope,
                    &generation,
                    READYCHECK_SHUFFLED_DESCRIPTION,
                    READYCHECK_SHUFFLED_FOOTER,
                )
                .await;
        }
        let observer = self
            .state
            .join_observer
            .read()
            .map_err(|_| "lobby join observer lock was poisoned".to_owned())?
            .clone();
        if let Some(observer) = observer {
            observer
                .lobby_reset(
                    u64::try_from(guild_id)
                        .map_err(|_| format!("invalid persisted guild snowflake {guild_id}"))?,
                    lobby_kind,
                )
                .await?;
        }
        Ok(true)
    }

    /// Refresh the shared lobby embeds after a first-game pool claim.
    pub async fn refresh_first_game_pool_lobbies(&self, guild_id: i64) -> Result<(), String> {
        FirstGamePoolLobbyDisplay {
            state: Arc::clone(&self.state),
        }
        .refresh_first_game_pool_lobbies(guild_id)
        .await
    }
}

/// Cloneable production surface used by the first-game funding worker. It
/// discovers the current in-memory lobby generations, builds embeds (including
/// the newly funded preview) on the blocking pool, and performs Discord edits
/// without exposing command-runtime internals.
#[derive(Clone)]
struct FirstGamePoolLobbyDisplay {
    state: Arc<LobbyRuntimeState>,
}

#[async_trait]
impl FirstGamePoolDisplayPort for FirstGamePoolLobbyDisplay {
    async fn refresh_first_game_pool_lobbies(&self, guild_id: i64) -> Result<(), String> {
        let guild_id = AppGuildId(guild_id);
        let mut failures = Vec::new();
        for kind in [LobbyKind::Open, LobbyKind::LowSkill] {
            let scope = LobbyScope::new(guild_id, kind);
            let operation_lock = self.state.commands.scope_operation_lock(scope);
            let _guard = operation_lock.lock().await;
            let display_lock = self.state.display_lock(scope);
            let _display_guard = display_lock.lock().await;
            let player_ids = self
                .state
                .service
                .get_lobby(scope)
                .map(|lobby| lobby.players)
                .unwrap_or_default();
            let name_overrides = self
                .state
                .player_name_overrides(guild_id, &player_ids)
                .await;
            let state = Arc::clone(&self.state);
            let prepared = offload("first-game lobby render", move || {
                let Some(lobby) = state.service.get_lobby(scope) else {
                    return Ok(None);
                };
                if lobby.message_ids.channel_id.is_none() || lobby.message_ids.message_id.is_none()
                {
                    return Ok(None);
                }
                let previews = LoadedFirstGamePoolPreviews(
                    state
                        .first_game_previews
                        .load(guild_id, &cama_domain::game_date::get_game_date())?,
                );
                let embed = interaction_embed(state.service.build_lobby_embed_with_name_overrides(
                    &lobby,
                    Some(&previews),
                    Some(&name_overrides),
                ));
                Ok::<_, String>(Some((
                    lobby,
                    DiscordMessage::silent(lobby_display_response(scope, embed)),
                )))
            })
            .await??;
            let Some((lobby, message)) = prepared else {
                continue;
            };
            if let Err(error) = self.state.publish_lobby_display(&lobby, message).await {
                failures.push(format!("{}: {error}", kind.as_str()));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }
}

/// Production surface used by the curfew sweep worker to make a removal
/// actually visible: reconciles the live ready-check generation (roster,
/// stale confirmation reactions, repainted message) against the
/// post-removal lobby, then re-renders the lobby's live Discord embed,
/// matching Python's `_deliver_curfew_kick` -> `_sync_lobby_displays` pair.
/// Mirrors `handle_kick`'s use of `sync_readycheck_with_lobby` — a curfewed
/// player must disappear from an in-flight readycheck the same way a kicked
/// one does, not just from the lobby roster.
#[derive(Clone)]
struct CurfewLobbyDisplay {
    handler: Arc<LobbyInteractionHandler>,
}

#[async_trait]
impl CurfewLobbyDisplayPort for CurfewLobbyDisplay {
    async fn refresh_curfew_lobby(
        &self,
        guild_id: i64,
        lobby_kind: LobbyKind,
    ) -> Result<(), String> {
        let scope = LobbyScope::new(AppGuildId(guild_id), lobby_kind);
        // A curfew removal takes the player out of the lobby, so the live ready
        // check has to drop them too rather than keep counting them.
        self.handler.state.sync_readycheck_with_lobby(scope).await;
        self.handler.state.sync_lobby_display(scope).await
    }

    async fn publish_curfew_leave(
        &self,
        guild_id: i64,
        lobby_kind: LobbyKind,
        discord_id: i64,
    ) -> Result<(), String> {
        let scope = LobbyScope::new(AppGuildId(guild_id), lobby_kind);
        let player_id = AppUserId(discord_id);
        // Curfew removals use the same silent announcement as ordinary leaves;
        // only the private notification explains the reason.
        self.handler
            .best_effort_leave_publication(scope, player_id, None)
            .await;
        Ok(())
    }
}

#[derive(Clone)]
struct ReadycheckSweep {
    handler: Arc<LobbyInteractionHandler>,
}

#[async_trait]
impl ReadycheckSweepPort for ReadycheckSweep {
    async fn sweep_due_readychecks(&self) -> usize {
        self.handler.sweep_due_readychecks(unix_now_precise()).await
    }
}

#[derive(Clone)]
struct LobbyDailyReset {
    handler: Arc<LobbyInteractionHandler>,
}

#[async_trait]
impl LobbyDailyResetPort for LobbyDailyReset {
    async fn reset_left_over_lobbies(&self) -> usize {
        self.handler
            .reset_left_over_lobbies(chrono::Utc::now())
            .await
    }
}

impl LobbyRegistrationProvider {
    pub fn new(
        database_path: impl AsRef<Path>,
        config: LobbyRuntimeConfig,
        drafts: Arc<DraftStateManager>,
        transport: Arc<dyn DiscordTransport>,
    ) -> Result<Self, LobbyProviderBuildError> {
        let database_path = database_path.as_ref();
        if config.ready_threshold == 0 || config.max_players == 0 {
            return Err(LobbyProviderBuildError::InvalidConfig("lobby sizes"));
        }
        let players = SqliteLobbyPlayers::new(database_path);
        let pending_matches = SqlitePendingMatches::new(database_path);
        let persistence = Arc::new(SqliteLobbyPersistence::new(database_path));
        let service = LobbyService::new(
            players.clone(),
            Some(pending_matches.clone()),
            SystemLobbyClock,
            config.ready_threshold,
            config.max_players,
        )
        .with_moderation(Arc::new(SqliteLobbyModeration::new(database_path)))
        .with_persistence(persistence.clone())
        .map_err(|error| LobbyProviderBuildError::Persistence(error.to_string()))?;
        let service = Arc::new(service);
        let commands = Arc::new(LobbyCommandRuntime::new(Arc::clone(&service)));
        let readychecks = ReadycheckService::new();
        for lobby in service.open_lobbies() {
            readychecks.put_lobby(lobby.scope, lobby.players, lobby.message_ids.thread_id);
        }
        let first_game_previews = RuntimeFirstGamePoolPreviews {
            repository: DotaBetSeedRepository::new(database_path),
            daily_amount: config.first_game_pool_daily_amount,
        };
        let player_names: Arc<dyn GuildPlayerNameResolver> =
            Arc::new(DiscordGuildPlayerNameResolver::new(Arc::clone(&transport)));
        let player_context = Arc::new(ProductionPlayerContext::new(database_path, player_names));
        let state = Arc::new(LobbyRuntimeState {
            players,
            pending_matches,
            service,
            readycheck_persistence: persistence,
            spectators: cama_db::dota_spectator_repository::DotaSpectatorRepository::new(
                database_path,
            ),
            spectator_matches: cama_db::match_runtime::PendingMatchRepository::new(database_path),
            commands,
            readychecks,
            drafts,
            transport,
            config,
            first_game_previews,
            moderation: ModerationRepository::new(database_path),
            curfew: CurfewService::new(CurfewRepository::new(database_path)),
            join_observer: RwLock::new(None),
            push_notifications: RwLock::new(None),
            membership_rate_limiter: StdMutex::new(RateLimiter::new()),
            bait_rate_limiter: StdMutex::new(RateLimiter::new()),
            bait_initial_players: StdMutex::default(),
            baits: LobbyBaitRepository::new(database_path),
            bait_generator: RwLock::new(Arc::new(LobbyBaitGenerator::new(None))),
            player_context,
            bait_moderation: bait::bait_moderation(database_path),
            display_locks: StdMutex::default(),
        });
        Ok(Self {
            handler: Arc::new(LobbyInteractionHandler {
                state: Arc::clone(&state),
            }),
            gateway_observer: Arc::new(LobbyGatewayObserver {
                state: Arc::clone(&state),
            }),
            reaction_observer: Arc::new(LobbyRawReactionObserver { state }),
        })
    }

    #[must_use]
    pub fn gateway_observer(&self) -> Arc<dyn GatewayEventObserver> {
        self.gateway_observer.clone()
    }

    #[must_use]
    pub fn raw_reaction_observer(&self) -> Arc<dyn RawReactionObserver> {
        self.reaction_observer.clone()
    }

    #[must_use]
    pub fn first_game_pool_display(&self) -> Arc<dyn FirstGamePoolDisplayPort> {
        Arc::new(FirstGamePoolLobbyDisplay {
            state: Arc::clone(&self.handler.state),
        })
    }

    /// Share the live lobby state and operation locks with `/shuffle`.
    #[must_use]
    pub fn match_lobby_port(&self) -> MatchLobbyPort {
        MatchLobbyPort {
            state: Arc::clone(&self.handler.state),
        }
    }

    /// Share the live in-memory lobby service with the curfew sweep worker,
    /// so it can read current membership and remove players in real time.
    #[must_use]
    pub fn live_lobby_service(&self) -> Arc<LiveLobbyService> {
        Arc::clone(&self.handler.state.service)
    }

    /// Share the SQLite-backed curfew service with the curfew sweep worker.
    #[must_use]
    pub fn curfew_service(&self) -> CurfewService {
        self.handler.state.curfew.clone()
    }

    /// Let the curfew sweep worker refresh a lobby's Discord embed after
    /// removing members from it.
    #[must_use]
    pub fn curfew_lobby_display(&self) -> Arc<dyn CurfewLobbyDisplayPort> {
        Arc::new(CurfewLobbyDisplay {
            handler: Arc::clone(&self.handler),
        })
    }

    /// Let the ready-check sweep worker remove players who never confirmed.
    #[must_use]
    pub fn readycheck_sweep(&self) -> Arc<dyn ReadycheckSweepPort> {
        Arc::new(ReadycheckSweep {
            handler: Arc::clone(&self.handler),
        })
    }

    /// Let the daily reset worker close lobbies left over from the night.
    #[must_use]
    pub fn lobby_daily_reset(&self) -> Arc<dyn LobbyDailyResetPort> {
        Arc::new(LobbyDailyReset {
            handler: Arc::clone(&self.handler),
        })
    }

    /// Share the production lobby service, operation locks, persistence, and
    /// Discord display transport with `/admin` maintenance commands.
    #[must_use]
    pub fn admin_control(&self) -> Arc<dyn AdminLobbyControl> {
        Arc::new(LobbyAdminControl {
            state: Arc::clone(&self.handler.state),
        })
    }

    /// Attach the registration extension's lobby-notification side effects.
    /// Calling this after provider construction also affects recovered lobbies
    /// and button joins because every path shares the same runtime state.
    pub fn set_join_observer(&self, observer: Arc<dyn LobbyJoinObserver>) -> Result<(), String> {
        *self
            .handler
            .state
            .join_observer
            .write()
            .map_err(|_| "lobby join observer lock was poisoned".to_owned())? = Some(observer);
        Ok(())
    }

    /// Attach push-notification delivery for readycheck launches. Calling
    /// this after provider construction also affects every subsequent
    /// `/readycheck` because the interaction handler shares the same runtime
    /// state.
    pub fn attach_push_notification_hooks(
        &self,
        hooks: PushNotificationHooks,
    ) -> Result<(), String> {
        *self
            .handler
            .state
            .push_notifications
            .write()
            .map_err(|_| "lobby push notification hook lock was poisoned".to_owned())? =
            Some(hooks);
        Ok(())
    }

    /// Attach the configured LLM service for `/bait` call-to-action generation.
    pub fn attach_bait_ai(&self, ai: Option<Arc<AIService>>) -> Result<(), String> {
        *self
            .handler
            .state
            .bait_generator
            .write()
            .map_err(|_| "lobby bait generator lock was poisoned".to_owned())? =
            Arc::new(LobbyBaitGenerator::new(ai));
        Ok(())
    }
}

impl RegistrationProvider for LobbyRegistrationProvider {
    fn register(&self, registry: &mut RegistryBuilder) -> Result<(), RegistrationError> {
        let lobby_option = || lobby_choice_option("Lobby to create, join, reset, or check");
        registry.command(CommandSpec {
            name: "lobby".to_owned(),
            description: "Create or view a matchmaking lobby".to_owned(),
            options: vec![lobby_option()],
            handler: self.handler.clone(),
        })?;
        let player = CommandOptionSpec::new(
            "player",
            "The player to kick from every lobby they are in",
            CommandOptionKind::User,
        )
        .required(true);
        let reason = CommandOptionSpec::new(
            "reason",
            "Optional reason shown privately to the player and admins",
            CommandOptionKind::String,
        )
        .length(3, 300);
        registry.command(CommandSpec {
            name: "kick".to_owned(),
            description: "Kick a player from every lobby they're in (Admin or lobby creator only)"
                .to_owned(),
            options: vec![player, reason],
            handler: self.handler.clone(),
        })?;
        registry.command(CommandSpec {
            name: "join".to_owned(),
            description: "Join a matchmaking lobby".to_owned(),
            options: vec![lobby_option()],
            handler: self.handler.clone(),
        })?;
        registry.command(CommandSpec {
            name: "leave".to_owned(),
            description: "Leave every matchmaking lobby you are queued in".to_owned(),
            options: Vec::new(),
            handler: self.handler.clone(),
        })?;
        registry.command(CommandSpec {
            name: "resetlobby".to_owned(),
            description: "Reset the current lobby (Admin or lobby creator only)".to_owned(),
            options: vec![lobby_option()],
            handler: self.handler.clone(),
        })?;
        registry.command(CommandSpec {
            name: "readycheck".to_owned(),
            description: "Check lobby players' online status and ping those who are away"
                .to_owned(),
            options: vec![lobby_option()],
            handler: self.handler.clone(),
        })?;
        registry.command(bait::bait_command_spec(self.handler.clone()))?;
        // The Join/Leave buttons on every lobby message. Same handler, same
        // join and leave paths as the slash commands.
        registry.component(ComponentRoute {
            custom_id_prefix: LOBBY_BUTTON_PREFIX.to_owned(),
            handler: self.handler.clone(),
        })?;
        registry.component(ComponentRoute {
            custom_id_prefix: bait::LOBBY_BAIT_BUTTON_PREFIX.to_owned(),
            handler: self.handler.clone(),
        })
    }
}

struct LobbyInteractionHandler {
    state: Arc<LobbyRuntimeState>,
}

#[derive(Clone)]
struct CommandContext {
    name: String,
    user_id: AppUserId,
    user_display_name: String,
    guild_id: Option<AppGuildId>,
    channel_id: Option<AppChannelId>,
    member_permissions: Option<u64>,
    options: Vec<InteractionOption>,
}

impl TryFrom<InteractionRequest> for CommandContext {
    type Error = InteractionHandlerError;

    fn try_from(request: InteractionRequest) -> Result<Self, Self::Error> {
        let InteractionRequest::Command {
            name,
            user_id,
            user_display_name,
            guild_id,
            channel_id,
            member_permissions,
            options,
            ..
        } = request
        else {
            return Err("lobby handler received a component interaction".into());
        };
        Ok(Self {
            name,
            user_id: AppUserId(i64::try_from(user_id).map_err(|_| {
                InteractionHandlerError::Transformer {
                    value: user_id.to_string(),
                }
            })?),
            user_display_name,
            guild_id: guild_id
                .map(|guild_id| i64::try_from(guild_id).map(AppGuildId))
                .transpose()
                .map_err(|_| InteractionHandlerError::Transformer {
                    value: "guild id".to_owned(),
                })?,
            channel_id: channel_id
                .map(|channel_id| i64::try_from(channel_id).map(AppChannelId))
                .transpose()
                .map_err(|_| InteractionHandlerError::Transformer {
                    value: "channel id".to_owned(),
                })?,
            member_permissions,
            options,
        })
    }
}

#[async_trait]
impl InteractionHandler for LobbyInteractionHandler {
    async fn handle(
        &self,
        request: InteractionRequest,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        if let InteractionRequest::Component {
            custom_id,
            guild_id,
            user_id,
            user_display_name,
            ..
        } = request
        {
            if custom_id.starts_with(bait::LOBBY_BAIT_BUTTON_PREFIX) {
                return self
                    .handle_bait_button(
                        &custom_id,
                        guild_id,
                        user_id,
                        &user_display_name,
                        responder,
                    )
                    .await;
            }
            return self
                .handle_lobby_button(&custom_id, guild_id, user_id, &user_display_name, responder)
                .await;
        }
        let command = CommandContext::try_from(request)?;
        match command.name.as_str() {
            "lobby" => self.handle_lobby(command, responder).await,
            "kick" => self.handle_kick(command, responder).await,
            "join" => self.handle_join(command, responder).await,
            "leave" => self.handle_leave(command, responder).await,
            "resetlobby" => self.handle_reset(command, responder).await,
            "readycheck" => self.handle_readycheck(command, responder).await,
            "bait" => self.handle_bait(command, responder).await,
            name => Err(format!("unexpected lobby command {name}").into()),
        }
    }
}

impl LobbyInteractionHandler {
    async fn handle_readycheck(
        &self,
        command: CommandContext,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        responder.defer(false).await?;
        let Some((guild_id, channel_id)) = guild_channel(&command) else {
            return followup_ephemeral(&responder, "This command can only be used in a server.")
                .await;
        };
        let kind = match self.state.commands.select_readycheck_lobby(
            command.user_id,
            guild_id,
            selected_lobby(&command.options)?,
        ) {
            Ok(kind) => kind,
            Err(cama_app::lobby_runtime::LobbySelectionError::Ambiguous) => {
                return followup_ephemeral(&responder, AMBIGUOUS_LOBBY_MESSAGE).await;
            }
            Err(cama_app::lobby_runtime::LobbySelectionError::NoLobby { message }) => {
                return followup_ephemeral(&responder, &message).await;
            }
        };
        match self
            .run_readycheck(
                LobbyScope::new(guild_id, kind),
                command.user_id,
                channel_id,
                true,
                false,
            )
            .await
        {
            Ok(result) => {
                if !result.mention_ids.is_empty() && channel_id != result.readycheck_channel_id {
                    let mention_ids = result
                        .mention_ids
                        .iter()
                        .filter_map(|player_id| u64::try_from(player_id.0).ok())
                        .collect::<Vec<_>>();
                    let tags = mention_ids
                        .iter()
                        .map(|user_id| format!("<@{user_id}>"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    return followup(
                        &responder,
                        InteractionResponse::message(format!(
                            "⚔️ **{} ready check!** {tags}\n[React in the lobby thread]({})",
                            kind.label(),
                            result.jump_url
                        ))
                        .with_user_mentions(mention_ids),
                    )
                    .await;
                }
                let verb = if result.is_refresh {
                    "refreshed"
                } else {
                    "posted"
                };
                let content = format!(
                    "✅ {} ready check {verb}! [View]({})",
                    kind.label(),
                    result.jump_url
                );
                followup_ephemeral(&responder, &content).await
            }
            Err(ReadycheckRunError::Policy(failure)) => {
                followup_ephemeral(&responder, &readycheck_failure_message(failure)).await
            }
            Err(ReadycheckRunError::Transport(message)) => Err(message.into()),
        }
    }

    async fn run_readycheck(
        &self,
        scope: LobbyScope,
        invoker_id: AppUserId,
        invocation_channel_id: AppChannelId,
        confirm_invoker: bool,
        mirror_invocation: bool,
    ) -> Result<ReadycheckRunResult, ReadycheckRunError> {
        let operation_lock = self.state.commands.scope_operation_lock(scope);
        let _guard = operation_lock.lock().await;
        self.state
            .publish_pending_readycheck_pruned_notices_for_scope(scope)
            .await
            .map_err(ReadycheckRunError::Transport)?;
        self.state.sync_ready_lobby(scope);
        let lobby = self
            .state
            .service
            .get_lobby(scope)
            .ok_or(ReadycheckRunError::Policy(
                ReadycheckCommandFailure::NoLobby,
            ))?;
        let (player_data, mentionable) = self.state.classify_readycheck_players(&lobby).await;
        let existing_generation = self.state.readychecks.readycheck_generation(scope);
        let message_available = match existing_generation {
            Some(generation) => self
                .state
                .transport
                .fetch_message(
                    to_u64(generation.channel_id.0).map_err(ReadycheckRunError::Transport)?,
                    to_u64(generation.message_id.0).map_err(ReadycheckRunError::Transport)?,
                )
                .await
                .unwrap_or_else(|error| {
                    warn!(%error, ?scope, "readycheck predecessor availability unknown");
                    None
                })
                .is_some(),
            None => false,
        };
        let plan = self
            .state
            .readychecks
            .prepare_command(
                ReadycheckCommandRequest {
                    scope,
                    invoker_id,
                    confirm_invoker,
                    message_available,
                    minimum_players: self.state.config.min_readycheck_players,
                    now: unix_now_precise(),
                },
                player_data.clone(),
            )
            .map_err(ReadycheckRunError::Policy)?;
        let result = self
            .execute_readycheck_plan(
                scope,
                plan,
                player_data,
                mentionable,
                invocation_channel_id,
                mirror_invocation,
            )
            .await?;
        self.state
            .notify_readycheck_launched(scope, &result.mention_ids);
        Ok(result)
    }

    /// Deliver halfway reminders and sweep expired checks in every open lobby.
    async fn sweep_due_readychecks(&self, now: f64) -> usize {
        let started = std::time::Instant::now();
        let mut removed = 0;
        for lobby in self.state.service.open_lobbies() {
            match self
                .sweep_due_readycheck(lobby.scope, now + started.elapsed().as_secs_f64())
                .await
            {
                Ok(count) => removed += count,
                Err(error) => {
                    warn!(%error, scope = ?lobby.scope, "ready-check sweep failed; will retry");
                }
            }
        }
        removed
    }

    /// Remove the players who never confirmed a ready check whose deadline
    /// has passed, then retire that ready check. Removal and its public
    /// notice commit together, and the ready check is only retired
    /// afterwards, so a failure here is retried on the next wake. Players
    /// reserved by an in-flight shuffle or draft stay.
    async fn sweep_due_readycheck(&self, scope: LobbyScope, now: f64) -> Result<usize, String> {
        let started = std::time::Instant::now();
        let operation_lock = self.state.commands.scope_operation_lock(scope);
        let _guard = operation_lock.lock().await;
        self.state.sync_ready_lobby(scope);
        let current_time = || now + started.elapsed().as_secs_f64();
        if let Some(reminder) = self.state.readychecks.due_reminder(scope, current_time()) {
            let guild_id = to_u64(scope.guild_id.0)?;
            let mut members = BTreeSet::new();
            for player in reminder.unconfirmed {
                let user_id = to_u64(player.0)?;
                match self.state.transport.guild_member(guild_id, user_id).await {
                    Ok(Some(_)) => {
                        members.insert(player);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        warn!(
                            %error,
                            guild_id,
                            user_id,
                            "ready-check reminder member lookup failed; skipping player"
                        );
                    }
                }
            }
            // Reactions can arrive while Discord resolves members. Check the live roster and
            // deadline again before sending, then consume this reminder only on success.
            if let Some(current) = self.state.readychecks.due_reminder(scope, current_time()) {
                let users: BTreeSet<u64> = current
                    .unconfirmed
                    .intersection(&members)
                    .map(|player| to_u64(player.0))
                    .collect::<Result<_, _>>()?;
                if !users.is_empty() {
                    let jump_url =
                        discord_jump_url(scope.guild_id, current.channel_id, current.message_id)?;
                    let heading = format!("{} ready check reminder", scope.kind.label());
                    // Refreshes reuse the Discord message, but each has its own reminder.
                    let delivery_key = format!(
                        "readycheck-reminder:{}:{}",
                        current.message_id.0, current.deadline_unix_seconds
                    );
                    self.state
                        .transport
                        .send_message_with_delivery_key(
                            to_u64(current.channel_id.0)?,
                            &delivery_key,
                            readycheck_ping_message(&heading, users, Some(&jump_url)),
                        )
                        .await?;
                }
                self.state
                    .readychecks
                    .mark_reminder_sent(scope, current.message_id);
            }
        }
        let Some(sweep) = self.state.readychecks.due_sweep(scope, current_time()) else {
            return Ok(0);
        };
        let removed = if sweep.unconfirmed.is_empty() {
            BTreeSet::new()
        } else {
            let state = Arc::clone(&self.state);
            let unconfirmed = sweep.unconfirmed.clone();
            blocking("sweep due readycheck", move || {
                state
                    .service
                    .remove_players_from_lobby_with_readycheck_notice(
                        &unconfirmed,
                        scope,
                        sweep.channel_id,
                    )
            })
            .await?
        };
        if let Some(generation) = self
            .state
            .readychecks
            .complete_sweep(scope, sweep.message_id)
        {
            self.state
                .publish_retired_readycheck(
                    scope,
                    &generation,
                    READYCHECK_EXPIRED_DESCRIPTION,
                    READYCHECK_EXPIRED_FOOTER,
                )
                .await;
        }
        if removed.is_empty() {
            return Ok(0);
        }
        if let Err(error) = self
            .state
            .publish_pending_readycheck_pruned_notices_for_scope(scope)
            .await
        {
            warn!(%error, ?scope, "ready-check sweep notice failed; retained for retry");
        }
        self.state.sync_ready_lobby(scope);
        if let Err(error) = self.state.sync_lobby_display(scope).await {
            warn!(%error, ?scope, "failed to refresh lobby display after ready-check sweep");
        }
        Ok(removed.len())
    }

    /// Publish the ready check and ping whoever still has to confirm.
    ///
    /// Every later `/readycheck` for the lobby fails with `PublicationInFlight`
    /// while a permit is held, so any error while posting gives it back.
    async fn execute_readycheck_plan(
        &self,
        scope: LobbyScope,
        plan: ReadycheckCommandPlan,
        player_data: BTreeMap<AppUserId, ReadycheckPlayerData>,
        mentionable: BTreeSet<AppUserId>,
        invocation_channel_id: AppChannelId,
        mirror_invocation: bool,
    ) -> Result<ReadycheckRunResult, ReadycheckRunError> {
        let mention_ids = plan
            .mention_ids
            .intersection(&mentionable)
            .copied()
            .collect::<BTreeSet<_>>();
        let (posted, is_refresh) = match plan.publication {
            ReadycheckPublication::Refresh {
                departed_confirmations,
            } => (
                self.refresh_readycheck(scope, departed_confirmations)
                    .await?,
                true,
            ),
            ReadycheckPublication::Post {
                permit,
                thread_id,
                stale_message,
            } => {
                let posted = self
                    .post_readycheck(
                        scope,
                        permit.clone(),
                        thread_id,
                        stale_message,
                        player_data,
                        &plan.mention_ids,
                    )
                    .await;
                if posted.is_err() {
                    self.state.readychecks.abort_publication(&permit);
                }
                (posted?, false)
            }
        };
        self.publish_readycheck_ping(scope.kind, posted.channel_id, &mention_ids, None)
            .await?;
        if mirror_invocation && invocation_channel_id != posted.channel_id {
            self.publish_readycheck_ping(
                scope.kind,
                invocation_channel_id,
                &mention_ids,
                Some(&posted.jump_url),
            )
            .await?;
        }
        self.state
            .notify_readycheck_completion(scope, posted.message_id)
            .await;
        Ok(ReadycheckRunResult {
            jump_url: posted.jump_url,
            is_refresh,
            mention_ids,
            readycheck_channel_id: posted.channel_id,
        })
    }

    /// Repaint the current ready check in place.
    async fn refresh_readycheck(
        &self,
        scope: LobbyScope,
        departed_confirmations: BTreeSet<AppUserId>,
    ) -> Result<PostedReadycheck, ReadycheckRunError> {
        let generation = self
            .state
            .readychecks
            .readycheck_generation(scope)
            .ok_or_else(|| {
                ReadycheckRunError::Transport("readycheck generation disappeared".to_owned())
            })?;
        let channel_id = to_u64(generation.channel_id.0).map_err(ReadycheckRunError::Transport)?;
        let message_id = to_u64(generation.message_id.0).map_err(ReadycheckRunError::Transport)?;
        for player_id in departed_confirmations {
            let _ = self
                .state
                .transport
                .remove_reaction(
                    channel_id,
                    message_id,
                    &DiscordEmoji::unicode(READY_EMOJI),
                    to_u64(player_id.0).map_err(ReadycheckRunError::Transport)?,
                )
                .await;
        }
        let embed = readycheck_embed(
            scope.kind,
            &generation.player_data,
            &generation.reacted,
            self.state.config.ready_threshold,
        );
        self.state
            .transport
            .edit_message(
                channel_id,
                message_id,
                DiscordMessage::silent(InteractionResponse::message("").embed(embed))
                    .preserving_content(),
            )
            .await
            .map_err(ReadycheckRunError::Transport)?;
        Ok(PostedReadycheck {
            jump_url: discord_jump_url(
                scope.guild_id,
                generation.channel_id,
                generation.message_id,
            )
            .map_err(ReadycheckRunError::Transport)?,
            channel_id: generation.channel_id,
            message_id: generation.message_id,
        })
    }

    /// Post a new ready check in the lobby thread, replacing an outdated one.
    async fn post_readycheck(
        &self,
        scope: LobbyScope,
        permit: ReadycheckPermit,
        thread_id: AppChannelId,
        stale_message: Option<(AppChannelId, AppMessageId)>,
        player_data: BTreeMap<AppUserId, ReadycheckPlayerData>,
        mention_ids: &BTreeSet<AppUserId>,
    ) -> Result<PostedReadycheck, ReadycheckRunError> {
        if let Some((channel_id, message_id)) = stale_message {
            let _ = self
                .state
                .transport
                .delete_message(
                    to_u64(channel_id.0).map_err(ReadycheckRunError::Transport)?,
                    to_u64(message_id.0).map_err(ReadycheckRunError::Transport)?,
                )
                .await;
        }
        let confirmed = player_data
            .keys()
            .copied()
            .filter(|player_id| !mention_ids.contains(player_id))
            .collect();
        let embed = readycheck_embed(
            scope.kind,
            &player_data,
            &confirmed,
            self.state.config.ready_threshold,
        );
        let receipt = self
            .state
            .transport
            .send_message(
                to_u64(thread_id.0).map_err(ReadycheckRunError::Transport)?,
                DiscordMessage::silent(InteractionResponse::message("").embed(embed)),
            )
            .await
            .map_err(ReadycheckRunError::Transport)?;
        let message_id = AppMessageId(i64::try_from(receipt.message_id).map_err(|_| {
            ReadycheckRunError::Transport("readycheck message id overflow".to_owned())
        })?);
        let channel_id = AppChannelId(i64::try_from(receipt.channel_id).map_err(|_| {
            ReadycheckRunError::Transport("readycheck channel id overflow".to_owned())
        })?);
        if self.state.readychecks.commit_publication(
            permit,
            message_id,
            channel_id,
            player_data,
            unix_now_precise(),
        ) != CommitPublicationResult::Applied
        {
            let _ = self
                .state
                .transport
                .delete_message(receipt.channel_id, receipt.message_id)
                .await;
            return Err(ReadycheckRunError::Transport(
                "readycheck publication was superseded".to_owned(),
            ));
        }
        let _ = self
            .state
            .transport
            .add_reaction(
                receipt.channel_id,
                receipt.message_id,
                &DiscordEmoji::unicode(READY_EMOJI),
            )
            .await;
        Ok(PostedReadycheck {
            jump_url: receipt.jump_url,
            channel_id,
            message_id,
        })
    }

    async fn publish_readycheck_ping(
        &self,
        kind: LobbyKind,
        channel_id: AppChannelId,
        mention_ids: &BTreeSet<AppUserId>,
        jump_url: Option<&str>,
    ) -> Result<(), ReadycheckRunError> {
        let users = mention_ids
            .iter()
            .filter_map(|player_id| u64::try_from(player_id.0).ok())
            .collect::<BTreeSet<_>>();
        if users.is_empty() {
            return Ok(());
        }
        let heading = format!("{} ready check!", kind.label());
        self.state
            .transport
            .send_message(
                to_u64(channel_id.0).map_err(ReadycheckRunError::Transport)?,
                readycheck_ping_message(&heading, users, jump_url),
            )
            .await
            .map(|_| ())
            .map_err(ReadycheckRunError::Transport)
    }

    async fn handle_kick(
        &self,
        command: CommandContext,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        responder.defer(true).await?;
        let Some((guild_id, _channel_id)) = guild_channel(&command) else {
            return followup_ephemeral(&responder, "This command can only be used in a server.")
                .await;
        };
        let Some((target_id, target_display_name)) = selected_user(&command.options, "player")?
        else {
            return Err(InteractionHandlerError::Transformer {
                value: "missing player".to_owned(),
            });
        };
        let memberships = self
            .state
            .service
            .get_lobby_kinds_for_player(target_id, guild_id);
        let target_name = escape_discord_text(
            &self
                .state
                .render_player_name(guild_id, target_id, Some(&target_display_name))
                .await,
        );
        if memberships.is_empty() {
            return followup_ephemeral(&responder, &format!("⚠️ {target_name} is not in a lobby."))
                .await;
        }
        let is_admin = self.is_admin(&command);
        let kickable = memberships
            .into_iter()
            .filter(|kind| {
                if is_admin {
                    return true;
                }
                self.state
                    .service
                    .get_lobby(LobbyScope::new(guild_id, *kind))
                    .is_some_and(|lobby| {
                        lobby.created_by == Some(command.user_id)
                            && lobby.players.contains(&command.user_id)
                    })
            })
            .collect::<Vec<_>>();
        if kickable.is_empty() {
            return followup_ephemeral(
                &responder,
                "❌ Permission denied. Admin or lobby creator only.",
            )
            .await;
        }
        if target_id == command.user_id {
            return followup_ephemeral(
                &responder,
                "❌ You can't kick yourself. Use the Leave button in the lobby thread.",
            )
            .await;
        }
        let actor_name = escape_discord_text(
            &self
                .state
                .render_player_name(guild_id, command.user_id, Some(&command.user_display_name))
                .await,
        );
        let mut kicked = Vec::new();
        for kind in kickable {
            let scope = LobbyScope::new(guild_id, kind);
            let operation_lock = self.state.commands.scope_operation_lock(scope);
            let _guard = operation_lock.lock().await;
            let state = Arc::clone(&self.state);
            let removed = blocking("handle kick", move || {
                state.service.leave_lobby(target_id, scope)
            })
            .await?;
            if !removed {
                continue;
            }
            kicked.push(kind);
            self.state.sync_readycheck_with_lobby(scope).await;
            if let Err(error) = self.state.sync_lobby_display(scope).await {
                warn!(%error, ?scope, "lobby display sync after kick failed");
            }
            if let Some(thread_id) = self
                .state
                .service
                .get_lobby(scope)
                .and_then(|lobby| lobby.message_ids.thread_id)
                .and_then(|thread_id| to_u64(thread_id.0).ok())
            {
                let _ = self
                    .state
                    .transport
                    .send_message(
                        thread_id,
                        DiscordMessage::silent(InteractionResponse::message(format!(
                            "👢 **{target_name}** was kicked by {}.",
                            actor_name
                        ))),
                    )
                    .await;
            }
        }
        if kicked.is_empty() {
            return followup_ephemeral(&responder, &format!("❌ Failed to kick {target_name}."))
                .await;
        }
        let reason = selected_string(&command.options, "reason").map(str::to_owned);
        let mut dm = format!(
            "You were kicked from {} by {actor_name}.",
            format_lobby_labels(&kicked)
        );
        if let Some(reason) = reason.as_deref() {
            dm.push_str(&format!("\nReason: {reason}"));
        }
        if let Err(error) = self
            .state
            .transport
            .send_direct_message(
                to_u64(target_id.0)?,
                DiscordMessage::silent(InteractionResponse::message(dm)),
            )
            .await
        {
            debug!(%error, target_id = target_id.0, "failed to DM kicked lobby player");
        }
        let followup = followup_ephemeral(
            &responder,
            &format!(
                "✅ Kicked {target_name} from {}.",
                format_lobby_labels(&kicked)
            ),
        )
        .await;
        for kind in &kicked {
            let moderation = self.state.moderation.clone();
            let audit_reason = reason.clone();
            let target_id = target_id.0;
            let guild_id = guild_id.0;
            let actor_id = command.user_id.0;
            let lobby_kind = *kind;
            let source = if is_admin {
                ModerationSource::Admin
            } else {
                ModerationSource::Creator
            };
            match tokio::task::spawn_blocking(move || {
                ModerationService::new(moderation).record_kick(RecordKick {
                    discord_id: target_id,
                    guild_id: Some(guild_id),
                    actor_id,
                    lobby_kind,
                    reason: audit_reason.as_deref(),
                    source,
                    now: unix_now_precise() as i64,
                })
            })
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => warn!(?error, "failed to audit lobby kick"),
                Err(error) => warn!(%error, "lobby kick audit task failed"),
            }
        }
        followup
    }

    async fn handle_reset(
        &self,
        command: CommandContext,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        responder.defer(true).await?;
        let Some((guild_id, channel_id)) = guild_channel(&command) else {
            return followup_ephemeral(&responder, "This command can only be used in a server.")
                .await;
        };
        let request = ResetLobbyRequest {
            guild_id,
            user_id: command.user_id,
            is_admin: self.is_admin(&command),
            explicit_kind: selected_lobby(&command.options)?,
            interaction_channel_id: channel_id,
        };
        let transport = InteractionLobbyTransport {
            state: Arc::clone(&self.state),
            responder: Some(responder),
        };
        self.reset_lobby(&request, &transport).await;
        Ok(())
    }

    /// Close every open lobby whose members all queued before the last daily
    /// reset. A lobby that cannot be reset yet (pending match, draft, shuffle
    /// in progress) is retried on the next wake.
    async fn reset_left_over_lobbies(&self, now: chrono::DateTime<chrono::Utc>) -> usize {
        let transport = InteractionLobbyTransport {
            state: Arc::clone(&self.state),
            responder: None,
        };
        let mut closed = 0;
        for lobby in self.state.service.open_lobbies() {
            if !is_left_over_from_last_night(&lobby, now) {
                continue;
            }
            let request = ResetLobbyRequest {
                guild_id: lobby.scope.guild_id,
                user_id: AppUserId(0),
                is_admin: true,
                explicit_kind: Some(lobby.scope.kind),
                interaction_channel_id: lobby.message_ids.channel_id.unwrap_or(AppChannelId(0)),
            };
            match self.reset_lobby(&request, &transport).await {
                ResetLobbyOutcome::Reset {
                    publication_failures,
                    ..
                } => {
                    closed += 1;
                    if !publication_failures.is_empty() {
                        warn!(?publication_failures, "daily lobby reset cleanup failed");
                    }
                }
                ResetLobbyOutcome::Refused { reason, .. } => {
                    debug!(?reason, scope = ?lobby.scope, "daily lobby reset postponed");
                }
            }
        }
        closed
    }

    async fn reset_lobby(
        &self,
        request: &ResetLobbyRequest,
        transport: &InteractionLobbyTransport,
    ) -> ResetLobbyOutcome {
        let outcome = self
            .state
            .commands
            .reset_lobby(
                request,
                &self.state.pending_matches,
                self.state.drafts.as_ref(),
                transport,
            )
            .await;
        if let ResetLobbyOutcome::Reset { scope, .. } = outcome {
            self.state.readychecks.reset_lobby(scope);
            self.state.refund_baits_after_reset(scope, None).await;
            let observer = self
                .state
                .join_observer
                .read()
                .ok()
                .and_then(|observer| observer.clone());
            if let Some(observer) = observer {
                match u64::try_from(scope.guild_id.0) {
                    Ok(guild_id) => {
                        if let Err(error) = observer.lobby_reset(guild_id, scope.kind).await {
                            warn!(%error, guild_id, ?scope, "lobby reset observer failed");
                        }
                    }
                    Err(_) => warn!(?scope, "lobby reset observer has invalid guild id"),
                }
            }
        }
        outcome
    }

    fn is_admin(&self, command: &CommandContext) -> bool {
        self.state
            .config
            .admin_user_ids
            .contains(&u64::try_from(command.user_id.0).unwrap_or_default())
            || manages_guild(command.member_permissions)
    }

    async fn handle_lobby(
        &self,
        command: CommandContext,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        // Two procedures back to back: create the lobby, whose message and
        // thread are the public announcement, then seat the caller exactly
        // like `/join`. Everything the command itself says is private, so a
        // curfew or suspension refusal never reaches the channel.
        responder.defer(true).await?;
        let Some((guild_id, channel_id)) = guild_channel(&command) else {
            return followup_ephemeral(&responder, "This command can only be used in a server.")
                .await;
        };
        let Some(player) = self
            .require_registered_player(command.user_id, guild_id, &responder)
            .await?
        else {
            return Ok(());
        };
        let joiner = LobbyJoiner {
            id: command.user_id,
            player: &player,
            display_name: &command.user_display_name,
        };
        let kind = selected_lobby(&command.options)?.unwrap_or_default();
        let scope = LobbyScope::new(guild_id, kind);
        let operation_lock = self.state.commands.scope_operation_lock(scope);
        let _guard = operation_lock.lock().await;
        // Opening a lobby is participation too, so curfew blocks it. Viewing
        // one that already exists stays allowed, matching the get-or-create
        // contract that keeps existing lobbies visible to suspended users; the
        // join itself is refused downstream either way. The operation lock is
        // already held, so no concurrent creator can slip in between.
        let lobby_was_missing = self.state.service.get_lobby(scope).is_none();
        if lobby_was_missing
            && let Some(window_description) =
                self.active_curfew_window(scope, command.user_id).await?
        {
            return followup_ephemeral(
                &responder,
                &format!(
                    "❌ You're inside your {window_description} curfew window, so you can't open a lobby. Use `/player curfew remove` if you'd rather queue through it."
                ),
            )
            .await;
        }
        // Reserve the membership-change slot before creating a new lobby. The
        // lease refunds automatically if lobby creation, Discord setup, or
        // the eventual join fails, so a rate-limited `/lobby` cannot leave an
        // empty durable lobby behind.
        let mut rate_limit_lease = if lobby_was_missing {
            match self
                .state
                .claim_membership_change(scope.guild_id, command.user_id)?
            {
                LobbyMembershipRateLimitDecision::Allowed(claim) => Some(
                    LobbyMembershipRateLimitLease::new(Arc::clone(&self.state), claim),
                ),
                LobbyMembershipRateLimitDecision::RetryAfter(retry_after) => {
                    return followup_ephemeral(
                        &responder,
                        &membership_rate_limit_message(retry_after),
                    )
                    .await;
                }
            }
        } else {
            None
        };
        let state = Arc::clone(&self.state);
        let lobby = offload("handle lobby", move || {
            state
                .service
                .get_or_create_lobby(Some(command.user_id), scope)
        })
        .await?;
        let lobby = match lobby {
            Ok(lobby) => lobby,
            Err(LobbyCreationError::RatingTooHigh) => {
                return followup_ephemeral(
                    &responder,
                    &format!("❌ Only players below {LOWSKILL_RATING_CUTOFF} Glicko can create Whine & Cheese."),
                )
                .await;
            }
            Err(LobbyCreationError::Suspended(suspension)) => {
                return followup_ephemeral(
                    &responder,
                    &format!("❌ {}", private_suspension_message(&suspension)),
                )
                .await;
            }
            Err(LobbyCreationError::ModerationGuard(error)) => {
                return Err(error.into());
            }
            Err(LobbyCreationError::Persistence(error)) => {
                return Err(error.to_string().into());
            }
        };

        if let (Some(existing_channel), Some(existing_message), Some(_thread_id)) = (
            lobby.message_ids.channel_id,
            lobby.message_ids.message_id,
            lobby.message_ids.thread_id,
        ) && let Some(message) = self
            .state
            .transport
            .fetch_message(to_u64(existing_channel.0)?, to_u64(existing_message.0)?)
            .await?
        {
            return self
                .finish_lobby_auto_join(
                    scope,
                    &joiner,
                    rate_limit_lease.as_mut(),
                    LobbyAutoJoinReply {
                        jump_url: &message.receipt.jump_url,
                        created: false,
                    },
                    responder,
                )
                .await;
        }

        let state = Arc::clone(&self.state);
        let lobby_for_embed = lobby.clone();
        let name_overrides = state
            .player_name_overrides(scope.guild_id, &lobby.players)
            .await;
        let embed = offload("handle lobby", move || {
            interaction_embed(state.service.build_lobby_embed_with_name_overrides(
                &lobby_for_embed,
                Some(&state.first_game_previews),
                Some(&name_overrides),
            ))
        })
        .await?;
        let configured_channel = match kind {
            LobbyKind::LowSkill => self
                .state
                .config
                .low_skill_lobby_channel_id
                .or(self.state.config.lobby_channel_id),
            LobbyKind::Open => self.state.config.lobby_channel_id,
        };
        let primary_channel = configured_channel.unwrap_or(to_u64(channel_id.0)?);
        let message = DiscordMessage::silent(lobby_display_response(scope, embed));
        let receipt = match self
            .state
            .transport
            .send_message(primary_channel, message.clone())
            .await
        {
            Ok(receipt) => receipt,
            Err(primary_error) if primary_channel != to_u64(channel_id.0)? => {
                warn!(%primary_error, primary_channel, "configured lobby channel unavailable; using interaction channel");
                match self
                    .state
                    .transport
                    .send_message(to_u64(channel_id.0)?, message)
                    .await
                {
                    Ok(receipt) => receipt,
                    Err(error) => {
                        if lobby_was_missing
                            && self.state.service.get_lobby(scope).is_some_and(|live| {
                                live.players.is_empty() && live.message_ids.message_id.is_none()
                            })
                        {
                            let state = Arc::clone(&self.state);
                            if let Err(reset_error) = offload("rollback empty lobby", move || {
                                state.service.reset_lobby(scope)
                            })
                            .await
                            {
                                warn!(%reset_error, ?scope, "could not roll back empty lobby after Discord setup failure");
                            }
                        }
                        return Err(error.into());
                    }
                }
            }
            Err(error) => {
                if lobby_was_missing
                    && self.state.service.get_lobby(scope).is_some_and(|live| {
                        live.players.is_empty() && live.message_ids.message_id.is_none()
                    })
                {
                    let state = Arc::clone(&self.state);
                    if let Err(reset_error) = offload("rollback empty lobby", move || {
                        state.service.reset_lobby(scope)
                    })
                    .await
                    {
                        warn!(%reset_error, ?scope, "could not roll back empty lobby after Discord setup failure");
                    }
                }
                return Err(error.into());
            }
        };
        let thread_id = match self
            .state
            .transport
            .create_public_thread(receipt.channel_id, receipt.message_id, kind.label())
            .await
        {
            Ok(thread_id) => thread_id,
            Err(error) => {
                let _ = self
                    .state
                    .transport
                    .delete_message(receipt.channel_id, receipt.message_id)
                    .await;
                if lobby_was_missing
                    && self.state.service.get_lobby(scope).is_some_and(|live| {
                        live.players.is_empty() && live.message_ids.message_id.is_none()
                    })
                {
                    let state = Arc::clone(&self.state);
                    if let Err(reset_error) = offload("rollback empty lobby", move || {
                        state.service.reset_lobby(scope)
                    })
                    .await
                    {
                        warn!(%reset_error, ?scope, "could not roll back empty lobby after Discord setup failure");
                    }
                }
                warn!(%error, ?scope, "could not create required lobby thread");
                return followup_ephemeral(
                    &responder,
                    "❌ Bot needs Create Public Threads permission to create lobbies.",
                )
                .await;
            }
        };
        let ids = LobbyMessageIds {
            message_id: Some(AppMessageId(i64::try_from(receipt.message_id).map_err(
                |_| InteractionHandlerError::Transformer {
                    value: receipt.message_id.to_string(),
                },
            )?)),
            channel_id: Some(AppChannelId(i64::try_from(receipt.channel_id).map_err(
                |_| InteractionHandlerError::Transformer {
                    value: receipt.channel_id.to_string(),
                },
            )?)),
            thread_id: Some(AppChannelId(i64::try_from(thread_id).map_err(|_| {
                InteractionHandlerError::Transformer {
                    value: thread_id.to_string(),
                }
            })?)),
            embed_message_id: None,
            origin_channel_id: Some(channel_id),
        };
        let state = Arc::clone(&self.state);
        blocking("handle lobby", move || {
            state.service.set_lobby_message_ids(scope, ids)
        })
        .await?;
        self.state.sync_ready_lobby(scope);

        for result in [
            self.state
                .transport
                .pin_message(receipt.channel_id, receipt.message_id)
                .await,
            self.state
                .transport
                .add_reaction(
                    receipt.channel_id,
                    receipt.message_id,
                    &DiscordEmoji {
                        name: "jopacoin".to_owned(),
                        id: Some(JOPACOIN_EMOJI_ID),
                    },
                )
                .await,
            self.state
                .transport
                .add_reaction(
                    receipt.channel_id,
                    receipt.message_id,
                    &DiscordEmoji::unicode(CLIPBOARD_EMOJI),
                )
                .await,
            self.state
                .transport
                .add_reaction(
                    receipt.channel_id,
                    receipt.message_id,
                    &DiscordEmoji::unicode(BELL_EMOJI),
                )
                .await,
            self.state
                .transport
                .add_reaction(
                    receipt.channel_id,
                    receipt.message_id,
                    &DiscordEmoji::unicode(SPECTATOR_EMOJI),
                )
                .await,
        ] {
            if let Err(error) = result {
                debug!(%error, ?scope, "best-effort lobby decoration failed");
            }
        }

        self.finish_lobby_auto_join(
            scope,
            &joiner,
            rate_limit_lease.as_mut(),
            LobbyAutoJoinReply {
                jump_url: &receipt.jump_url,
                created: true,
            },
            responder,
        )
        .await
    }

    async fn handle_join(
        &self,
        command: CommandContext,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        responder.defer(true).await?;
        let Some((guild_id, _channel_id)) = guild_channel(&command) else {
            return followup_ephemeral(&responder, "This command can only be used in a server.")
                .await;
        };
        let kind = selected_lobby(&command.options)?.unwrap_or_default();
        let scope = LobbyScope::new(guild_id, kind);
        self.join_lobby_for_user(
            scope,
            command.user_id,
            &command.user_display_name,
            responder,
            None,
        )
        .await
    }

    fn stale_lobby_button(&self, scope: LobbyScope, source: Option<AppMessageId>) -> bool {
        source.is_some_and(|source| {
            self.state.service.get_lobby(scope).is_some_and(|lobby| {
                lobby.message_ids.message_id != Some(source)
                    && lobby.message_ids.embed_message_id != Some(source)
            })
        })
    }

    /// `/join` and the Join button: seat the player through the shared core
    /// and publication. Commands confirm success; buttons only explain
    /// failures privately. The interaction must already be acknowledged.
    async fn join_lobby_for_user(
        &self,
        scope: LobbyScope,
        player_id: AppUserId,
        user_display_name: &str,
        responder: Arc<dyn InteractionResponder>,
        button_source: Option<AppMessageId>,
    ) -> Result<(), InteractionHandlerError> {
        let Some(player) = self
            .require_registered_player(player_id, scope.guild_id, &responder)
            .await?
        else {
            return Ok(());
        };
        let joiner = LobbyJoiner {
            id: player_id,
            player: &player,
            display_name: user_display_name,
        };
        let operation_lock = self.state.commands.scope_operation_lock(scope);
        let _guard = operation_lock.lock().await;
        if self.stale_lobby_button(scope, button_source) {
            return followup_ephemeral(
                &responder,
                "This control belongs to an older lobby. Use the current lobby message.",
            )
            .await;
        }
        match self.seat_registered_player(scope, &joiner, None).await? {
            SeatOutcome::Refused { warning, .. } => followup_ephemeral(&responder, &warning).await,
            SeatOutcome::Joined { event } => {
                if button_source.is_none() {
                    responder
                        .followup(
                            InteractionResponse::message(format!(
                                "✅ Joined {}!",
                                scope.kind.label()
                            ))
                            .ephemeral()
                            .without_mentions(),
                        )
                        .await?;
                }
                if let Some(event) = event {
                    self.best_effort_explicit_lobby_join_neon(event).await;
                }
                Ok(())
            }
        }
    }

    /// A Join or Leave button on a lobby message. Acknowledges with a
    /// deferred update (the lobby message itself is repainted by the join
    /// and leave paths as usual). Successful clicks need no follow-up;
    /// every refusal, including curfew, stays private.
    async fn handle_lobby_button(
        &self,
        custom_id: &str,
        guild_id: Option<u64>,
        user_id: u64,
        user_display_name: &str,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        let Some((action, scope)) = parse_lobby_button_id(custom_id) else {
            return Err(format!("unexpected lobby component {custom_id}").into());
        };
        let Some(request_guild_id) = guild_id.and_then(|id| i64::try_from(id).ok()) else {
            return respond_ephemeral(&responder, "This button can only be used in a server.")
                .await;
        };
        if AppGuildId(request_guild_id) != scope.guild_id {
            return respond_ephemeral(&responder, "This lobby belongs to another server.").await;
        }
        let player_id = AppUserId(i64::try_from(user_id).map_err(|_| {
            InteractionHandlerError::Transformer {
                value: user_id.to_string(),
            }
        })?);
        responder.defer(true).await?;
        let Some(source) = responder
            .component_message_id()
            .and_then(|id| i64::try_from(id).ok())
            .map(AppMessageId)
        else {
            return followup_ephemeral(
                &responder,
                "Open the current lobby message to use its controls.",
            )
            .await;
        };
        match action {
            LobbyButtonAction::Join => {
                self.join_lobby_for_user(
                    scope,
                    player_id,
                    user_display_name,
                    responder,
                    Some(source),
                )
                .await
            }
            LobbyButtonAction::Leave => {
                let memberships = self
                    .state
                    .service
                    .get_lobby_kinds_for_player(player_id, scope.guild_id);
                if !memberships.contains(&scope.kind) {
                    return followup_ephemeral(
                        &responder,
                        &format!("⚠️ You're not in {}.", scope.kind.label()),
                    )
                    .await;
                }
                self.leave_lobbies(
                    scope.guild_id,
                    LobbyActor {
                        id: player_id,
                        display_name: user_display_name,
                    },
                    vec![scope.kind],
                    responder,
                    Some(source),
                )
                .await
            }
        }
    }

    async fn handle_leave(
        &self,
        command: CommandContext,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        responder.defer(true).await?;
        let Some((guild_id, _channel_id)) = guild_channel(&command) else {
            return followup_ephemeral(&responder, "This command can only be used in a server.")
                .await;
        };
        let memberships = self
            .state
            .service
            .get_lobby_kinds_for_player(command.user_id, guild_id);
        if memberships.is_empty() {
            return followup_ephemeral(&responder, "⚠️ You're not in a lobby.").await;
        }
        self.leave_lobbies(
            guild_id,
            LobbyActor {
                id: command.user_id,
                display_name: &command.user_display_name,
            },
            memberships,
            responder,
            None,
        )
        .await
    }

    /// Remove `player_id` from each of `memberships` (lobby kinds they're
    /// known to be in). Commands confirm success; buttons only report refusals. Shared by `/leave`,
    /// which passes every membership, and the Leave button, which passes
    /// just its own lobby. The interaction must already be acknowledged.
    async fn leave_lobbies(
        &self,
        guild_id: AppGuildId,
        actor: LobbyActor<'_>,
        memberships: Vec<LobbyKind>,
        responder: Arc<dyn InteractionResponder>,
        button_source: Option<AppMessageId>,
    ) -> Result<(), InteractionHandlerError> {
        let player_id = actor.id;
        let rate_limit_claim = match self.state.claim_membership_change(guild_id, player_id)? {
            LobbyMembershipRateLimitDecision::Allowed(claim) => claim,
            LobbyMembershipRateLimitDecision::RetryAfter(retry_after) => {
                return followup_ephemeral(&responder, &membership_rate_limit_message(retry_after))
                    .await;
            }
        };
        let mut left = Vec::new();
        let mut pinned = Vec::new();
        for kind in memberships {
            let scope = LobbyScope::new(guild_id, kind);
            let operation_lock = self.state.commands.scope_operation_lock(scope);
            let _guard = operation_lock.lock().await;
            if self.stale_lobby_button(scope, button_source) {
                self.state.refund_membership_change(rate_limit_claim);
                return followup_ephemeral(
                    &responder,
                    "This control belongs to an older lobby. Use the current lobby message.",
                )
                .await;
            }
            let state = Arc::clone(&self.state);
            let removal =
                tokio::task::spawn_blocking(move || state.service.leave_lobby(player_id, scope))
                    .await;
            let removed = match removal {
                Ok(Ok(removed)) => removed,
                Ok(Err(error)) => {
                    if left.is_empty() {
                        self.state.refund_membership_change(rate_limit_claim);
                    }
                    return Err(error.to_string().into());
                }
                Err(error) => {
                    if left.is_empty() {
                        self.state.refund_membership_change(rate_limit_claim);
                    }
                    return Err(error.to_string().into());
                }
            };
            if removed {
                left.push(kind);
                self.best_effort_leave_publication(scope, player_id, Some(actor.display_name))
                    .await;
            } else if self
                .state
                .service
                .get_in_flight_lobby_kind_for_player(player_id, guild_id)
                == Some(kind)
            {
                pinned.push(kind);
            }
        }
        if left.is_empty() {
            self.state.refund_membership_change(rate_limit_claim);
        }
        if button_source.is_some() && !left.is_empty() && pinned.is_empty() {
            return Ok(());
        }
        let content = if left.is_empty() {
            if pinned.is_empty() {
                "⚠️ You’re no longer in the lobby.".to_owned()
            } else {
                format!(
                    "❌ You can’t leave {} while its shuffle or draft is in progress.",
                    format_lobby_labels(&pinned)
                )
            }
        } else {
            let mut content = format!("✅ Left {}.", format_lobby_labels(&left));
            if !pinned.is_empty() {
                content.push_str(&format!(
                    "\n⚠️ Still in {} — its shuffle or draft is in progress.",
                    format_lobby_labels(&pinned)
                ));
            }
            content
        };
        followup_ephemeral(&responder, &content).await
    }

    async fn load_player(
        &self,
        player_id: AppUserId,
        guild_id: AppGuildId,
    ) -> Result<Option<cama_domain::player::Player>, InteractionHandlerError> {
        let players = self.state.players.clone();
        offload("load player", move || players.player(player_id, guild_id))
            .await?
            .map_err(InteractionHandlerError::from)
    }

    /// Format the player's currently-active curfew window, if any, for
    /// display. Shared by every join surface (`/lobby` auto-join, `/lobby
    /// join`, and the Join button) so none of them can slip a player into a
    /// lobby during their own curfew.
    async fn active_curfew_window(
        &self,
        scope: LobbyScope,
        player_id: AppUserId,
    ) -> Result<Option<String>, InteractionHandlerError> {
        let curfew = self.state.curfew.clone();
        let signed_guild_id = scope.guild_id.0;
        let signed_user_id = player_id.0;
        // Both reads are blocking SQLite and this runs on every join surface
        // — keep the whole lookup inside the one blocking task.
        let resolved = blocking("curfew lookup", move || {
            let active_window =
                curfew.active_window(signed_user_id, signed_guild_id, chrono::Utc::now())?;
            let general_timezone = match active_window {
                Some(_) => curfew
                    .general_timezone(signed_user_id, signed_guild_id)
                    .unwrap_or(None),
                None => None,
            };
            Ok::<_, cama_app::curfew_service::CurfewServiceError>((active_window, general_timezone))
        })
        .await?;
        let (active_window, general_timezone) = resolved;
        let Some(window) = active_window else {
            return Ok(None);
        };
        Ok(Some(cama_domain::curfew::format_window(
            &window,
            general_timezone.as_deref(),
        )))
    }

    /// Load the player, replying "not registered" and returning `None` when
    /// there is no registration to seat.
    async fn require_registered_player(
        &self,
        player_id: AppUserId,
        guild_id: AppGuildId,
        responder: &Arc<dyn InteractionResponder>,
    ) -> Result<Option<cama_domain::player::Player>, InteractionHandlerError> {
        let player = self
            .load_player(player_id, guild_id)
            .await?
            .filter(cama_domain::player::Player::has_dota_rating);
        if player.is_none() {
            responder
                .followup(
                    InteractionResponse::message(
                        "❌ You're not registered! Use `/player register` first.",
                    )
                    .ephemeral()
                    .without_mentions(),
                )
                .await?;
        }
        Ok(player)
    }

    /// The one join path behind `/lobby` auto-join, `/join`, and the Join
    /// button: eligibility, curfew, rate limit, the durable join, and on
    /// success the shared publication (display repaint, ready-check sync,
    /// thread line, join observer). Every refusal carries the warning to
    /// show. Callers hold the scope operation lock.
    async fn seat_registered_player(
        &self,
        scope: LobbyScope,
        joiner: &LobbyJoiner<'_>,
        rate_limit_lease: Option<&mut LobbyMembershipRateLimitLease>,
    ) -> Result<SeatOutcome, InteractionHandlerError> {
        let player_id = joiner.id;
        let label = scope.kind.label();
        if scope
            .kind
            .preferred_roles(joiner.player)
            .is_none_or(Vec::is_empty)
        {
            return Ok(SeatOutcome::refused(
                "❌ Set your preferred roles first! Use `/player roles`.".to_owned(),
                JoinRejection::MissingRoles,
            ));
        }
        if self.state.service.get_lobby(scope).is_none() {
            return Ok(SeatOutcome::refused(
                format!("⚠️ No active {label} lobby. Use `/lobby` to create one."),
                JoinRejection::NoLobby,
            ));
        }
        if let Some(window_description) = self.active_curfew_window(scope, player_id).await? {
            return Ok(SeatOutcome::refused(
                format!(
                    "❌ You're inside your {window_description} curfew window. Use `/player curfew remove` if you'd rather queue through it."
                ),
                JoinRejection::Curfew,
            ));
        }
        let rate_limit_claim = if let Some(lease) = rate_limit_lease {
            let Some(claim) = lease.take_claim() else {
                return Err("lobby membership rate-limit claim was already consumed".into());
            };
            claim
        } else {
            match self
                .state
                .claim_membership_change(scope.guild_id, player_id)?
            {
                LobbyMembershipRateLimitDecision::Allowed(claim) => claim,
                LobbyMembershipRateLimitDecision::RetryAfter(retry_after) => {
                    return Ok(SeatOutcome::refused(
                        membership_rate_limit_message(retry_after),
                        JoinRejection::RateLimited,
                    ));
                }
            }
        };
        let state = Arc::clone(&self.state);
        let outcome =
            match tokio::task::spawn_blocking(move || state.service.join_lobby(player_id, scope))
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => {
                    self.state.refund_membership_change(rate_limit_claim);
                    return Err(error.to_string().into());
                }
            };
        if outcome.success {
            let joined_at_ns = outcome
                .join_commit()
                .expect("successful lobby join has a durable commit")
                .joined_at_ns;
            self.state.sync_ready_lobby(scope);
            let event = self
                .best_effort_join_publication(
                    scope,
                    player_id,
                    &joiner.player.name,
                    Some(joiner.display_name),
                    joined_at_ns,
                )
                .await;
            return Ok(SeatOutcome::Joined { event });
        }
        self.state.refund_membership_change(rate_limit_claim);
        let (warning, rejection) = match (outcome.failure, outcome.context) {
            (Some(JoinFailure::InPendingMatch), Some(JoinContext::PendingMatch(pending))) => {
                let mut message = format!(
                    "❌ You're already in a pending match (Match #{})!",
                    pending.pending_match_id
                );
                if let Some(jump_url) = &pending.shuffle_message_jump_url {
                    message.push_str(&format!(
                        " [View your match]({jump_url}) and use `/record` to complete it first."
                    ));
                } else {
                    message.push_str(" Use `/record` to complete it first.");
                }
                (message, JoinRejection::PendingMatch)
            }
            (Some(JoinFailure::LobbyFull), _) => {
                (format!("❌ {label} is full."), JoinRejection::LobbyFull)
            }
            (Some(JoinFailure::RatingTooHigh), _) => (
                format!(
                    "❌ Whine & Cheese is limited to players below {LOWSKILL_RATING_CUTOFF} Glicko."
                ),
                JoinRejection::RatingTooHigh,
            ),
            (Some(JoinFailure::InFlight), _) => (
                "❌ You can’t switch lobbies while your current shuffle or draft is in progress."
                    .to_owned(),
                JoinRejection::InFlight,
            ),
            (Some(JoinFailure::Suspended), Some(JoinContext::Suspension(suspension))) => (
                format!("❌ {}", private_suspension_message(&suspension)),
                JoinRejection::Suspended,
            ),
            (
                Some(
                    JoinFailure::Persistence
                    | JoinFailure::PendingMatchGuard
                    | JoinFailure::ModerationGuard,
                ),
                _,
            ) => (
                "❌ Could not verify or persist lobby membership. Please try again.".to_owned(),
                JoinRejection::Storage,
            ),
            _ => (
                format!("❌ Already in {label}, or that lobby is closed."),
                JoinRejection::AlreadyJoined,
            ),
        };
        Ok(SeatOutcome::refused(warning, rejection))
    }

    /// The join at the end of `/lobby`, whether the lobby already existed or
    /// was just created. The private reply links the lobby message and then
    /// reports the join the same way `/join` would, except that viewing a
    /// lobby you are already in is not an error worth mentioning.
    async fn finish_lobby_auto_join(
        &self,
        scope: LobbyScope,
        joiner: &LobbyJoiner<'_>,
        rate_limit_lease: Option<&mut LobbyMembershipRateLimitLease>,
        reply: LobbyAutoJoinReply<'_>,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        let seat = self
            .seat_registered_player(scope, joiner, rate_limit_lease)
            .await?;
        let joined = matches!(seat, SeatOutcome::Joined { .. });
        if !joined && let Err(error) = self.state.sync_lobby_display(scope).await {
            warn!(%error, ?scope, "failed to refresh existing lobby display");
        }
        let label = scope.kind.label();
        let jump_url = reply.jump_url;
        let warning = match &seat {
            SeatOutcome::Joined { .. }
            | SeatOutcome::Refused {
                rejection: JoinRejection::AlreadyJoined,
                ..
            } => None,
            SeatOutcome::Refused { warning, .. } => Some(warning.as_str()),
        };
        let content = match (reply.created, joined, warning) {
            (false, true, _) => format!(
                "✅ Joined {label}! [View {}]({jump_url})",
                scope.kind.display_name()
            ),
            (false, false, Some(warning)) => format!("{warning} [View {label}]({jump_url})"),
            (false, false, None) => format!("[View {label}]({jump_url})"),
            (true, true, _) => format!("✅ {label} created and joined! [View]({jump_url})"),
            (true, false, Some(warning)) => {
                format!("✅ {label} created! [View]({jump_url})\n{warning}")
            }
            (true, false, None) => format!("✅ {label} created! [View]({jump_url})"),
        };
        followup_ephemeral(&responder, &content).await
    }

    async fn best_effort_join_publication(
        &self,
        scope: LobbyScope,
        player_id: AppUserId,
        stored_player_name: &str,
        discord_display_name: Option<&str>,
        joined_at_ns: i64,
    ) -> Option<ConfirmedLobbyJoin> {
        let lobby = self.state.service.get_lobby(scope)?;
        let names = resolve_guild_player_names(
            self.state.transport.as_ref(),
            u64::try_from(scope.guild_id.0).ok(),
            &[player_id.0],
        )
        .await;
        let player_display_name = if names.contains(player_id.0) {
            names.resolve(player_id.0)
        } else {
            discord_display_name
                .and_then(readable_player_name)
                .unwrap_or(UNKNOWN_PLAYER)
                .to_owned()
        };
        if let Some(thread_id) = lobby.message_ids.thread_id {
            // A joiner clicked the button or ran a command themselves,
            // so pinging them about their own action would just be noise --
            // mentioning them with the ping suppressed still subscribes them
            // to the thread (Discord only does that silently for an organic
            // join: posting, reacting, or being mentioned) without the extra
            // "X added Y to the thread" system line the explicit
            // thread-member API always prints.
            let content = format!(
                "✅ {} joined. <@{}>",
                escape_discord_text(&player_display_name),
                player_id.0
            );
            if let Ok(thread_id) = to_u64(thread_id.0) {
                if let Err(error) = self
                    .state
                    .transport
                    .send_message(
                        thread_id,
                        DiscordMessage::silent(InteractionResponse::message(content)),
                    )
                    .await
                {
                    warn!(%error, ?scope, "lobby thread join publication failed");
                }
            } else {
                warn!(
                    ?scope,
                    "lobby join publication has invalid persisted Discord IDs"
                );
            }
        }

        // Posting the join line reopens an automatically archived thread before
        // editing its roster message (Discord rejects edits while archived).
        if let Err(error) = self.state.sync_lobby_display(scope).await {
            warn!(%error, ?scope, "lobby display sync after join failed");
        }
        self.state.sync_readycheck_with_lobby(scope).await;

        let (Ok(guild_id), Ok(player_snowflake)) =
            (u64::try_from(scope.guild_id.0), u64::try_from(player_id.0))
        else {
            warn!(?scope, "lobby observer projection has invalid Discord IDs");
            return None;
        };
        let event = ConfirmedLobbyJoin {
            guild_id,
            player_id: player_snowflake,
            player_name: stored_player_name.to_owned(),
            player_display_name,
            lobby_kind: scope.kind,
            joined_at_ns,
            player_ids: lobby
                .players
                .iter()
                .filter_map(|player| u64::try_from(player.0).ok())
                .collect(),
            ready_threshold: self.state.config.ready_threshold,
            lobby_channel_id: lobby
                .message_ids
                .channel_id
                .and_then(|id| u64::try_from(id.0).ok()),
            lobby_message_id: lobby
                .message_ids
                .message_id
                .and_then(|id| u64::try_from(id.0).ok()),
            origin_channel_id: lobby
                .message_ids
                .origin_channel_id
                .and_then(|id| u64::try_from(id.0).ok()),
            thread_id: lobby
                .message_ids
                .thread_id
                .and_then(|id| u64::try_from(id.0).ok()),
        };
        if let Some(observer) = self
            .state
            .join_observer
            .read()
            .ok()
            .and_then(|observer| observer.clone())
            && let Err(error) = observer.confirmed_lobby_join(event.clone()).await
        {
            warn!(%error, ?scope, "lobby join observer failed");
        }
        Some(event)
    }

    async fn best_effort_explicit_lobby_join_neon(&self, event: ConfirmedLobbyJoin) {
        let observer = self
            .state
            .join_observer
            .read()
            .ok()
            .and_then(|observer| observer.clone());
        if let Some(observer) = observer
            && let Err(error) = observer.explicit_lobby_join_neon(event).await
        {
            debug!(%error, "explicit lobby-join Neon hook failed");
        }
    }

    async fn best_effort_leave_publication(
        &self,
        scope: LobbyScope,
        player_id: AppUserId,
        display_name: Option<&str>,
    ) {
        if let Some(thread_id) = self
            .state
            .service
            .get_lobby(scope)
            .and_then(|lobby| lobby.message_ids.thread_id)
            && let Ok(thread_id) = to_u64(thread_id.0)
        {
            let name = self
                .state
                .render_player_name(scope.guild_id, player_id, display_name)
                .await;
            let content = format!("🚪 {} left.", escape_discord_text(&name));
            let _ = self
                .state
                .transport
                .send_message(
                    thread_id,
                    DiscordMessage::silent(InteractionResponse::message(content)),
                )
                .await;
        }
        if let Err(error) = self.state.sync_lobby_display(scope).await {
            warn!(%error, ?scope, "lobby display sync after leave failed");
        }
        self.state.sync_readycheck_with_lobby(scope).await;
    }
}

/// Actor identity and live name supplied by the current Discord interaction.
struct LobbyActor<'a> {
    id: AppUserId,
    display_name: &'a str,
}

/// The registered player being seated, with the interaction's live name.
struct LobbyJoiner<'a> {
    id: AppUserId,
    player: &'a cama_domain::player::Player,
    display_name: &'a str,
}

/// What `/lobby` needs to phrase its reply after the auto-join.
struct LobbyAutoJoinReply<'a> {
    jump_url: &'a str,
    created: bool,
}

enum SeatOutcome {
    /// Seated and published; the event is `None` only if the lobby vanished
    /// between the join and the publication.
    Joined { event: Option<ConfirmedLobbyJoin> },
    Refused {
        warning: String,
        rejection: JoinRejection,
    },
}

impl SeatOutcome {
    fn refused(warning: String, rejection: JoinRejection) -> Self {
        Self::Refused { warning, rejection }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum JoinRejection {
    MissingRoles,
    NoLobby,
    PendingMatch,
    LobbyFull,
    AlreadyJoined,
    RatingTooHigh,
    InFlight,
    Suspended,
    Curfew,
    RateLimited,
    Storage,
}

fn membership_rate_limit_message(retry_after_seconds: u64) -> String {
    format!("Slow down! Try joining or leaving again in {retry_after_seconds}s.")
}

/// Where a ready check can be seen.
struct PostedReadycheck {
    channel_id: AppChannelId,
    message_id: AppMessageId,
    jump_url: String,
}

struct ReadycheckRunResult {
    jump_url: String,
    is_refresh: bool,
    mention_ids: BTreeSet<AppUserId>,
    readycheck_channel_id: AppChannelId,
}

enum ReadycheckRunError {
    Policy(ReadycheckCommandFailure),
    Transport(String),
}

fn readycheck_failure_message(failure: ReadycheckCommandFailure) -> String {
    match failure {
        ReadycheckCommandFailure::NoLobby => {
            "❌ Ready check failed — make sure a lobby exists, then try again.".to_owned()
        }
        ReadycheckCommandFailure::TooFewPlayers { minimum, current } => {
            format!("❌ Need at least {minimum} players to ready check — you have {current}.")
        }
        ReadycheckCommandFailure::NotMember => {
            "❌ Join that lobby before running a ready check.".to_owned()
        }
        ReadycheckCommandFailure::NoThread => {
            "❌ Lobby thread not found. Use `/lobby` to repair or recreate the lobby.".to_owned()
        }
        ReadycheckCommandFailure::Cooldown { .. } => {
            "⏳ A ready check was just sent. Please wait before trying again.".to_owned()
        }
        ReadycheckCommandFailure::PublicationInFlight => {
            "⏳ A ready check is already being published. Please try again in a moment.".to_owned()
        }
    }
}

fn readycheck_notice_scope(notice: &ReadycheckPrunedNotice) -> Option<LobbyScope> {
    let kind = match notice.lobby_id {
        1 => LobbyKind::Open,
        2 => LobbyKind::LowSkill,
        _ => return None,
    };
    Some(LobbyScope::new(AppGuildId(notice.guild_id), kind))
}

fn readycheck_ping_message(
    heading: &str,
    users: BTreeSet<u64>,
    jump_url: Option<&str>,
) -> DiscordMessage {
    let tags = users
        .iter()
        .map(|id| format!("<@{id}>"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut content = format!("⚔️ **{heading}** {tags}");
    if let Some(url) = jump_url {
        content.push_str(&format!("\n[React in the lobby thread]({url})"));
    }
    DiscordMessage::mentioning(
        InteractionResponse::message(content).with_user_mentions(users.iter().copied()),
        users,
    )
}

fn readycheck_pruned_players_message(
    kind: LobbyKind,
    users: &BTreeSet<u64>,
    names: &GuildPlayerNameDirectory,
) -> DiscordMessage {
    let tags = users
        .iter()
        .map(|user_id| {
            format!(
                "{} (<@{user_id}>)",
                escape_discord_text(&names.resolve(i64::try_from(*user_id).unwrap_or_default()))
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let content = format!(
        "🧹 Removed (didn't confirm the last ready check): {tags} — rejoin {} with `/join`.",
        kind.display_name()
    );
    DiscordMessage::mentioning(
        InteractionResponse::message(content).with_user_mentions(users.iter().copied()),
        users.clone(),
    )
}

fn readycheck_embed(
    kind: LobbyKind,
    player_data: &BTreeMap<AppUserId, ReadycheckPlayerData>,
    reacted: &BTreeSet<AppUserId>,
    ready_threshold: usize,
) -> InteractionEmbed {
    let now = unix_now_precise();
    let mut active = Vec::new();
    let mut afk = Vec::new();
    for (player_id, player) in player_data {
        if reacted.contains(player_id) {
            continue;
        }
        match player.group {
            ReadinessGroup::Ready | ReadinessGroup::PlayingDota | ReadinessGroup::Recent => {
                active.push(readycheck_player_line(&player.name, player, now));
            }
            ReadinessGroup::Afk => afk.push(readycheck_player_line(&player.name, player, now)),
        }
    }
    let mut embed = InteractionEmbed::titled(format!("{} Ready Check", kind.label()))
        .description(readycheck_description(player_data.len(), ready_threshold))
        .color(0x34_98_db)
        .footer(format!(
            "React with ✅ within {} minutes or be removed from the lobby",
            READYCHECK_SWEEP_SECONDS / 60.0
        ));
    if !active.is_empty() {
        embed = embed.field(
            format!("✅ Likely Active ({})", active.len()),
            active.join("\n"),
            false,
        );
    }
    if !afk.is_empty() {
        embed = embed.field(
            format!("⚠️ Possibly AFK ({})", afk.len()),
            afk.join("\n"),
            false,
        );
    }
    if !reacted.is_empty() {
        let confirmed = reacted
            .iter()
            .map(|player_id| {
                player_data.get(player_id).map_or_else(
                    || UNKNOWN_PLAYER.to_owned(),
                    |player| readycheck_player_line(&player.name, player, now),
                )
            })
            .collect::<Vec<_>>();
        embed = embed.field(
            format!("✅ Confirmed Ready ({})", confirmed.len()),
            confirmed.join("\n"),
            false,
        );
    }
    embed
}

fn readycheck_player_line(identity: &str, player: &ReadycheckPlayerData, now: f64) -> String {
    let mut line = escape_discord_text(readable_player_name(identity).unwrap_or(UNKNOWN_PLAYER));
    if !player.signals.is_empty() {
        line.push(' ');
        line.push_str(&player.signals);
    }
    line.push_str(&player.joined_at.map_or_else(
        || " (join time unknown)".to_owned(),
        |joined_at| {
            format!(
                " (joined {} ago)",
                format_duration_short(now - joined_at as f64)
            )
        },
    ));
    line
}

fn discord_jump_url(
    guild_id: AppGuildId,
    channel_id: AppChannelId,
    message_id: AppMessageId,
) -> Result<String, String> {
    Ok(format!(
        "https://discord.com/channels/{}/{}/{}",
        to_u64(guild_id.0)?,
        to_u64(channel_id.0)?,
        to_u64(message_id.0)?
    ))
}

fn guild_channel(command: &CommandContext) -> Option<(AppGuildId, AppChannelId)> {
    Some((command.guild_id?, command.channel_id?))
}

fn selected_string<'a>(options: &'a [InteractionOption], name: &str) -> Option<&'a str> {
    options.iter().find_map(|option| {
        (option.name == name)
            .then_some(&option.value)
            .and_then(|value| match value {
                InteractionValue::String(value) => Some(value.as_str()),
                _ => None,
            })
    })
}

fn selected_user(
    options: &[InteractionOption],
    name: &str,
) -> Result<Option<(AppUserId, String)>, InteractionHandlerError> {
    options
        .iter()
        .find_map(|option| (option.name == name).then_some(&option.value))
        .map(|value| match value {
            InteractionValue::User {
                id, display_name, ..
            } => Ok((
                AppUserId(i64::try_from(*id).map_err(|_| {
                    InteractionHandlerError::Transformer {
                        value: id.to_string(),
                    }
                })?),
                display_name
                    .as_deref()
                    .and_then(readable_player_name)
                    .unwrap_or(UNKNOWN_PLAYER)
                    .to_owned(),
            )),
            _ => Err(InteractionHandlerError::Transformer {
                value: format!("{value:?}"),
            }),
        })
        .transpose()
}

struct InteractionLobbyTransport {
    state: Arc<LobbyRuntimeState>,
    /// `None` when the bot resets a lobby itself and nobody awaits a reply.
    responder: Option<Arc<dyn InteractionResponder>>,
}

#[async_trait]
impl LobbyRuntimeTransport for InteractionLobbyTransport {
    async fn close_lobby_message(
        &self,
        scope: LobbyScope,
        message_ids: &LobbyMessageIds,
        reason: &str,
    ) -> Result<(), String> {
        self.state
            .close_lobby_display(scope, message_ids, reason)
            .await
    }

    async fn archive_lobby_thread(
        &self,
        scope: LobbyScope,
        thread_id: AppChannelId,
        reason: &str,
    ) -> Result<(), String> {
        self.state
            .transport
            .archive_thread(
                to_u64(thread_id.0)?,
                &format!("{} — {reason}", scope.kind.label()),
                true,
            )
            .await
    }

    async fn unpin_lobby_message(
        &self,
        _scope: LobbyScope,
        channel_id: Option<AppChannelId>,
        message_id: Option<AppMessageId>,
        fallback_channel_id: AppChannelId,
    ) -> Result<(), String> {
        let Some(message_id) = message_id else {
            return Ok(());
        };
        self.state
            .transport
            .unpin_message(
                to_u64(channel_id.unwrap_or(fallback_channel_id).0)?,
                to_u64(message_id.0)?,
            )
            .await
    }

    async fn respond_ephemerally(&self, content: &str) -> Result<(), String> {
        match &self.responder {
            Some(responder) => followup_ephemeral(responder, content).await,
            None => Ok(()),
        }
    }
}

struct LobbyGatewayObserver {
    state: Arc<LobbyRuntimeState>,
}

#[async_trait]
impl GatewayEventObserver for LobbyGatewayObserver {
    fn name(&self) -> &'static str {
        "lobby-message-reconciliation"
    }

    async fn ready_recovery(&self, context: ReadyRecoveryContext) -> ReadyRecoveryReport {
        let guilds = context.guild_ids().iter().copied().collect::<BTreeSet<_>>();
        let mut attempted_guilds = BTreeSet::new();
        let mut notice_failures = Vec::new();
        match self.state.pending_readycheck_pruned_notices().await {
            Ok(notices) => {
                for notice in notices {
                    let Ok(guild_id) = u64::try_from(notice.guild_id) else {
                        notice_failures.push(ReadyRecoveryFailure {
                            guild_id: 0,
                            message: format!(
                                "ready-check removal notice has invalid guild id {}",
                                notice.guild_id
                            ),
                        });
                        continue;
                    };
                    if !guilds.contains(&guild_id) {
                        continue;
                    }
                    attempted_guilds.insert(guild_id);
                    match self.state.publish_readycheck_pruned_notice(notice).await {
                        Ok(()) => {}
                        Err(ReadycheckNoticePublishError::Delivery(error)) => {
                            warn!(
                                %error,
                                guild_id,
                                "ready-check removal notice delivery failed; retained for retry"
                            );
                        }
                        Err(ReadycheckNoticePublishError::Fatal(error)) => {
                            notice_failures.push(ReadyRecoveryFailure {
                                guild_id,
                                message: format!("ready-check removal notice: {error}"),
                            });
                        }
                    }
                }
            }
            Err(error) => notice_failures.push(ReadyRecoveryFailure {
                guild_id: 0,
                message: format!("ready-check removal notice recovery: {error}"),
            }),
        }
        let open_lobbies = self.state.service.open_lobbies();
        for &guild_id in &guilds {
            if let Ok(signed_guild) = i64::try_from(guild_id) {
                let open_kinds: BTreeSet<LobbyKind> = open_lobbies
                    .iter()
                    .filter(|lobby| lobby.scope.guild_id == AppGuildId(signed_guild))
                    .map(|lobby| lobby.scope.kind)
                    .collect();
                self.state
                    .refund_orphaned_baits_for_guild(AppGuildId(signed_guild), &open_kinds)
                    .await;
            }
        }
        let mut pending = open_lobbies
            .into_iter()
            .filter(|lobby| {
                u64::try_from(lobby.scope.guild_id.0)
                    .ok()
                    .is_some_and(|guild_id| guilds.contains(&guild_id))
                    && lobby.message_ids.channel_id.is_some()
                    && lobby.message_ids.message_id.is_some()
            })
            .collect::<Vec<_>>();
        attempted_guilds.extend(
            pending
                .iter()
                .filter_map(|lobby| u64::try_from(lobby.scope.guild_id.0).ok()),
        );
        let mut refreshed_guilds = BTreeSet::new();
        let mut final_errors = BTreeMap::new();
        for attempt in 0..RECONCILE_ATTEMPTS {
            let mut failed = Vec::new();
            for lobby in pending {
                let operation_lock = self.state.commands.scope_operation_lock(lobby.scope);
                let _guard = operation_lock.lock().await;
                let Some(current) = self.state.service.get_lobby(lobby.scope) else {
                    continue;
                };
                if current.message_ids.message_id != lobby.message_ids.message_id {
                    continue;
                }
                let channel_id = lobby.message_ids.channel_id.expect("filtered channel id");
                let message_id = lobby.message_ids.message_id.expect("filtered message id");
                let result = async {
                    let message = self
                        .state
                        .transport
                        .fetch_message(to_u64(channel_id.0)?, to_u64(message_id.0)?)
                        .await?
                        .ok_or_else(|| "persisted lobby message was not found".to_owned())?;
                    self.state.sync_lobby_display(lobby.scope).await?;
                    if !message
                        .reactions
                        .iter()
                        .any(|emoji| emoji.id.is_none() && emoji.name == SPECTATOR_EMOJI)
                    {
                        self.state
                            .transport
                            .add_reaction(
                                to_u64(channel_id.0)?,
                                to_u64(message_id.0)?,
                                &DiscordEmoji::unicode(SPECTATOR_EMOJI),
                            )
                            .await?;
                    }
                    if message
                        .reactions
                        .iter()
                        .any(|emoji| emoji.id.is_none() && emoji.name == LEGACY_SWORD_EMOJI)
                    {
                        self.state
                            .transport
                            .clear_reaction(
                                to_u64(channel_id.0)?,
                                to_u64(message_id.0)?,
                                &DiscordEmoji::unicode(LEGACY_SWORD_EMOJI),
                            )
                            .await?;
                    }
                    if message
                        .reactions
                        .iter()
                        .any(|emoji| emoji.id == Some(LEGACY_FROGLING_EMOJI_ID))
                    {
                        self.state
                            .transport
                            .clear_reaction(
                                to_u64(channel_id.0)?,
                                to_u64(message_id.0)?,
                                &DiscordEmoji {
                                    name: "frogling".to_owned(),
                                    id: Some(LEGACY_FROGLING_EMOJI_ID),
                                },
                            )
                            .await?;
                    }
                    Ok::<(), String>(())
                }
                .await;
                match result {
                    Ok(()) => {
                        if let Ok(guild_id) = u64::try_from(lobby.scope.guild_id.0) {
                            refreshed_guilds.insert(guild_id);
                        }
                        final_errors.remove(&lobby.scope);
                    }
                    Err(error) => {
                        final_errors.insert(lobby.scope, error);
                        failed.push(lobby);
                    }
                }
            }
            if failed.is_empty() {
                break;
            }
            pending = failed;
            if attempt + 1 < RECONCILE_ATTEMPTS {
                tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
            }
        }
        let mut failures = final_errors
            .into_iter()
            .map(|(scope, message)| ReadyRecoveryFailure {
                guild_id: u64::try_from(scope.guild_id.0).unwrap_or_default(),
                message: format!("{}: {message}", scope.kind.as_str()),
            })
            .collect::<Vec<_>>();
        failures.extend(notice_failures);
        ReadyRecoveryReport {
            observer: self.name(),
            guilds_attempted: attempted_guilds.len(),
            guilds_refreshed: refreshed_guilds.len(),
            guilds_superseded: 0,
            members_refreshed: 0,
            failures,
        }
    }
}

struct LobbyRawReactionObserver {
    state: Arc<LobbyRuntimeState>,
}

#[async_trait]
impl RawReactionObserver for LobbyRawReactionObserver {
    fn name(&self) -> &'static str {
        "lobby-reactions"
    }

    async fn observe(&self, event: RawReactionEvent) -> Result<(), String> {
        let handler = LobbyInteractionHandler {
            state: Arc::clone(&self.state),
        };
        if event.emoji.name == READY_EMOJI {
            let Some(scope) = self
                .state
                .scope_for_readycheck_message(event.guild_id, event.message_id)
            else {
                return Ok(());
            };
            let player_id = AppUserId(
                i64::try_from(event.user_id)
                    .map_err(|_| "raw reaction user id overflow".to_owned())?,
            );
            let message_id = AppMessageId(
                i64::try_from(event.message_id)
                    .map_err(|_| "raw reaction message id overflow".to_owned())?,
            );
            let changed = match event.kind {
                RawReactionKind::Add => self.state.readychecks.add_readycheck_reaction(
                    scope,
                    player_id,
                    message_id,
                    unix_now_precise(),
                ),
                RawReactionKind::Remove => self
                    .state
                    .readychecks
                    .remove_readycheck_reaction(scope, player_id, message_id),
            };
            if changed && let Some(generation) = self.state.readychecks.readycheck_generation(scope)
            {
                let embed = readycheck_embed(
                    scope.kind,
                    &generation.player_data,
                    &generation.reacted,
                    self.state.config.ready_threshold,
                );
                if let Err(error) = self
                    .state
                    .transport
                    .edit_message(
                        event.channel_id,
                        event.message_id,
                        DiscordMessage::silent(InteractionResponse::message("").embed(embed))
                            .preserving_content(),
                    )
                    .await
                {
                    warn!(%error, ?scope, "readycheck reaction display refresh failed");
                }
                handler
                    .state
                    .notify_readycheck_completion(scope, message_id)
                    .await;
            }
            return Ok(());
        }

        if event.emoji.id.is_none() && event.emoji.name == SPECTATOR_EMOJI {
            if event.actor_is_bot == Some(true) {
                return Ok(());
            }
            let Some(guild) = event
                .guild_id
                .and_then(|id| i64::try_from(id).ok())
                .filter(|id| *id > 0)
            else {
                return Ok(());
            };
            let Some(message) = i64::try_from(event.message_id).ok().filter(|id| *id > 0) else {
                return Ok(());
            };
            let user = i64::try_from(event.user_id).map_err(|_| "spectator user ID overflow")?;
            let subscribed = event.kind == RawReactionKind::Add;
            let open_lobby = self
                .state
                .scope_for_lobby_message(event.guild_id, event.message_id)
                .is_some();
            let repository = self.state.spectators.clone();
            let pending = self.state.spectator_matches.clone();
            // The lobby closes after shuffling, but its radio remains the
            // subscription control for the resulting match. Interest is not
            // admission: the worker excludes the finalized playing roster.
            offload("observe", move || -> Result<(), String> {
                let permitted = if open_lobby {
                    true
                } else {
                    let games = pending.pending_matches(guild).map_err(|e| e.to_string())?;
                    let matches = games
                        .iter()
                        .filter(|game| {
                            game.state
                                .extra
                                .get("spectator_lobby_message_id")
                                .and_then(serde_json::Value::as_i64)
                                == Some(message)
                        })
                        .collect::<Vec<_>>();
                    match matches.as_slice() {
                        [game] => {
                            !subscribed
                                || cama_domain::dota_hosting::DotaHostingOptions::from_extra(
                                    &game.state.extra,
                                )
                                .is_ok_and(|options| {
                                    options.hosting
                                        != Some(cama_domain::dota_hosting::HostingMode::Manual)
                                        && (options.hosting
                                            == Some(cama_domain::dota_hosting::HostingMode::Bot)
                                            || game
                                                .state
                                                .extra
                                                .get("dota_host_account_key")
                                                .and_then(serde_json::Value::as_str)
                                                .and_then(|id| id.parse::<u32>().ok())
                                                .is_some_and(|id| id > 0))
                                })
                        }
                        [] if !subscribed => repository
                            .list()
                            .map_err(|e| e.to_string())?
                            .iter()
                            .any(|record| {
                                record.guild_id == guild
                                    && record
                                        .payload
                                        .get("lobby_message_id")
                                        .and_then(serde_json::Value::as_i64)
                                        == Some(message)
                            }),
                        _ => false,
                    }
                };
                if permitted {
                    repository
                        .update_subscription(
                            guild,
                            message,
                            user,
                            subscribed,
                            chrono::Utc::now().timestamp(),
                        )
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
            })
            .await??;
            return Ok(());
        }

        let Some(scope) = self
            .state
            .scope_for_lobby_message(event.guild_id, event.message_id)
        else {
            return Ok(());
        };
        if event.emoji.id == Some(LEGACY_FROGLING_EMOJI_ID) {
            if event.kind == RawReactionKind::Add {
                let _ = self
                    .state
                    .transport
                    .remove_reaction(
                        event.channel_id,
                        event.message_id,
                        &DiscordEmoji {
                            name: event.emoji.name,
                            id: event.emoji.id,
                        },
                        event.user_id,
                    )
                    .await;
            }
            return Ok(());
        }
        if event.emoji.name == BELL_EMOJI && event.kind == RawReactionKind::Add {
            let user_id = AppUserId(
                i64::try_from(event.user_id)
                    .map_err(|_| "raw reaction user id overflow".to_owned())?,
            );
            let channel_id = self
                .state
                .service
                .get_lobby(scope)
                .and_then(|lobby| lobby.message_ids.origin_channel_id)
                .unwrap_or(AppChannelId(
                    i64::try_from(event.channel_id)
                        .map_err(|_| "raw reaction channel id overflow".to_owned())?,
                ));
            if handler
                .run_readycheck(scope, user_id, channel_id, false, true)
                .await
                .is_err()
            {
                let _ = self
                    .state
                    .transport
                    .remove_reaction(
                        event.channel_id,
                        event.message_id,
                        &DiscordEmoji::unicode(BELL_EMOJI),
                        event.user_id,
                    )
                    .await;
            }
            return Ok(());
        }
        if (event.emoji.id == Some(JOPACOIN_EMOJI_ID) || event.emoji.name == "jopacoin")
            && event.kind == RawReactionKind::Add
        {
            let user_id = AppUserId(
                i64::try_from(event.user_id)
                    .map_err(|_| "raw reaction user id overflow".to_owned())?,
            );
            let Some(lobby) = self.state.service.get_lobby(scope) else {
                return Ok(());
            };
            if lobby.players.contains(&user_id) {
                return Ok(());
            }
            let display_name = self
                .resolve_actor_display_name(&event)
                .await
                .unwrap_or_else(|| UNKNOWN_PLAYER.to_owned());
            if let Some(thread_id) = lobby.message_ids.thread_id
                && let Err(error) = self
                    .state
                    .transport
                    .send_message(
                        to_u64(thread_id.0)?,
                        DiscordMessage::mentioning(
                            InteractionResponse::message(format!(
                                "{JOPACOIN_EMOTE} {} is here for the gamba! <@{}>",
                                escape_discord_text(&display_name),
                                user_id.0
                            )),
                            BTreeSet::from([event.user_id]),
                        ),
                    )
                    .await
            {
                warn!(%error, ?scope, "gamba thread subscription failed");
            }
            let observer = self
                .state
                .join_observer
                .read()
                .ok()
                .and_then(|observer| observer.clone());
            if let Some(observer) = observer
                && let (Ok(guild_id), Ok(player_id)) =
                    (u64::try_from(scope.guild_id.0), u64::try_from(user_id.0))
                && let Err(error) = observer
                    .gamba_spectator(LobbyGambaSpectator {
                        guild_id,
                        player_id,
                        player_display_name: display_name,
                        channel_id: event.channel_id,
                    })
                    .await
            {
                debug!(%error, "gamba spectator Neon hook failed");
            }
            return Ok(());
        }
        Ok(())
    }
}

impl LobbyRawReactionObserver {
    async fn resolve_actor_display_name(&self, event: &RawReactionEvent) -> Option<String> {
        let player_id = i64::try_from(event.user_id).ok()?;
        let names =
            resolve_guild_player_names(self.state.transport.as_ref(), event.guild_id, &[player_id])
                .await;
        if names.contains(player_id) {
            Some(names.resolve(player_id))
        } else {
            event
                .actor_display_name
                .as_deref()
                .and_then(readable_player_name)
                .map(str::to_owned)
        }
    }
}

#[cfg(all(test, feature = "runtime-test-dig"))]
#[path = "lobby_provider/tests.rs"]
mod tests;
