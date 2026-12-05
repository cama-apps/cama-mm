//! Live `/dota hero`, `/dota ability`, and `/dota recent` Discord provider.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use cama_app::dota_icon_lookup::DotaIconLookup;
use cama_app::dota_info::{DotaInfoEmbed, DotaInfoService, DotaInfoSource};
use cama_app::dotabase_sqlite::{DotabaseSqliteSource, PRODUCTION_DOTABASE_PATH};
use cama_app::hero_lookup::HeroLookup;
use cama_app::opendota_http::OpenDotaRuntimeServices;
use cama_app::recent_matches::{
    DEFAULT_RECENT_MATCH_COUNT, MAX_RECENT_MATCH_COUNT, RECENT_MATCHES_PAGE_SIZE,
    RecentMatchAssets, RecentMatchEntry, RecentMatchesSummary, embed_color_for_summary,
    format_recent_page_markdown, page_count, page_slice, parse_opendota_matches,
    parse_steam_identifier, render_recent_matches_card,
};
use cama_app::trivia_image_cache::TriviaImageCache;
use cama_db::opendota_player::OpenDotaPlayerRepository;

use crate::registration::{
    CommandOptionChoice, CommandOptionKind, CommandOptionSpec, CommandSpec, ComponentRoute,
    InteractionActionRow, InteractionAttachment, InteractionButton, InteractionButtonStyle,
    InteractionEmbed, InteractionHandler, InteractionHandlerError, InteractionOption,
    InteractionRequest, InteractionResponder, InteractionResponse, InteractionValue,
    RegistrationError, RegistrationProvider, RegistryBuilder,
};

const RECENT_COMPONENT_PREFIX: &str = "dota_recent:";
const RECENT_SESSION_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_RECENT_SESSIONS: usize = 256;

/// External capabilities needed by `/dota recent`.
#[async_trait]
pub trait RecentMatchesPort: Send + Sync + 'static {
    async fn lookup_steam_id(&self, discord_id: i64) -> Result<Option<i64>, String>;

    async fn fetch_recent_matches(
        &self,
        steam_id: i64,
        limit: usize,
        fetch_persona: bool,
    ) -> Result<(Option<String>, Vec<RecentMatchEntry>), String>;

    async fn load_page_assets(&self, page: &[RecentMatchEntry]) -> RecentMatchAssets;
}

/// Production implementation backed by SQLite steam links, OpenDota HTTP,
/// Dotabase hero/item lookups, and the disk-backed Steam CDN image cache.
pub struct ProductionRecentMatchesPort {
    db_path: PathBuf,
    opendota: Arc<OpenDotaRuntimeServices>,
    hero_lookup: Arc<HeroLookup>,
    icon_lookup: Arc<DotaIconLookup>,
    image_cache: Option<Arc<TriviaImageCache>>,
}

impl ProductionRecentMatchesPort {
    #[must_use]
    pub fn new(
        db_path: impl AsRef<Path>,
        dotabase_path: impl AsRef<Path>,
        opendota: Arc<OpenDotaRuntimeServices>,
    ) -> Self {
        Self {
            db_path: db_path.as_ref().to_path_buf(),
            opendota,
            hero_lookup: Arc::new(HeroLookup::new(&dotabase_path)),
            icon_lookup: Arc::new(DotaIconLookup::new(&dotabase_path)),
            image_cache: TriviaImageCache::production().ok().map(Arc::new),
        }
    }
}

