//! Standalone `/bait` slash command, trap/callout/bounty button handlers,
//! abuse-prevention cooldowns, and lobby shuffle/reset escrow settlement.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use cama_app::ai_services::PlayerContextPort;
use cama_app::lobby_bait::{
    BAIT_LLM_BUDGET_SECONDS, BAIT_LOBBY_COOLDOWN_SECONDS, BAIT_MAX_ACTIVE_BOUNTIES_PER_LOBBY,
    BAIT_MAX_ACTIVE_BOUNTIES_PER_POSTER, BAIT_MAX_BOUNTY, BAIT_MIN_BOUNTY,
    BAIT_TARGET_COOLDOWN_SECONDS, BAIT_USER_COOLDOWN_SECONDS, BaitLobbyFacts, BaitMode,
    BaitTargetFacts, LobbyBaitGenerator,
};
use cama_app::lobby_service::{LobbyModerationPort, LobbyScope, LobbySnapshot};
use cama_db::lobby_bait_repository::{
    BaitDuckOutcome, CreateLobbyBaitRequest, LobbyBaitRecord, LobbyBaitRepositoryError,
    LobbyBaitStatus, SettledLobbyBait,
};
use cama_domain::clock::{unix_now, unix_now_precise};
use cama_domain::dota_lobby::{AMBIGUOUS_LOBBY_MESSAGE, LobbyKind, is_lowskill_eligible};
use cama_domain::formatting::{escape_discord_text, format_duration_short};
use cama_domain::guild::{GuildId as AppGuildId, UserId as AppUserId};
use tracing::{debug, warn};

use crate::blocking::{blocking, offload};
use crate::discord_transport::{DiscordMessage, resolve_guild_player_names};
use crate::option_ext::{integer_option, lobby_choice_option, selected_lobby, user_option};
use crate::registration::{
    CommandOptionKind, CommandOptionSpec, CommandSpec, InteractionActionRow, InteractionButton,
    InteractionButtonStyle, InteractionEmbed, InteractionHandlerError, InteractionResponder,
    InteractionResponse,
};
use crate::replies::{followup_ephemeral, respond_ephemeral};

use super::{
    CommandContext, LobbyInteractionHandler, LobbyJoiner, LobbyRuntimeState, SeatOutcome,
    SqliteLobbyModeration, guild_channel, to_u64,
};

pub(super) const LOBBY_BAIT_BUTTON_PREFIX: &str = "lobby_bait:";
/// How long a bait catch announcement stays in the channel before auto-deleting.
pub(super) const BAIT_CATCH_MESSAGE_LIFETIME: Duration = Duration::from_secs(60);

const BAIT_USER_COOLDOWN_SCOPE: &str = "lobby-bait:user";
const BAIT_TARGET_COOLDOWN_SCOPE: &str = "lobby-bait:target";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BaitButtonAction {
    Join,
    Duck,
}

pub(super) fn bait_command_spec(
    handler: Arc<dyn crate::registration::InteractionHandler>,
) -> CommandSpec {
    CommandSpec {
        name: "bait".to_owned(),
        description: "Post a shameless call-to-action to bait players into an open lobby"
            .to_owned(),
        options: vec![
            CommandOptionSpec::new(
                "user",
                "Optional player to call out (or reserve a bounty for)",
                CommandOptionKind::User,
            ),
            CommandOptionSpec::new(
                "bounty",
                "Optional jopacoin bribe paid when a baited player joins and the lobby shuffles",
                CommandOptionKind::Integer,
            )
            .integer_range(BAIT_MIN_BOUNTY, BAIT_MAX_BOUNTY),
            lobby_choice_option(
                "Lobby to bait players into (defaults to your lobby or the only open one)",
            ),
        ],
        handler,
    }
}

fn bait_join_button_id(bait_id: i64) -> String {
    format!("{LOBBY_BAIT_BUTTON_PREFIX}join:{bait_id}")
}

fn bait_duck_button_id(bait_id: i64) -> String {
    format!("{LOBBY_BAIT_BUTTON_PREFIX}duck:{bait_id}")
}

fn parse_bait_button_id(custom_id: &str) -> Option<(BaitButtonAction, i64)> {
    let rest = custom_id.strip_prefix(LOBBY_BAIT_BUTTON_PREFIX)?;
    let (action, id_raw) = rest.split_once(':')?;
    let action = match action {
        "join" => BaitButtonAction::Join,
        "duck" => BaitButtonAction::Duck,
        _ => return None,
    };
    let bait_id = id_raw.parse::<i64>().ok()?;
    Some((action, bait_id))
}

#[derive(Clone, Debug)]
struct BaitCooldownClaim {
    scope: String,
    guild_id: i64,
    key: i64,
    at: f64,
}

struct BaitCooldownLease {
    state: Arc<LobbyRuntimeState>,
    claims: Vec<BaitCooldownClaim>,
}

