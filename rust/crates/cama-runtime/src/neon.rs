//! Neon delivery. Every feature posts through one [`NeonDesk`], so a player
//! waits out one cooldown however many commands they use.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cama_app::ai_services::AIService;
use cama_app::neon_degen::{NeonConfig, NeonDegenService, NeonResult};
use cama_db::neon_events::NeonEventRepository;
use tracing::{debug, warn};

use crate::discord_transport::{
    DiscordGuildPlayerNameResolver, DiscordMessage, DiscordTransport, GuildCacheNeonNames,
    GuildPlayerNameResolver,
};
use crate::ids::blocking;
use crate::neon_llm::NeonLlm;
use crate::registration::{InteractionAttachment, InteractionResponse};

/// How long a line stays in its channel.
const LINE_LIFETIME: Duration = Duration::from_secs(60);

pub struct NeonDesk {
    service: Arc<Mutex<NeonDegenService>>,
    events: NeonEventRepository,
    llm: Option<NeonLlm>,
    discord: Arc<dyn DiscordTransport>,
}

impl NeonDesk {
    /// With an AI service, a model rewords lines and writes roasts; without
    /// one every line keeps its prewritten text.
    #[must_use]
    pub fn new(
        database_path: impl AsRef<Path>,
        config: NeonConfig,
        discord: Arc<dyn DiscordTransport>,
        ai: Option<Arc<AIService>>,
    ) -> Self {
        let names: Arc<dyn GuildPlayerNameResolver> =
            Arc::new(DiscordGuildPlayerNameResolver::new(Arc::clone(&discord)));
        let events = NeonEventRepository::new(&database_path);
        Self {
            service: Arc::new(Mutex::new(NeonDegenService::new(
                config,
                events.clone(),
                Arc::new(GuildCacheNeonNames(Arc::clone(&names))),
            ))),
            events,
            llm: NeonLlm::production(&database_path, ai, names),
            discord,
        }
    }

    /// The model behind reworded lines and roasts, when there is one.
    pub(crate) fn llm(&self) -> Option<&NeonLlm> {
        self.llm.as_ref()
    }

    /// Ask the service for a line. Hooks read and write SQLite and can render
    /// an animation, so they run on the blocking pool.
    pub(crate) async fn roll<T: Send + 'static>(
        &self,
        hook: impl FnOnce(&mut NeonDegenService) -> Option<T> + Send + 'static,
    ) -> Option<T> {
        let service = Arc::clone(&self.service);
        blocking("Neon hook", move || {
            let mut service = service.lock().unwrap_or_else(PoisonError::into_inner);
            Ok(hook(&mut service))
        })
        .await
        .unwrap_or_else(|error| {
            warn!(%error, "Neon hook failed");
            None
        })
    }

    /// Roll for a line about `player` and post it. Returns whether there was
    /// one; without a channel there never is.
    pub(crate) async fn fire(
        &self,
        channel_id: Option<u64>,
        guild_id: i64,
        player: Option<i64>,
        hook: impl FnOnce(&mut NeonDegenService) -> Option<NeonResult> + Send + 'static,
    ) -> bool {
        let Some(channel_id) = channel_id else {
            return false;
        };
        let Some(line) = self.roll(hook).await else {
            return false;
        };
        self.post(channel_id, guild_id, player, line).await;
        true
    }

    /// Post a line about `player` for a minute. A model rewords it off the
    /// caller's path, so no interaction or match recording waits for one.
    pub(crate) async fn post(
        &self,
        channel_id: u64,
        guild_id: i64,
        player: Option<i64>,
        line: NeonResult,
    ) {
        self.reword_and_send(channel_id, guild_id, player, line, true)
            .await;
    }

    /// Like [`Self::post`], but the line stays in the channel.
    pub(crate) async fn post_to_stay(
        &self,
        channel_id: u64,
        guild_id: i64,
        player: Option<i64>,
        line: NeonResult,
    ) {
        self.reword_and_send(channel_id, guild_id, player, line, false)
            .await;
    }

    /// Post a line with its rendered text for a minute.
    pub(crate) async fn post_as_written(&self, channel_id: u64, line: NeonResult) {
        send(&self.discord, channel_id, line, true).await;
    }

    async fn reword_and_send(
        &self,
        channel_id: u64,
        guild_id: i64,
        player: Option<i64>,
        mut line: NeonResult,
        expires: bool,
    ) {
        let discord = Arc::clone(&self.discord);
        let Some(llm) = self.llm.clone() else {
            return send(&discord, channel_id, line, expires).await;
        };
        tokio::spawn(async move {
            if let Some(text) = line.text_block.take() {
                line.text_block = Some(llm.text(guild_id, player, text).await);
            }
            send(&discord, channel_id, line, expires).await;
        });
    }

    /// Claim an event that may happen once per player and guild; false when it
    /// already did. Events about nobody in particular use player 0.
    pub(crate) async fn claim(
        &self,
        player: i64,
        guild_id: i64,
        event: String,
        layer: i64,
    ) -> Result<bool, String> {
        let events = self.events.clone();
        blocking("Neon event claim", move || {
            events
                .claim_one_time_event(player, guild_id, &event, layer)
                .map_err(|error| error.to_string())
        })
        .await
    }

    /// Whether an event was claimed before.
    pub(crate) async fn is_claimed(
        &self,
        player: i64,
        guild_id: i64,
        event: String,
    ) -> Result<bool, String> {
        let events = self.events.clone();
        blocking("Neon event lookup", move || {
            events
                .check_one_time_event(player, guild_id, &event)
                .map_err(|error| error.to_string())
        })
        .await
    }
}

/// The Discord message for a line.
pub(crate) fn neon_response(line: NeonResult) -> InteractionResponse {
    let response =
        InteractionResponse::message(line.text_block.unwrap_or_default()).without_mentions();
    match line.gif_file {
        Some(gif) => response.attachment(InteractionAttachment::bytes(
            "jopat_terminal.gif",
            gif.bytes,
        )),
        None => response,
    }
}

/// Send a line, without its picture if Discord refuses that, and delete it
/// later when it `expires`. Neon is decoration, so a failure is only logged.
async fn send(
    discord: &Arc<dyn DiscordTransport>,
    channel_id: u64,
    line: NeonResult,
    expires: bool,
) {
    let mut response = neon_response(line);
    let mut sent = discord
        .send_message(channel_id, DiscordMessage::silent(response.clone()))
        .await;
    if sent.is_err() && !response.attachments.is_empty() && !response.content.is_empty() {
        response.attachments.clear();
        sent = discord
            .send_message(channel_id, DiscordMessage::silent(response))
            .await;
    }
    let receipt = match sent {
        Ok(receipt) => receipt,
        Err(error) => {
            warn!(channel_id, %error, "could not post a Neon line");
            return;
        }
    };
    if expires {
        let discord = Arc::clone(discord);
        tokio::spawn(async move {
            tokio::time::sleep(LINE_LIFETIME).await;
            if let Err(error) = discord
                .delete_message(receipt.channel_id, receipt.message_id)
                .await
            {
                debug!(%error, "could not delete a Neon line");
            }
        });
    }
}

#[cfg(all(
    test,
    any(
        feature = "runtime-test-dig",
        feature = "runtime-test-draft",
        feature = "runtime-test-match"
    )
))]
#[path = "neon/test_desk.rs"]
pub(crate) mod test_desk;
#[cfg(all(test, feature = "runtime-test-match"))]
#[path = "neon/tests.rs"]
mod tests;