#[async_trait]
impl RecentMatchesPort for ProductionRecentMatchesPort {
    async fn lookup_steam_id(&self, discord_id: i64) -> Result<Option<i64>, String> {
        let db_path = self.db_path.clone();
        tokio::task::spawn_blocking(move || {
            OpenDotaPlayerRepository::new(&db_path)
                .get_steam_id(discord_id)
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())?
    }

    async fn fetch_recent_matches(
        &self,
        steam_id: i64,
        limit: usize,
        fetch_persona: bool,
    ) -> Result<(Option<String>, Vec<RecentMatchEntry>), String> {
        let api = self.opendota.player_api();
        let rows = api
            .get_player_recent_matches_with_items(steam_id, limit)
            .await?;
        let persona = if fetch_persona {
            api.get_player_data(steam_id).await.and_then(|data| {
                data.get("profile")
                    .and_then(|profile| profile.get("personaname"))
                    .and_then(|name| name.as_str())
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
            })
        } else {
            None
        };
        Ok((persona, parse_opendota_matches(&rows)))
    }

    async fn load_page_assets(&self, page: &[RecentMatchEntry]) -> RecentMatchAssets {
        let page = page.to_vec();
        let hero_lookup = Arc::clone(&self.hero_lookup);
        let icon_lookup = Arc::clone(&self.icon_lookup);
        let cache = self.image_cache.clone();
        tokio::task::spawn_blocking(move || {
            RecentMatchAssets::load_for_page(
                &page,
                hero_lookup.as_ref(),
                icon_lookup.as_ref(),
                cache.as_deref(),
            )
        })
        .await
        .unwrap_or_default()
    }
}

pub struct DotaInfoRegistrationProvider<S = DotabaseSqliteSource> {
    handler: Arc<DotaInfoHandler<S>>,
}

impl DotaInfoRegistrationProvider<DotabaseSqliteSource> {
    pub fn production() -> Result<Self, String> {
        Self::from_path(PRODUCTION_DOTABASE_PATH)
    }

    pub fn production_with_recent(
        db_path: impl AsRef<Path>,
        opendota: Arc<OpenDotaRuntimeServices>,
    ) -> Result<Self, String> {
        let provider = Self::from_path(PRODUCTION_DOTABASE_PATH)?;
        let port = Arc::new(ProductionRecentMatchesPort::new(
            db_path,
            PRODUCTION_DOTABASE_PATH,
            opendota,
        ));
        Ok(provider.with_recent_matches(port))
    }

    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, String> {
        let service = Arc::new(DotaInfoService::new(DotabaseSqliteSource::new(path)));
        service
            .hero_autocomplete("")
            .map_err(|error| error.to_string())?;
        service
            .ability_autocomplete("")
            .map_err(|error| error.to_string())?;
        if service
            .hero("Pudge")
            .map_err(|error| error.to_string())?
            .is_none()
        {
            return Err("bundled Dotabase catalog is missing Pudge".to_owned());
        }
        if service
            .ability("Meat Hook")
            .map_err(|error| error.to_string())?
            .is_none()
        {
            return Err("bundled Dotabase catalog is missing Meat Hook".to_owned());
        }
        Ok(Self::from_service(service))
    }
}

impl<S: DotaInfoSource> DotaInfoRegistrationProvider<S> {
    #[must_use]
    pub fn from_service(service: Arc<DotaInfoService<S>>) -> Self {
        Self {
            handler: Arc::new(DotaInfoHandler {
                service,
                recent: None,
                sessions: Mutex::new(BTreeMap::new()),
                next_session_id: AtomicU64::new(1),
            }),
        }
    }

