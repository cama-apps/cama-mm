use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use rusqlite::backup::Backup;
use rusqlite::{Connection, MAIN_DB};
use tempfile::NamedTempFile;

static MIGRATED_DATABASE_TEMPLATE: OnceLock<NamedTempFile> = OnceLock::new();
static MIGRATED_MEMORY_TEMPLATE: OnceLock<Mutex<Connection>> = OnceLock::new();
static NEXT_FAST_DATABASE_ID: AtomicU64 = AtomicU64::new(1);

fn migrated_database_template() -> &'static NamedTempFile {
    MIGRATED_DATABASE_TEMPLATE.get_or_init(|| {
        let database = NamedTempFile::new().expect("canonical database template");
        cama_db::schema_manager::initialize_or_migrate(database.path())
            .expect("migrate canonical database template");
        database
    })
}

fn migrated_memory_template() -> &'static Mutex<Connection> {
    MIGRATED_MEMORY_TEMPLATE.get_or_init(|| {
        let mut memory = Connection::open_in_memory().expect("open in-memory template");
        memory
            .restore(
                MAIN_DB,
                migrated_database_template().path(),
                None::<fn(rusqlite::backup::Progress)>,
            )
            .expect("restore canonical template into memory");
        Mutex::new(memory)
    })
}

/// Populate an isolated test database from one process-wide canonical template.
///
/// Runtime tests exercise repositories and handlers, not the migration engine.
/// Building the schema once preserves per-test SQLite isolation without replaying
/// the complete migration history for every fixture.
pub(crate) fn initialize_test_database(path: impl AsRef<Path>) -> io::Result<()> {
    std::fs::copy(migrated_database_template().path(), path).map(|_| ())
}

/// A file-backed canonical fixture for restart, locking, and durable-I/O tests.
pub(crate) fn migrated_database() -> NamedTempFile {
    let database = NamedTempFile::new().expect("temporary migrated database");
    initialize_test_database(database.path()).expect("copy canonical database template");
    database
}

/// An isolated SQLite database for runtime tests that do not verify durable I/O.
///
/// The keeper connection owns a named shared-memory database so production
/// repositories can continue opening independent connections through `path()`.
/// Dropping the handle releases the entire database without filesystem writes.
pub(crate) struct FastTestDatabase {
    path: PathBuf,
    // Drop pooled idle connections before the keeper destroys the in-memory DB.
    _reuse: cama_db::RuntimeConnectionReuse,
    _keeper: Mutex<Connection>,
}

impl FastTestDatabase {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

pub(crate) fn fast_database() -> FastTestDatabase {
    let id = NEXT_FAST_DATABASE_ID.fetch_add(1, Ordering::Relaxed);
    let path = PathBuf::from(format!(
        "file:cama-runtime-test-{}-{id}?mode=memory&cache=shared",
        std::process::id()
    ));
    let mut keeper = Connection::open(&path).expect("open shared-memory test database");
    let reuse = cama_db::RuntimeConnectionReuse::enable(&path);
    {
        let source = migrated_memory_template()
            .lock()
            .expect("canonical template lock");
        let backup = Backup::new(&source, &mut keeper).expect("start in-memory backup");
        backup
            .step(-1)
            .expect("copy canonical template into shared-memory DB");
    }
    FastTestDatabase {
        path,
        _reuse: reuse,
        _keeper: Mutex::new(keeper),
    }
}

#[path = "test_support/penance_ledger_tests.rs"]
pub(crate) mod penance_ledger;

/// A scripted model for flavor tests: one fixed reply, captured requests,
/// and an optional hold that blocks every call until released.
#[cfg(any(
    feature = "runtime-test-dig",
    feature = "runtime-test-draft",
    feature = "runtime-test-match"
))]
pub(crate) struct ScriptedAi {
    reply: Option<String>,
    requests: std::sync::Mutex<Vec<cama_app::ai_services::ProviderRequest>>,
    held: std::sync::Mutex<bool>,
    released: std::sync::Condvar,
}