impl BaitCooldownLease {
    fn new(state: Arc<LobbyRuntimeState>) -> Self {
        Self {
            state,
            claims: Vec::new(),
        }
    }

    fn claim(
        &mut self,
        scope: String,
        guild_id: i64,
        key: i64,
        window_seconds: u64,
    ) -> Result<Option<u64>, String> {
        let at = unix_now_precise();
        let decision = self
            .state
            .bait_rate_limiter
            .lock()
            .map_err(|_| "lobby bait rate-limit lock was poisoned".to_owned())?
            .check_at(at, &scope, guild_id, key, 1, window_seconds);
        if decision.allowed {
            self.claims.push(BaitCooldownClaim {
                scope,
                guild_id,
                key,
                at,
            });
            Ok(None)
        } else {
            Ok(Some(decision.retry_after_seconds.max(1)))
        }
    }

    fn commit(mut self) {
        self.claims.clear();
    }
}

impl Drop for BaitCooldownLease {
    fn drop(&mut self) {
        if self.claims.is_empty() {
            return;
        }
        if let Ok(mut limiter) = self.state.bait_rate_limiter.lock() {
            for claim in self.claims.drain(..) {
                limiter.refund_at(claim.at, &claim.scope, claim.guild_id, claim.key);
            }
        }
    }
}