    #[must_use]
    pub fn with_recent_matches(self, recent: Arc<dyn RecentMatchesPort>) -> Self {
        Self {
            handler: Arc::new(DotaInfoHandler {
                service: Arc::clone(&self.handler.service),
                recent: Some(recent),
                sessions: Mutex::new(BTreeMap::new()),
                next_session_id: AtomicU64::new(1),
            }),
        }
    }
}

impl<S: DotaInfoSource> RegistrationProvider for DotaInfoRegistrationProvider<S> {
    fn register(&self, registry: &mut RegistryBuilder) -> Result<(), RegistrationError> {
        let mut count_option = CommandOptionSpec::new(
            "count",
            format!(
                "Number of recent matches to show (1-{MAX_RECENT_MATCH_COUNT}, default {DEFAULT_RECENT_MATCH_COUNT})"
            ),
            CommandOptionKind::Integer,
        );
        count_option.min_integer = Some(1);
        count_option.max_integer = Some(MAX_RECENT_MATCH_COUNT as i64);

        let mut visibility_option = CommandOptionSpec::new(
            "visibility",
            "Show privately (default) or publicly in this channel",
            CommandOptionKind::String,
        );
        visibility_option.choices = vec![
            CommandOptionChoice::String {
                name: "Private (only you)".to_owned(),
                value: "private".to_owned(),
            },
            CommandOptionChoice::String {
                name: "Public (channel)".to_owned(),
                value: "public".to_owned(),
            },
        ];

        registry.command(CommandSpec {
            name: "dota".to_owned(),
            description: "Dota 2 hero, ability, and recent match reference".to_owned(),
            options: vec![
                CommandOptionSpec::new(
                    "hero",
                    "Get information about a Dota 2 hero",
                    CommandOptionKind::Subcommand,
                )
                .options(vec![
                    CommandOptionSpec::new(
                        "hero_name",
                        "The hero name (e.g., Anti-Mage, Pudge)",
                        CommandOptionKind::String,
                    )
                    .required(true)
                    .autocomplete(),
                ]),
                CommandOptionSpec::new(
                    "ability",
                    "Get information about a Dota 2 ability",
                    CommandOptionKind::Subcommand,
                )
                .options(vec![
                    CommandOptionSpec::new(
                        "ability_name",
                        "The ability name (e.g., Blink, Mana Break)",
                        CommandOptionKind::String,
                    )
                    .required(true)
                    .autocomplete(),
                ]),
                CommandOptionSpec::new(
                    "recent",
                    "Show a player's most recent Dota 2 matches with hero & item icons",
                    CommandOptionKind::Subcommand,
                )
                .options(vec![
                    CommandOptionSpec::new(
                        "player",
                        "Discord player to inspect (defaults to you)",
                        CommandOptionKind::User,
                    ),
                    CommandOptionSpec::new(
                        "steam_id",
                        "Steam32/64 ID or Dotabuff/OpenDota/Steam profile URL",
                        CommandOptionKind::String,
                    ),
                    count_option,
                    visibility_option,
                ]),
            ],
            handler: self.handler.clone(),
        })?;
        registry.component(ComponentRoute {
            custom_id_prefix: RECENT_COMPONENT_PREFIX.to_owned(),
            handler: self.handler.clone(),
        })
    }
}

struct RecentSession {
    owner_id: u64,
    player_label: String,
    steam_id: i64,
    matches: Vec<RecentMatchEntry>,
    summary: RecentMatchesSummary,
    current_page: usize,
    rendered_pages: BTreeMap<usize, Vec<u8>>,
    expires_at: tokio::time::Instant,
}

struct DotaInfoHandler<S> {
    service: Arc<DotaInfoService<S>>,
    recent: Option<Arc<dyn RecentMatchesPort>>,
    sessions: Mutex<BTreeMap<u64, Arc<tokio::sync::Mutex<RecentSession>>>>,
    next_session_id: AtomicU64,
}

#[async_trait]
impl<S: DotaInfoSource> InteractionHandler for DotaInfoHandler<S> {
    async fn handle(
        &self,
        request: InteractionRequest,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        match request {
            InteractionRequest::Autocomplete {
                focused_option,
                focused_value,
                ..
            } => {
                let service = Arc::clone(&self.service);
                let choices = tokio::task::spawn_blocking(move || match focused_option.as_str() {
                    "hero_name" => service.hero_autocomplete(&focused_value),
                    "ability_name" => service.ability_autocomplete(&focused_value),
                    _ => Ok(Vec::new()),
                })
                .await
                .map_err(|error| InteractionHandlerError::Handler(error.to_string()))?
                .map_err(|error| InteractionHandlerError::Handler(error.to_string()))?;
                responder
                    .autocomplete(
                        choices
                            .into_iter()
                            .map(|choice| CommandOptionChoice::String {
                                name: choice.name,
                                value: choice.value,
                            })
                            .collect(),
                    )
                    .await
                    .map_err(|error| InteractionHandlerError::Handler(error.to_string()))
            }
            InteractionRequest::Command {
                user_id,
                user_display_name,
                options,
                ..
            } => match parse_subcommand(&options) {
                Some(DotaCommand::Info(kind, query)) => {
                    responder
                        .defer(false)
                        .await
                        .map_err(|error| InteractionHandlerError::Handler(error.to_string()))?;
                    let service = Arc::clone(&self.service);
                    let query_for_lookup = query.clone();
                    let embed = tokio::task::spawn_blocking(move || match kind {
                        DotaInfoKind::Hero => service.hero(&query_for_lookup),
                        DotaInfoKind::Ability => service.ability(&query_for_lookup),
                    })
                    .await
                    .map_err(|error| InteractionHandlerError::Handler(error.to_string()))?
                    .map_err(|error| InteractionHandlerError::Handler(error.to_string()))?;
                    let response = match embed {
                        Some(embed) => {
                            InteractionResponse::message("").embed(interaction_embed(embed))
                        }
                        None => InteractionResponse::message(format!(
                            "{} '{query}' not found. Try using the autocomplete suggestions.",
                            match kind {
                                DotaInfoKind::Hero => "Hero",
                                DotaInfoKind::Ability => "Ability",
                            }
                        )),
                    };
                    responder
                        .followup(response)
                        .await
                        .map_err(|error| InteractionHandlerError::Handler(error.to_string()))
                }
                Some(DotaCommand::Recent(args)) => {
                    self.handle_recent_command(user_id, user_display_name, args, responder)
                        .await
                }
                None => Err(InteractionHandlerError::Handler(
                    "invalid /dota command payload".to_owned(),
                )),
            },
            InteractionRequest::Component {
                custom_id, user_id, ..
            } => {
                self.handle_recent_component(&custom_id, user_id, responder)
                    .await
            }
            InteractionRequest::Modal { .. } => Err(InteractionHandlerError::Handler(
                "/dota received an unexpected modal interaction".into(),
            )),
        }
    }
}

impl<S: DotaInfoSource> DotaInfoHandler<S> {
    async fn handle_recent_command(
        &self,
        caller_id: u64,
        caller_display_name: String,
        args: RecentCommandArgs,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        let ephemeral = !args.public;
        responder
            .defer(ephemeral)
            .await
            .map_err(|error| InteractionHandlerError::Handler(error.to_string()))?;

        let Some(port) = &self.recent else {
            return responder
                .followup(
                    InteractionResponse::message(
                        "Recent match lookup is not configured in this runtime.",
                    )
                    .ephemeral(),
                )
                .await
                .map_err(|error| InteractionHandlerError::Handler(error.to_string()));
        };

        // Resolve target Steam32 ID and player label.
        let (steam_id, initial_label, fetch_persona) = if let Some(raw_steam) = args.steam_id {
            let Some(parsed) = parse_steam_identifier(&raw_steam) else {
                return responder
                    .followup(
                        InteractionResponse::message(format!(
                            "Could not parse `{raw_steam}` as a Steam32/64 ID or Dotabuff/OpenDota/Steam profile URL."
                        ))
                        .ephemeral(),
                    )
                    .await
                    .map_err(|error| InteractionHandlerError::Handler(error.to_string()));
            };
            (parsed, format!("Steam32 {parsed}"), true)
        } else {
            let (target_discord_u64, target_name) = match args.player {
                Some((id, display_name)) => {
                    (id, display_name.unwrap_or_else(|| format!("User {id}")))
                }
                None => (caller_id, caller_display_name),
            };
            let Ok(target_discord_i64) = i64::try_from(target_discord_u64) else {
                return responder
                    .followup(
                        InteractionResponse::message("Discord user ID is out of range.")
                            .ephemeral(),
                    )
                    .await
                    .map_err(|error| InteractionHandlerError::Handler(error.to_string()));
            };
            let steam_id = match port.lookup_steam_id(target_discord_i64).await {
                Ok(Some(id)) => id,
                Ok(None) => {
                    let message = if target_discord_u64 == caller_id {
                        "You don't have a Steam account linked. Use `/player link` or pass `steam_id:` directly."
                            .to_owned()
                    } else {
                        format!(
                            "**{target_name}** does not have a Steam account linked. Pass `steam_id:` directly to look them up."
                        )
                    };
                    return responder
                        .followup(InteractionResponse::message(message).ephemeral())
                        .await
                        .map_err(|error| InteractionHandlerError::Handler(error.to_string()));
                }
                Err(error) => {
                    return responder
                        .followup(
                            InteractionResponse::message(format!(
                                "Failed to look up Steam account: {error}"
                            ))
                            .ephemeral(),
                        )
                        .await
                        .map_err(|error| InteractionHandlerError::Handler(error.to_string()));
                }
            };
            (steam_id, target_name, false)
        };

        let (persona, matches) = match port
            .fetch_recent_matches(steam_id, args.count, fetch_persona)
            .await
        {
            Ok(result) => result,
            Err(error) => {
                return responder
                    .followup(
                        InteractionResponse::message(format!(
                            "Could not fetch recent matches from OpenDota: {error}"
                        ))
                        .ephemeral(),
                    )
                    .await
                    .map_err(|error| InteractionHandlerError::Handler(error.to_string()));
            }
        };

        if matches.is_empty() {
            return responder
                .followup(
                    InteractionResponse::message(format!(
                        "No recent public matches found on OpenDota for Steam32 `{steam_id}`."
                    ))
                    .ephemeral(),
                )
                .await
                .map_err(|error| InteractionHandlerError::Handler(error.to_string()));
        }

        let player_label = persona.unwrap_or(initial_label);
        let summary = RecentMatchesSummary::from_matches(&matches);
        let (_, first_page_slice) = page_slice(&matches, 0, RECENT_MATCHES_PAGE_SIZE);
        let assets = port.load_page_assets(first_page_slice).await;

        let png = render_page_off_loop(
            player_label.clone(),
            steam_id,
            matches.clone(),
            summary.clone(),
            0,
            assets,
        )
        .await?;

        let total_pages = page_count(matches.len(), RECENT_MATCHES_PAGE_SIZE);
        let session_id = if total_pages > 1 {
            let mut rendered_pages = BTreeMap::new();
            rendered_pages.insert(0, png.clone());
            Some(self.insert_session(RecentSession {
                owner_id: caller_id,
                player_label: player_label.clone(),
                steam_id,
                matches: matches.clone(),
                summary: summary.clone(),
                current_page: 0,
                rendered_pages,
                expires_at: tokio::time::Instant::now() + RECENT_SESSION_TTL,
            })?)
        } else {
            None
        };

        let response = build_recent_page_response(
            &player_label,
            steam_id,
            &matches,
            &summary,
            0,
            png,
            session_id,
        );
        responder
            .followup(response)
            .await
            .map_err(|error| InteractionHandlerError::Handler(error.to_string()))
    }