#[cfg(any(
    feature = "runtime-test-dig",
    feature = "runtime-test-draft",
    feature = "runtime-test-match"
))]
impl ScriptedAi {
    fn new(reply: Option<&str>, held: bool) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            reply: reply.map(str::to_owned),
            requests: std::sync::Mutex::new(Vec::new()),
            held: std::sync::Mutex::new(held),
            released: std::sync::Condvar::new(),
        })
    }

    pub(crate) fn replying(reply: &str) -> std::sync::Arc<Self> {
        Self::new(Some(reply), false)
    }

    pub(crate) fn failing() -> std::sync::Arc<Self> {
        Self::new(None, false)
    }

    /// Like `replying`, but every call blocks until `release`.
    pub(crate) fn held(reply: &str) -> std::sync::Arc<Self> {
        Self::new(Some(reply), true)
    }

    pub(crate) fn release(&self) {
        *self.held.lock().expect("scripted AI hold") = false;
        self.released.notify_all();
    }

    pub(crate) fn requests(&self) -> Vec<cama_app::ai_services::ProviderRequest> {
        self.requests.lock().expect("scripted AI requests").clone()
    }

    pub(crate) fn service(
        self: &std::sync::Arc<Self>,
    ) -> std::sync::Arc<cama_app::ai_services::AIService> {
        struct Loader(std::sync::Arc<ScriptedAi>);
        impl cama_app::ai_services::ProviderLoader for Loader {
            fn load(
                &self,
            ) -> Result<
                std::sync::Arc<dyn cama_app::ai_services::AiProvider>,
                cama_app::ai_services::ProviderError,
            > {
                Ok(self.0.clone())
            }
        }
        let config = cama_app::ai_services::ProviderConfig::new(
            "test/scripted",
            cama_app::ai_services::ProviderCredential::new("test-key").expect("test credential"),
            std::time::Duration::from_secs(30),
            500,
        )
        .expect("test AI provider config");
        std::sync::Arc::new(cama_app::ai_services::AIService::new(
            config,
            std::sync::Arc::new(Loader(std::sync::Arc::clone(self))),
        ))
    }
}

#[cfg(any(
    feature = "runtime-test-dig",
    feature = "runtime-test-draft",
    feature = "runtime-test-match"
))]
impl cama_app::ai_services::AiProvider for ScriptedAi {
    fn complete(
        &self,
        request: cama_app::ai_services::ProviderRequest,
    ) -> Result<cama_app::ai_services::ProviderResponse, cama_app::ai_services::ProviderError> {
        self.requests
            .lock()
            .expect("scripted AI requests")
            .push(request);
        let mut held = self.held.lock().expect("scripted AI hold");
        while *held {
            held = self.released.wait(held).expect("scripted AI hold");
        }
        match &self.reply {
            Some(reply) => Ok(cama_app::ai_services::ProviderResponse {
                content: Some(reply.clone()),
                ..cama_app::ai_services::ProviderResponse::default()
            }),
            None => Err(cama_app::ai_services::ProviderError::new(
                cama_app::ai_services::ProviderErrorKind::Unavailable,
                "scripted failure",
            )),
        }
    }
}

#[cfg(any(
    feature = "runtime-test-dig",
    feature = "runtime-test-draft",
    feature = "runtime-test-match"
))]
mod recording_discord {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use crate::discord_transport::{
        DiscordEmoji, DiscordGuildMemberSnapshot, DiscordMessage, DiscordMessageReceipt,
        DiscordMessageSnapshot, DiscordPresence, DiscordTransport,
    };