impl LobbyInteractionHandler {
    pub(super) async fn handle_bait(
        &self,
        command: CommandContext,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        // Keep the command response ephemeral so curfew, suspension, balance,
        // loan, and cooldown refusals stay private and trap cards post cleanly.
        responder.defer(true).await?;
        let Some((guild_id, channel_id)) = guild_channel(&command) else {
            return followup_ephemeral(&responder, "This command can only be used in a server.")
                .await;
        };
        let target_option = user_option(&command.options, "user")?;
        let bounty_option = integer_option(&command.options, "bounty");
        let explicit_lobby = selected_lobby(&command.options)?;

        if let Some(bounty) = bounty_option
            && !(BAIT_MIN_BOUNTY..=BAIT_MAX_BOUNTY).contains(&bounty)
        {
            return followup_ephemeral(
                &responder,
                &format!(
                    "❌ Bounty must be between **{BAIT_MIN_BOUNTY}** and **{BAIT_MAX_BOUNTY}** jopacoin."
                ),
            )
            .await;
        }

        let Some(_invoker_player) = self
            .require_registered_player(command.user_id, guild_id, &responder)
            .await?
        else {
            return Ok(());
        };

        let kind = match self.select_bait_lobby(command.user_id, guild_id, explicit_lobby) {
            Ok(kind) => kind,
            Err(message) => return followup_ephemeral(&responder, &message).await,
        };
        let scope = LobbyScope::new(guild_id, kind);
        let Some(lobby) = self.state.service.get_lobby(scope) else {
            return followup_ephemeral(
                &responder,
                &format!(
                    "❌ No active {} lobby right now. Use `/lobby` to open one first.",
                    kind.label()
                ),
            )
            .await;
        };
        if lobby.players.len() >= self.state.config.max_players {
            return followup_ephemeral(
                &responder,
                &format!("⚠️ {} is already completely full!", kind.label()),
            )
            .await;
        }

        if self.player_is_restricted(command.user_id, scope).await? {
            return followup_ephemeral(
                &responder,
                "❌ You cannot cast lobby bait while restricted from queuing.",
            )
            .await;
        }

        let mut validated_target: Option<(AppUserId, u64, String)> = None;
        if let Some(target) = target_option {
            if target.id == command.user_id.0 {
                return followup_ephemeral(&responder, "❌ You can't bait yourself.").await;
            }
            if target.is_bot == Some(true) {
                return followup_ephemeral(&responder, "❌ Bots can't queue for Dota.").await;
            }
            let target_user_id = AppUserId(target.id);
            let target_name = self
                .state
                .render_player_name(guild_id, target_user_id, target.display_name.as_deref())
                .await;
            if lobby.players.contains(&target_user_id) {
                return followup_ephemeral(
                    &responder,
                    &format!(
                        "⚠️ **{}** is already in {}!",
                        escape_discord_text(&target_name),
                        kind.label()
                    ),
                )
                .await;
            }
            let Some(target_player) = self
                .load_player(target_user_id, guild_id)
                .await?
                .filter(cama_domain::player::Player::has_dota_rating)
            else {
                return followup_ephemeral(
                    &responder,
                    &format!(
                        "❌ **{}** isn't registered yet, so they can't be baited into a lobby.",
                        escape_discord_text(&target_name)
                    ),
                )
                .await;
            };
            if kind == LobbyKind::LowSkill && !is_lowskill_eligible(target_player.glicko_rating) {
                return followup_ephemeral(
                    &responder,
                    &format!(
                        "❌ **{}** isn't eligible for {}.",
                        escape_discord_text(&target_name),
                        kind.label()
                    ),
                )
                .await;
            }
            if self
                .active_curfew_window(scope, target_user_id)
                .await?
                .is_some()
            {
                return followup_ephemeral(
                    &responder,
                    &format!(
                        "❌ **{}** is in an active curfew window and can't be baited right now.",
                        escape_discord_text(&target_name)
                    ),
                )
                .await;
            }
            if self.player_is_restricted(target_user_id, scope).await? {
                return followup_ephemeral(
                    &responder,
                    &format!(
                        "❌ **{}** is currently restricted from queuing and can't be baited.",
                        escape_discord_text(&target_name)
                    ),
                )
                .await;
            }
            validated_target = Some((target_user_id, target.raw_id, target_name));
        }

        // Abuse-prevention cooldowns: per-target, per-user, and per-lobby.
        let mut cooldowns = BaitCooldownLease::new(Arc::clone(&self.state));
        if let Some((target_id, _, ref target_name)) = validated_target
            && let Some(retry_after) = cooldowns.claim(
                BAIT_TARGET_COOLDOWN_SCOPE.to_owned(),
                guild_id.0,
                target_id.0,
                BAIT_TARGET_COOLDOWN_SECONDS,
            )?
        {
            return followup_ephemeral(
                &responder,
                &format!(
                    "⏳ **{}** was already baited recently. Give them {} to recover.",
                    escape_discord_text(target_name),
                    format_duration_short(retry_after as f64)
                ),
            )
            .await;
        }
        if let Some(retry_after) = cooldowns.claim(
            BAIT_USER_COOLDOWN_SCOPE.to_owned(),
            guild_id.0,
            command.user_id.0,
            BAIT_USER_COOLDOWN_SECONDS,
        )? {
            return followup_ephemeral(
                &responder,
                &format!(
                    "⏳ Easy there, master baiter — try again in {}.",
                    format_duration_short(retry_after as f64)
                ),
            )
            .await;
        }
        let lobby_cooldown_scope = format!("lobby-bait:lobby:{}", kind.as_str());
        if let Some(retry_after) = cooldowns.claim(
            lobby_cooldown_scope,
            guild_id.0,
            0,
            BAIT_LOBBY_COOLDOWN_SECONDS,
        )? {
            return followup_ephemeral(
                &responder,
                &format!(
                    "⏳ {} was just baited. Wait {} before casting again.",
                    kind.label(),
                    format_duration_short(retry_after as f64)
                ),
            )
            .await;
        }

        let invoker_name = self
            .state
            .render_player_name(guild_id, command.user_id, Some(&command.user_display_name))
            .await;
        let queued_ids: Vec<i64> = lobby.players.iter().take(5).map(|id| id.0).collect();
        let queued_directory = resolve_guild_player_names(
            self.state.transport.as_ref(),
            u64::try_from(guild_id.0).ok().filter(|id| *id != 0),
            &queued_ids,
        )
        .await;
        let queued_names: Vec<String> = queued_ids
            .iter()
            .filter_map(|id| queued_directory.cached_name(*id))
            .collect();

        let previews = self.state.first_game_previews.clone();
        let first_game_pool_jc = blocking("bait first game pool", move || {
            let game_date = cama_domain::game_date::get_game_date();
            Ok::<_, String>(
                previews
                    .load(guild_id, &game_date)
                    .map(|p| match kind {
                        LobbyKind::Open => p.open,
                        LobbyKind::LowSkill => p.low_skill,
                    })
                    .unwrap_or(0),
            )
        })
        .await
        .unwrap_or(0);

        let target_facts = if let Some((target_id, _, ref target_name)) = validated_target {
            let player_context_port = Arc::clone(&self.state.player_context);
            let ctx = blocking("bait target context", move || {
                Ok::<_, String>(
                    player_context_port
                        .player_context(target_id.0, Some(guild_id.0))
                        .ok()
                        .flatten(),
                )
            })
            .await
            .ok()
            .flatten();
            Some(BaitTargetFacts {
                display_name: target_name.clone(),
                player_context: ctx,
            })
        } else {
            None
        };

        let mode = match (bounty_option, target_facts) {
            (Some(amount), target) => BaitMode::Bounty { amount, target },
            (None, Some(target)) => BaitMode::Callout { target },
            (None, None) => BaitMode::Trap,
        };
        let facts = BaitLobbyFacts {
            lobby: kind,
            players_in: lobby.players.len(),
            ready_threshold: self.state.config.ready_threshold,
            max_players: self.state.config.max_players,
            queued_names,
            invoker_name: invoker_name.clone(),
            first_game_pool_jc,
        };

        let now = unix_now();
        let seed = (now.unsigned_abs())
            .wrapping_mul(31)
            .wrapping_add(command.user_id.0.unsigned_abs())
            .wrapping_add(lobby.players.len() as u64);
        let generator = self
            .state
            .bait_generator
            .read()
            .map(|guard| Arc::clone(&guard))
            .unwrap_or_else(|_| Arc::new(LobbyBaitGenerator::new(None)));
        let mode_for_llm = mode.clone();
        let facts_for_llm = facts.clone();
        let generated = match tokio::time::timeout(
            Duration::from_secs(BAIT_LLM_BUDGET_SECONDS),
            tokio::task::spawn_blocking(move || {
                generator.generate(&mode_for_llm, &facts_for_llm, seed)
            }),
        )
        .await
        {
            Ok(Ok(bait)) => bait,
            _ => LobbyBaitGenerator::new(None).generate(&mode, &facts, seed),
        };

        let scope_lock = self.state.commands.scope_operation_lock(scope);
        let scope_guard = scope_lock.lock().await;
        let Some(live_lobby) = self.state.service.get_lobby(scope) else {
            return followup_ephemeral(
                &responder,
                &format!(
                    "❌ No active {} lobby right now. Use `/lobby` to open one first.",
                    kind.label()
                ),
            )
            .await;
        };
        if live_lobby.players.len() >= self.state.config.max_players {
            return followup_ephemeral(
                &responder,
                &format!("⚠️ {} is already completely full!", kind.label()),
            )
            .await;
        }
        if live_lobby.message_ids.message_id != lobby.message_ids.message_id {
            return followup_ephemeral(
                &responder,
                &format!(
                    "❌ The {} lobby changed while casting bait. Please try again.",
                    kind.label()
                ),
            )
            .await;
        }

        let create_request = CreateLobbyBaitRequest {
            guild_id: Some(guild_id.0),
            lobby_kind: kind,
            lobby_message_id: live_lobby.message_ids.message_id.map(|id| id.0),
            channel_id: channel_id.0,
            poster_id: command.user_id.0,
            target_id: validated_target.as_ref().map(|(id, _, _)| id.0),
            bounty_amount: bounty_option.unwrap_or(0),
            headline: generated.headline,
            body: generated.body,
            button_label: generated.button_label,
            duck_label: generated.duck_label,
            embed_color: generated.embed_color,
            max_active_bounties_per_poster: BAIT_MAX_ACTIVE_BOUNTIES_PER_POSTER,
            max_active_bounties_per_lobby: BAIT_MAX_ACTIVE_BOUNTIES_PER_LOBBY,
            created_at: now,
        };
        let baits = self.state.baits.clone();
        let created_result = offload("create lobby bait", move || {
            baits.create_bait(&create_request)
        })
        .await?;
        drop(scope_guard);
        let created = match created_result {
            Ok(record) => record,
            Err(error) => {
                let message = match error {
                    LobbyBaitRepositoryError::InsufficientBalance {
                        required,
                        available,
                    } => format!(
                        "❌ Insufficient balance. You need **{required}** jopacoin, but only have **{available}**."
                    ),
                    LobbyBaitRepositoryError::OutstandingLoan { outstanding_total } => format!(
                        "❌ You can't post a bait bounty while you have an outstanding loan (**{outstanding_total}** jopacoin)."
                    ),
                    LobbyBaitRepositoryError::PosterBountyCapReached { limit } => format!(
                        "❌ You already have {limit} active bounty on {}.",
                        kind.label()
                    ),
                    LobbyBaitRepositoryError::LobbyBountyCapReached { limit } => format!(
                        "❌ {} already has the maximum of {limit} active bounties.",
                        kind.label()
                    ),
                    other => format!("❌ Could not cast bait: {other}"),
                };
                return followup_ephemeral(&responder, &message).await;
            }
        };

        let footer = initial_bait_footer(
            &created,
            &invoker_name,
            validated_target.as_ref().map(|(_, _, name)| name.as_str()),
            &lobby,
            self.state.config.ready_threshold,
        );
        let response = render_bait_response(
            &created,
            validated_target.as_ref().map(|(_, raw_id, _)| *raw_id),
            footer.as_deref(),
            false,
        );
        let discord_message = match validated_target {
            Some((_, raw_id, _)) => DiscordMessage::mentioning(response, BTreeSet::from([raw_id])),
            None => DiscordMessage::silent(response),
        };
        let target_channel = to_u64(channel_id.0)?;
        let receipt = match self
            .state
            .transport
            .send_message(target_channel, discord_message)
            .await
        {
            Ok(receipt) => receipt,
            Err(error) => {
                let baits = self.state.baits.clone();
                let bait_id = created.bait_id;
                if let Err(refund_error) = blocking("refund unsent lobby bait", move || {
                    baits.cancel_unsent_bait(bait_id, unix_now())
                })
                .await
                {
                    tracing::warn!(
                        bait_id,
                        error = %refund_error,
                        "failed to refund unsent lobby bait after send error"
                    );
                }
                return Err(error.into());
            }
        };

        if created.bounty_amount > 0
            && let Ok(mut initial) = self.state.bait_initial_players.lock()
        {
            initial.insert(
                created.bait_id,
                live_lobby.players.iter().map(|id| id.0).collect(),
            );
        }

        let baits = self.state.baits.clone();
        let bait_id = created.bait_id;
        let saved_channel = i64::try_from(receipt.channel_id).unwrap_or(channel_id.0);
        let saved_message = i64::try_from(receipt.message_id).unwrap_or_default();
        if let Err(error) = blocking("attach lobby bait message", move || {
            baits.attach_message(bait_id, saved_channel, saved_message)
        })
        .await
        {
            warn!(%error, bait_id, "could not attach Discord message id to lobby bait");
        }

        cooldowns.commit();
        let confirmation = if created.bounty_amount > 0 {
            format!(
                "🪝 Bait cast with **{} jopacoin** escrowed! Pays out when {} shuffles, or refunds automatically on reset.",
                created.bounty_amount,
                kind.label()
            )
        } else {
            "🪝 Bait cast!".to_owned()
        };
        followup_ephemeral(&responder, &confirmation).await
    }