    async fn handle_recent_component(
        &self,
        custom_id: &str,
        user_id: u64,
        responder: Arc<dyn InteractionResponder>,
    ) -> Result<(), InteractionHandlerError> {
        let (session_id, action) = parse_recent_component(custom_id)?;
        let session = self
            .sessions
            .lock()
            .map_err(|_| InteractionHandlerError::Handler("recent session lock poisoned".into()))?
            .get(&session_id)
            .cloned();
        let Some(session) = session else {
            return responder
                .respond(
                    InteractionResponse::message(
                        "This recent-matches view has expired. Run `/dota recent` again.",
                    )
                    .ephemeral()
                    .without_mentions(),
                )
                .await
                .map_err(|error| InteractionHandlerError::Handler(error.to_string()));
        };

        // Acknowledge component update before locking or rendering.
        responder
            .defer(false)
            .await
            .map_err(|error| InteractionHandlerError::Handler(error.to_string()))?;

        let mut session = session.lock().await;
        let now = tokio::time::Instant::now();
        if session.expires_at <= now {
            return responder
                .followup(
                    InteractionResponse::message(
                        "This recent-matches view has expired. Run `/dota recent` again.",
                    )
                    .ephemeral()
                    .without_mentions(),
                )
                .await
                .map_err(|error| InteractionHandlerError::Handler(error.to_string()));
        }
        if session.owner_id != user_id {
            return responder
                .followup(
                    InteractionResponse::message(
                        "Only the person who ran `/dota recent` can paginate this view.",
                    )
                    .ephemeral()
                    .without_mentions(),
                )
                .await
                .map_err(|error| InteractionHandlerError::Handler(error.to_string()));
        }

        let total_pages = page_count(session.matches.len(), RECENT_MATCHES_PAGE_SIZE);
        let target_page = match action {
            PageAction::Prev => session.current_page.saturating_sub(1),
            PageAction::Next => (session.current_page + 1).min(total_pages.saturating_sub(1)),
        };

        session.expires_at = now + RECENT_SESSION_TTL;
        let png = if let Some(cached) = session.rendered_pages.get(&target_page) {
            cached.clone()
        } else {
            let (_, slice) = page_slice(&session.matches, target_page, RECENT_MATCHES_PAGE_SIZE);
            let assets = match &self.recent {
                Some(port) => port.load_page_assets(slice).await,
                None => RecentMatchAssets::default(),
            };
            let rendered = render_page_off_loop(
                session.player_label.clone(),
                session.steam_id,
                session.matches.clone(),
                session.summary.clone(),
                target_page,
                assets,
            )
            .await?;
            session.rendered_pages.insert(target_page, rendered.clone());
            rendered
        };

        let response = build_recent_page_response(
            &session.player_label,
            session.steam_id,
            &session.matches,
            &session.summary,
            target_page,
            png,
            Some(session_id),
        );
        responder
            .update(response)
            .await
            .map_err(|error| InteractionHandlerError::Handler(error.to_string()))?;
        session.current_page = target_page;
        Ok(())
    }