    /// A Discord that records what it is sent. `cached` members render from the
    /// gateway cache, `fetchable` ones need a member fetch.
    #[derive(Default)]
    pub(crate) struct RecordingDiscord {
        pub(crate) cached: BTreeMap<u64, String>,
        pub(crate) fetchable: BTreeMap<u64, String>,
        pub(crate) last_seen: BTreeMap<u64, String>,
        pub(crate) member_lookups: Mutex<Vec<u64>>,
        /// Refuse messages that carry a file.
        pub(crate) refuse_files: bool,
        pub(crate) sent: Mutex<Vec<(u64, DiscordMessage)>>,
        pub(crate) edits: Mutex<Vec<DiscordMessage>>,
        /// The channel and message IDs of deleted messages. A sent message's ID is
        /// its place in `sent`, counted from one.
        pub(crate) deleted: Mutex<Vec<(u64, u64)>>,
        pub(crate) first_edit_gate: Mutex<Option<Arc<(tokio::sync::Notify, tokio::sync::Notify)>>>,
    }

    impl RecordingDiscord {
        pub(crate) fn sent(&self) -> Vec<(u64, DiscordMessage)> {
            self.sent.lock().unwrap().clone()
        }

        /// The first `count` messages, once that many were sent.
        pub(crate) async fn wait_for(&self, count: usize) -> Vec<(u64, DiscordMessage)> {
            for _ in 0..1_000 {
                let sent = self.sent();
                if sent.len() >= count {
                    return sent;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            panic!("only {} of {count} messages were sent", self.sent().len());
        }
    }

    #[async_trait::async_trait]
    impl DiscordTransport for RecordingDiscord {
        async fn fetch_message(
            &self,
            _channel_id: u64,
            _message_id: u64,
        ) -> Result<Option<DiscordMessageSnapshot>, String> {
            Ok(None)
        }

        async fn send_message(
            &self,
            channel_id: u64,
            message: DiscordMessage,
        ) -> Result<DiscordMessageReceipt, String> {
            if self.refuse_files && !message.response.attachments.is_empty() {
                return Err("files refused".to_owned());
            }
            let mut sent = self.sent.lock().unwrap();
            sent.push((channel_id, message));
            Ok(DiscordMessageReceipt {
                channel_id,
                message_id: sent.len() as u64,
                jump_url: String::new(),
            })
        }

        async fn edit_message(
            &self,
            _channel_id: u64,
            _message_id: u64,
            message: DiscordMessage,
        ) -> Result<(), String> {
            let gate = self.first_edit_gate.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.0.notify_one();
                gate.1.notified().await;
            }
            self.edits.lock().unwrap().push(message);
            Ok(())
        }

        async fn delete_message(&self, channel_id: u64, message_id: u64) -> Result<(), String> {
            self.deleted.lock().unwrap().push((channel_id, message_id));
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
            user_id: u64,
        ) -> Result<Option<DiscordGuildMemberSnapshot>, String> {
            self.member_lookups.lock().unwrap().push(user_id);
            Ok(self
                .fetchable
                .get(&user_id)
                .map(|display_name| DiscordGuildMemberSnapshot {
                    user_id,
                    display_name: display_name.clone(),
                    presence: DiscordPresence::Unknown,
                    in_voice: false,
                    deafened: false,
                    activities: Vec::new(),
                }))
        }

        fn cached_guild_member_render_names(
            &self,
            _guild_id: u64,
            user_ids: &[u64],
        ) -> Result<Option<BTreeMap<u64, String>>, String> {
            Ok(Some(
                user_ids
                    .iter()
                    .filter_map(|id| self.cached.get(id).map(|name| (*id, name.clone())))
                    .collect(),
            ))
        }

        fn last_seen_player_names(
            &self,
            _guild_id: u64,
            user_ids: &[u64],
        ) -> BTreeMap<u64, String> {
            user_ids
                .iter()
                .filter_map(|id| self.last_seen.get(id).map(|name| (*id, name.clone())))
                .collect()
        }
    }
}
#[cfg(any(
    feature = "runtime-test-dig",
    feature = "runtime-test-draft",
    feature = "runtime-test-match"
))]
pub(crate) use recording_discord::RecordingDiscord;