    pub(super) async fn handle_bait_button(
        &self,
        custom_id: &str,
        guild_id: Option<u64>,
        user_id: u64,
        user_display_name: &str,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        let Some((action, bait_id)) = parse_bait_button_id(custom_id) else {
            return Err(format!("unexpected lobby bait component {custom_id}").into());
        };
        let Some(request_guild_id) = guild_id.and_then(|id| i64::try_from(id).ok()) else {
            return respond_ephemeral(&responder, "This button can only be used in a server.")
                .await;
        };
        let player_id = AppUserId(i64::try_from(user_id).map_err(|_| {
            InteractionHandlerError::Transformer {
                value: user_id.to_string(),
            }
        })?);
        responder.defer(true).await?;

        let baits = self.state.baits.clone();
        let Some(bait) = blocking("load lobby bait", move || baits.get_bait(bait_id)).await? else {
            return followup_ephemeral(&responder, "This bait is no longer active.").await;
        };
        if bait.guild_id != request_guild_id {
            return followup_ephemeral(&responder, "This bait belongs to another server.").await;
        }
        let scope = LobbyScope::new(AppGuildId(bait.guild_id), bait.lobby_kind);

        match action {
            BaitButtonAction::Duck => {
                self.handle_bait_duck(bait, scope, player_id, user_display_name, responder)
                    .await
            }
            BaitButtonAction::Join => {
                self.handle_bait_join(bait, scope, player_id, user_display_name, responder)
                    .await
            }
        }
    }