    fn insert_session(&self, session: RecentSession) -> Result<u64, InteractionHandlerError> {
        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| InteractionHandlerError::Handler("recent session lock poisoned".into()))?;
        let now = tokio::time::Instant::now();
        guard.retain(|_, entry| {
            entry
                .try_lock()
                .map_or(true, |locked| locked.expires_at > now)
        });
        while guard.len() >= MAX_RECENT_SESSIONS {
            if let Some(oldest_key) = guard.keys().next().copied() {
                guard.remove(&oldest_key);
            } else {
                break;
            }
        }
        let id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
        guard.insert(id, Arc::new(tokio::sync::Mutex::new(session)));
        Ok(id)
    }
}

async fn render_page_off_loop(
    player_label: String,
    steam_id: i64,
    matches: Vec<RecentMatchEntry>,
    summary: RecentMatchesSummary,
    page_index: usize,
    assets: RecentMatchAssets,
) -> Result<Vec<u8>, InteractionHandlerError> {
    tokio::task::spawn_blocking(move || {
        render_recent_matches_card(
            &player_label,
            steam_id,
            &matches,
            &summary,
            page_index,
            RECENT_MATCHES_PAGE_SIZE,
            &assets,
        )
    })
    .await
    .map_err(|error| InteractionHandlerError::Handler(error.to_string()))
}

fn build_recent_page_response(
    player_label: &str,
    steam_id: i64,
    matches: &[RecentMatchEntry],
    summary: &RecentMatchesSummary,
    page_index: usize,
    png: Vec<u8>,
    session_id: Option<u64>,
) -> InteractionResponse {
    let total_pages = page_count(matches.len(), RECENT_MATCHES_PAGE_SIZE);
    let (clamped_page, slice) = page_slice(matches, page_index, RECENT_MATCHES_PAGE_SIZE);
    let start_num = clamped_page * RECENT_MATCHES_PAGE_SIZE + 1;
    let end_num = clamped_page * RECENT_MATCHES_PAGE_SIZE + slice.len();

    let filename = format!("recent_matches_p{}.png", clamped_page + 1);
    let description =
        format_recent_page_markdown(matches, summary, clamped_page, RECENT_MATCHES_PAGE_SIZE);

    let embed = InteractionEmbed::titled(format!(
        "{player_label} — Last {} Matches",
        summary.total
    ))
    .color(embed_color_for_summary(summary))
    .description(description)
    .image(format!("attachment://{filename}"))
    .footer(format!(
        "Page {}/{total_pages} · Showing {start_num}–{end_num} of {} · Steam32 {steam_id} · OpenDota",
        clamped_page + 1,
        summary.total
    ));

    let mut response = InteractionResponse::message("")
        .embed(embed)
        .attachment(InteractionAttachment::bytes(filename, png))
        .without_mentions();

    if let Some(id) = session_id
        && total_pages > 1
    {
        let prev =
            InteractionButton::new(format!("{RECENT_COMPONENT_PREFIX}{id}:prev"), "◀ Previous")
                .style(InteractionButtonStyle::Secondary)
                .disabled(clamped_page == 0);
        let indicator = InteractionButton::new(
            format!("{RECENT_COMPONENT_PREFIX}{id}:page"),
            format!("Page {}/{total_pages}", clamped_page + 1),
        )
        .style(InteractionButtonStyle::Secondary)
        .disabled(true);
        let next = InteractionButton::new(format!("{RECENT_COMPONENT_PREFIX}{id}:next"), "Next ▶")
            .style(InteractionButtonStyle::Primary)
            .disabled(clamped_page + 1 >= total_pages);
        response = response.action_row(InteractionActionRow::buttons(vec![prev, indicator, next]));
    }

    response
}