    async fn handle_bait_duck(
        &self,
        bait: LobbyBaitRecord,
        scope: LobbyScope,
        player_id: AppUserId,
        user_display_name: &str,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        let current_lobby = self.state.service.get_lobby(scope);
        if !bait.status.is_active() || is_stale_bait(&bait, current_lobby.as_ref()) {
            return followup_ephemeral(&responder, "This bait belongs to an older lobby.").await;
        }
        let baits = self.state.baits.clone();
        let bait_id = bait.bait_id;
        let outcome = blocking("record lobby bait duck", move || {
            baits.record_duck(bait_id, player_id.0, unix_now())
        })
        .await?;
        match outcome {
            BaitDuckOutcome::NotTarget => {
                followup_ephemeral(
                    &responder,
                    "Only the called-out player can file this cowardice form.",
                )
                .await
            }
            BaitDuckOutcome::AlreadyDucked => {
                followup_ephemeral(&responder, "You already filed your cowardice paperwork.").await
            }
            BaitDuckOutcome::NotActive | BaitDuckOutcome::NotFound => {
                followup_ephemeral(&responder, "This bait is no longer active.").await
            }
            BaitDuckOutcome::Ducked(updated) => {
                let target_name = self
                    .state
                    .render_player_name(scope.guild_id, player_id, Some(user_display_name))
                    .await;
                let footer = format!("🐔 {} officially ducked", escape_discord_text(&target_name));
                self.state
                    .best_effort_edit_bait_card(&updated, Some(&footer), false)
                    .await;
                let generator = self
                    .state
                    .bait_generator
                    .read()
                    .map(|guard| Arc::clone(&guard))
                    .unwrap_or_else(|_| Arc::new(LobbyBaitGenerator::new(None)));
                let roast = generator.duck_roast(
                    &target_name,
                    bait.lobby_kind,
                    (unix_now().unsigned_abs()).wrapping_add(bait.bait_id.unsigned_abs()),
                );
                if let Ok(channel_id) = to_u64(updated.channel_id)
                    && let Err(error) = self
                        .state
                        .transport
                        .send_message(
                            channel_id,
                            DiscordMessage::silent(InteractionResponse::message(roast)),
                        )
                        .await
                {
                    warn!(%error, bait_id = updated.bait_id, "could not send duck roast");
                }
                Ok(())
            }
        }
    }