#[derive(Clone, Copy)]
enum DotaInfoKind {
    Hero,
    Ability,
}

#[derive(Debug)]
struct RecentCommandArgs {
    player: Option<(u64, Option<String>)>,
    steam_id: Option<String>,
    count: usize,
    public: bool,
}

enum DotaCommand {
    Info(DotaInfoKind, String),
    Recent(RecentCommandArgs),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PageAction {
    Prev,
    Next,
}

fn parse_recent_component(custom_id: &str) -> Result<(u64, PageAction), InteractionHandlerError> {
    let rest = custom_id
        .strip_prefix(RECENT_COMPONENT_PREFIX)
        .ok_or_else(|| {
            InteractionHandlerError::Handler(format!("invalid dota recent component {custom_id:?}"))
        })?;
    let mut parts = rest.split(':');
    let session_id = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| {
            InteractionHandlerError::Handler(format!(
                "invalid dota recent session in {custom_id:?}"
            ))
        })?;
    let action = match parts.next() {
        Some("prev") => PageAction::Prev,
        Some("next") => PageAction::Next,
        _ => {
            return Err(InteractionHandlerError::Handler(format!(
                "invalid dota recent action in {custom_id:?}"
            )));
        }
    };
    if parts.next().is_some() {
        return Err(InteractionHandlerError::Handler(format!(
            "unexpected trailing token in {custom_id:?}"
        )));
    }
    Ok((session_id, action))
}

fn parse_subcommand(options: &[InteractionOption]) -> Option<DotaCommand> {
    options.iter().find_map(|option| {
        let InteractionValue::Subcommand(children) = &option.value else {
            return None;
        };
        match option.name.as_str() {
            "hero" => children.iter().find_map(|child| match &child.value {
                InteractionValue::String(value) => {
                    Some(DotaCommand::Info(DotaInfoKind::Hero, value.clone()))
                }
                _ => None,
            }),
            "ability" => children.iter().find_map(|child| match &child.value {
                InteractionValue::String(value) => {
                    Some(DotaCommand::Info(DotaInfoKind::Ability, value.clone()))
                }
                _ => None,
            }),
            "recent" => {
                let mut player = None;
                let mut steam_id = None;
                let mut count = DEFAULT_RECENT_MATCH_COUNT;
                let mut public = false;
                for child in children {
                    match (child.name.as_str(), &child.value) {
                        (
                            "player",
                            InteractionValue::User {
                                id, display_name, ..
                            },
                        ) => {
                            player = Some((*id, display_name.clone()));
                        }
                        ("steam_id", InteractionValue::String(value)) => {
                            let trimmed = value.trim();
                            if !trimmed.is_empty() {
                                steam_id = Some(trimmed.to_owned());
                            }
                        }
                        ("count", InteractionValue::Integer(value)) => {
                            count = usize::try_from(*value)
                                .unwrap_or(DEFAULT_RECENT_MATCH_COUNT)
                                .clamp(1, MAX_RECENT_MATCH_COUNT);
                        }
                        ("visibility", InteractionValue::String(value)) => {
                            public = value.eq_ignore_ascii_case("public");
                        }
                        _ => {}
                    }
                }
                Some(DotaCommand::Recent(RecentCommandArgs {
                    player,
                    steam_id,
                    count,
                    public,
                }))
            }
            _ => None,
        }
    })
}

fn interaction_embed(embed: DotaInfoEmbed) -> InteractionEmbed {
    let mut converted = InteractionEmbed::titled(embed.title).color(embed.color);
    if let Some(description) = embed.description {
        converted = converted.description(description);
    }
    if let Some(thumbnail) = embed.thumbnail_url {
        converted = converted.thumbnail(thumbnail);
    }
    if let Some(footer) = embed.footer {
        converted = converted.footer(footer);
    }
    for field in embed.fields {
        converted = converted.field(field.name, field.value, field.inline);
    }
    converted
}

#[cfg(all(test, feature = "runtime-test-match"))]
#[path = "dota_info_provider/tests.rs"]
mod tests;