    async fn handle_bait_join(
        &self,
        bait: LobbyBaitRecord,
        scope: LobbyScope,
        player_id: AppUserId,
        user_display_name: &str,
        responder: Arc<dyn InteractionResponder>,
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

        let current_lobby = self.state.service.get_lobby(scope);
        if !bait.status.is_active() || is_stale_bait(&bait, current_lobby.as_ref()) {
            return followup_ephemeral(&responder, "This bait belongs to an older lobby.").await;
        }
        if current_lobby
            .as_ref()
            .is_some_and(|lobby| lobby.players.contains(&player_id))
        {
            return followup_ephemeral(
                &responder,
                &format!("⚠️ You're already in {}!", scope.kind.label()),
            )
            .await;
        }

        match self.seat_registered_player(scope, &joiner, None).await? {
            SeatOutcome::Refused { warning, .. } => followup_ephemeral(&responder, &warning).await,
            SeatOutcome::Joined { event } => {
                let updated_lobby = self.state.service.get_lobby(scope);
                let current_players: BTreeSet<i64> = updated_lobby
                    .as_ref()
                    .map(|lobby| lobby.players.iter().map(|id| id.0).collect())
                    .unwrap_or_default();
                let bait_id = bait.bait_id;
                let was_initial_player =
                    self.state
                        .bait_initial_players
                        .lock()
                        .ok()
                        .is_some_and(|map| {
                            map.get(&bait_id)
                                .is_some_and(|initial| initial.contains(&player_id.0))
                        });
                let baits = self.state.baits.clone();
                let catch = blocking("record lobby bait catch", move || {
                    baits.record_catch(
                        bait_id,
                        player_id.0,
                        &current_players,
                        !was_initial_player,
                        unix_now(),
                    )
                })
                .await;

                match catch {
                    Ok(catch) if catch.is_new_catch => {
                        let clicker_name = self
                            .state
                            .render_player_name(scope.guild_id, player_id, Some(user_display_name))
                            .await;
                        let count = updated_lobby
                            .as_ref()
                            .map_or(0, |lobby| lobby.players.len());
                        let ready = self.state.config.ready_threshold;

                        let footer = if catch.claimed_bounty {
                            format!(
                                "💰 {} JC claimed by {} • Pays out on shuffle",
                                catch.bait.bounty_amount,
                                escape_discord_text(&clicker_name)
                            )
                        } else if catch.bait.bounty_amount > 0 {
                            if let Some(claimer_id) = catch.bait.claimed_by {
                                let claimer_name = self
                                    .state
                                    .render_player_name(scope.guild_id, AppUserId(claimer_id), None)
                                    .await;
                                format!(
                                    "💰 {} JC claimed by {} • 🪝 Caught: {}",
                                    catch.bait.bounty_amount,
                                    escape_discord_text(&claimer_name),
                                    catch.bait.caught_count
                                )
                            } else {
                                format!(
                                    "💰 {} JC still up for grabs • 🪝 Caught: {}",
                                    catch.bait.bounty_amount, catch.bait.caught_count
                                )
                            }
                        } else {
                            format!("🪝 Caught: {}", catch.bait.caught_count)
                        };
                        self.state
                            .best_effort_edit_bait_card(&catch.bait, Some(&footer), false)
                            .await;

                        let safe_clicker = escape_discord_text(&clicker_name);
                        let safe_label = escape_discord_text(&catch.bait.button_label);
                        let announcement = if catch.claimed_bounty {
                            format!(
                                "🪝 **{safe_clicker}** took the **{} jopacoin** bait and joined {} ({count}/{ready})! Payout settles on shuffle.",
                                catch.bait.bounty_amount,
                                scope.kind.label()
                            )
                        } else if catch.bait.bounty_amount > 0 && was_initial_player {
                            format!(
                                "🪝 **{safe_clicker}** rejoined {} ({count}/{ready}) — nice try, but players already in the lobby can't snipe the **{} JC** bounty!",
                                scope.kind.label(),
                                catch.bait.bounty_amount
                            )
                        } else if catch.bait.bounty_amount > 0
                            && catch
                                .bait
                                .target_id
                                .is_some_and(|target| target != player_id.0)
                        {
                            format!(
                                "🪝 **{safe_clicker}** clicked \"{safe_label}\" and joined {} ({count}/{ready})! (The **{} JC** bounty is still reserved for the target.)",
                                scope.kind.label(),
                                catch.bait.bounty_amount
                            )
                        } else {
                            format!(
                                "🪝 **{safe_clicker}** took the bait (\"{safe_label}\") and joined {} ({count}/{ready})!",
                                scope.kind.label()
                            )
                        };
                        if let Ok(channel_id) = to_u64(catch.bait.channel_id) {
                            match self
                                .state
                                .transport
                                .send_message(
                                    channel_id,
                                    DiscordMessage::silent(InteractionResponse::message(
                                        announcement,
                                    )),
                                )
                                .await
                            {
                                Ok(receipt) => {
                                    let transport = Arc::clone(&self.state.transport);
                                    tokio::spawn(async move {
                                        tokio::time::sleep(BAIT_CATCH_MESSAGE_LIFETIME).await;
                                        if let Err(error) = transport
                                            .delete_message(receipt.channel_id, receipt.message_id)
                                            .await
                                        {
                                            debug!(
                                                %error,
                                                bait_id,
                                                "could not delete expired bait catch announcement"
                                            );
                                        }
                                    });
                                }
                                Err(error) => {
                                    warn!(
                                        %error,
                                        bait_id,
                                        "could not send bait catch announcement"
                                    );
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        warn!(%error, bait_id, "could not record lobby bait catch");
                    }
                }

                if let Some(event) = event {
                    self.best_effort_explicit_lobby_join_neon(event).await;
                }
                Ok(())
            }
        }
    }

    fn select_bait_lobby(
        &self,
        player_id: AppUserId,
        guild_id: AppGuildId,
        explicit: Option<LobbyKind>,
    ) -> Result<LobbyKind, String> {
        if let Some(kind) = explicit {
            return Ok(kind);
        }
        let memberships = self
            .state
            .service
            .get_lobby_kinds_for_player(player_id, guild_id);
        match memberships.as_slice() {
            [only] => return Ok(*only),
            [_, ..] => return Err(AMBIGUOUS_LOBBY_MESSAGE.to_owned()),
            [] => {}
        }
        let open_in_guild: Vec<LobbyKind> = LobbyKind::ALL
            .into_iter()
            .filter(|kind| {
                self.state
                    .service
                    .get_lobby(LobbyScope::new(guild_id, *kind))
                    .is_some()
            })
            .collect();
        match open_in_guild.as_slice() {
            [only] => Ok(*only),
            [_, ..] => Err(AMBIGUOUS_LOBBY_MESSAGE.to_owned()),
            [] => Err("❌ No active lobby right now. Use `/lobby` to open one first.".to_owned()),
        }
    }

    async fn player_is_restricted(
        &self,
        player_id: AppUserId,
        scope: LobbyScope,
    ) -> Result<bool, InteractionHandlerError> {
        let moderation = self.state.bait_moderation.clone();
        let restricted = blocking("bait restriction check", move || {
            moderation.active_suspension(player_id, scope, unix_now())
        })
        .await?;
        Ok(restricted.is_some())
    }
}

impl LobbyRuntimeState {
    pub(super) async fn settle_baits_after_shuffle(
        &self,
        scope: LobbyScope,
        lobby_players: &BTreeSet<i64>,
        notice_channel: Option<u64>,
    ) {
        let baits = self.baits.clone();
        let players = lobby_players.clone();
        let settled = match blocking("settle lobby baits on shuffle", move || {
            baits.settle_for_shuffle(Some(scope.guild_id.0), scope.kind, &players, unix_now())
        })
        .await
        {
            Ok(settled) => settled,
            Err(error) => {
                warn!(%error, ?scope, "failed to settle lobby baits on shuffle");
                return;
            }
        };
        self.publish_settled_baits(scope, settled, "Lobby shuffled", notice_channel)
            .await;
    }

    pub(super) async fn refund_baits_after_reset(
        &self,
        scope: LobbyScope,
        notice_channel: Option<u64>,
    ) {
        let baits = self.baits.clone();
        let settled = match blocking("refund lobby baits on reset", move || {
            baits.refund_for_reset(Some(scope.guild_id.0), scope.kind, unix_now())
        })
        .await
        {
            Ok(settled) => settled,
            Err(error) => {
                warn!(%error, ?scope, "failed to refund lobby baits on reset");
                return;
            }
        };
        self.publish_settled_baits(scope, settled, "Lobby reset", notice_channel)
            .await;
    }

    pub(super) async fn refund_orphaned_baits_for_guild(
        &self,
        guild_id: AppGuildId,
        open_kinds: &BTreeSet<LobbyKind>,
    ) {
        let baits = self.baits.clone();
        let kinds = open_kinds.clone();
        let settled = match blocking("refund orphaned lobby baits", move || {
            baits.refund_orphaned_for_guild(Some(guild_id.0), &kinds, unix_now())
        })
        .await
        {
            Ok(settled) => settled,
            Err(error) => {
                warn!(%error, guild_id = guild_id.0, "failed to refund orphaned lobby baits");
                return;
            }
        };
        for item in settled {
            let scope = LobbyScope::new(guild_id, item.bait.lobby_kind);
            self.publish_settled_baits(scope, vec![item], "Lobby closed", None)
                .await;
        }
    }

    async fn publish_settled_baits(
        &self,
        scope: LobbyScope,
        settled: Vec<SettledLobbyBait>,
        reason: &str,
        notice_channel: Option<u64>,
    ) {
        let mut payout_lines = Vec::new();
        for item in settled {
            if let Ok(mut initial) = self.bait_initial_players.lock() {
                initial.remove(&item.bait.bait_id);
            }
            let footer = match (item.bait.status, item.recipient_id) {
                (LobbyBaitStatus::Paid, Some(recipient)) => {
                    let name = self
                        .render_player_name(scope.guild_id, AppUserId(recipient), None)
                        .await;
                    let safe_name = escape_discord_text(&name);
                    payout_lines.push(format!(
                        "💰 **{safe_name}** collected **{} jopacoin** in lobby bait bounty!",
                        item.bait.bounty_amount
                    ));
                    format!(
                        "✅ {reason} — {} JC paid to {safe_name}",
                        item.bait.bounty_amount
                    )
                }
                (LobbyBaitStatus::Refunded, Some(poster)) => {
                    let name = self
                        .render_player_name(scope.guild_id, AppUserId(poster), None)
                        .await;
                    let safe_name = escape_discord_text(&name);
                    format!(
                        "↩️ {reason} — {} JC refunded to {safe_name}",
                        item.bait.bounty_amount
                    )
                }
                _ => format!("✅ {reason} — bait closed"),
            };
            self.best_effort_edit_bait_card(&item.bait, Some(&footer), true)
                .await;
        }
        if !payout_lines.is_empty()
            && let Some(channel_id) = notice_channel
            && let Err(error) = self
                .transport
                .send_message(
                    channel_id,
                    DiscordMessage::silent(InteractionResponse::message(payout_lines.join("\n"))),
                )
                .await
        {
            warn!(%error, ?scope, "could not send lobby bait bounty payout notice");
        }
    }

    async fn best_effort_edit_bait_card(
        &self,
        bait: &LobbyBaitRecord,
        footer: Option<&str>,
        disabled: bool,
    ) {
        let (Ok(channel_id), Some(Ok(message_id))) =
            (to_u64(bait.channel_id), bait.message_id.map(to_u64))
        else {
            return;
        };
        let response = render_bait_response(bait, None, footer, disabled);
        if let Err(error) = self
            .transport
            .edit_message(
                channel_id,
                message_id,
                DiscordMessage::silent(response).preserving_content(),
            )
            .await
        {
            warn!(%error, bait_id = bait.bait_id, "could not update lobby bait card");
        }
    }
}

fn is_stale_bait(bait: &LobbyBaitRecord, lobby: Option<&LobbySnapshot>) -> bool {
    let Some(lobby) = lobby else {
        return true;
    };
    bait.lobby_message_id.is_some()
        && lobby.message_ids.message_id.map(|id| id.0) != bait.lobby_message_id
}

fn initial_bait_footer(
    bait: &LobbyBaitRecord,
    poster_name: &str,
    target_name: Option<&str>,
    lobby: &LobbySnapshot,
    ready_threshold: usize,
) -> Option<String> {
    if bait.bounty_amount > 0 {
        if let Some(target_name) = target_name {
            Some(format!(
                "💰 {} JC reserved for {} • Pays out on shuffle • {} ({}/{})",
                bait.bounty_amount,
                escape_discord_text(target_name),
                bait.lobby_kind.label(),
                lobby.players.len(),
                ready_threshold
            ))
        } else {
            Some(format!(
                "💰 {} JC escrowed by {} • Pays out on shuffle • {} ({}/{})",
                bait.bounty_amount,
                escape_discord_text(poster_name),
                bait.lobby_kind.label(),
                lobby.players.len(),
                ready_threshold
            ))
        }
    } else if target_name.is_some() {
        Some(format!(
            "🎯 {} ({}/{})",
            bait.lobby_kind.label(),
            lobby.players.len(),
            ready_threshold
        ))
    } else {
        // Pure clickbait trap: no disclaimer on what the join button does.
        None
    }
}

fn render_bait_response(
    bait: &LobbyBaitRecord,
    ping_target: Option<u64>,
    footer: Option<&str>,
    disabled: bool,
) -> InteractionResponse {
    let mut embed = InteractionEmbed::titled(&bait.headline)
        .description(&bait.body)
        .color(bait.embed_color);
    if let Some(footer) = footer {
        embed = embed.footer(footer);
    }

    let mut buttons = vec![
        InteractionButton::new(bait_join_button_id(bait.bait_id), &bait.button_label)
            .style(InteractionButtonStyle::Success)
            .disabled(disabled),
    ];
    if let Some(duck_label) = &bait.duck_label {
        buttons.push(
            InteractionButton::new(bait_duck_button_id(bait.bait_id), duck_label)
                .style(InteractionButtonStyle::Secondary)
                .disabled(disabled || bait.ducked_at.is_some()),
        );
    }

    let content = ping_target
        .map(|user_id| format!("<@{user_id}>"))
        .unwrap_or_default();
    let mut response = InteractionResponse::message(content)
        .embed(embed)
        .action_row(InteractionActionRow::buttons(buttons));
    if let Some(user_id) = ping_target {
        response = response.with_user_mentions([user_id]);
    }
    response
}

/// Build the moderation adapter for `/bait` restriction checks.
pub(super) fn bait_moderation(path: &std::path::Path) -> Arc<SqliteLobbyModeration> {
    Arc::new(SqliteLobbyModeration::new(path))
}
