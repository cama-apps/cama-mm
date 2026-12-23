//! Production worker that closes lobbies left over from the night before. The
//! policy and delivery live in [`crate::lobby_provider`]; this worker only
//! supplies the wake-up.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tracing::info;

use crate::{BackgroundWorker, BackgroundWorkerSpec, WorkerContext};

pub const LOBBY_DAILY_RESET_WORKER_NAME: &str = "lobby_daily_reset";
/// How late past the daily reset a sweep can run.
pub const LOBBY_DAILY_RESET_WAKE_INTERVAL: Duration = Duration::from_secs(60);

/// Close every lobby nobody has joined since the last daily reset, returning
/// how many closed. Implemented by
/// [`crate::lobby_provider::LobbyRegistrationProvider`].
#[async_trait]
pub trait LobbyDailyResetPort: Send + Sync {
    async fn reset_left_over_lobbies(&self) -> usize;
}

pub struct LobbyDailyResetWorker {
    reset: Arc<dyn LobbyDailyResetPort>,
    wake_interval: Duration,
}

impl LobbyDailyResetWorker {
    #[must_use]
    pub fn new(reset: Arc<dyn LobbyDailyResetPort>) -> Self {
        Self {
            reset,
            wake_interval: LOBBY_DAILY_RESET_WAKE_INTERVAL,
        }
    }
}

/// Build the production worker specification retained by [`crate::Runtime`].
#[must_use]
pub fn lobby_daily_reset_worker_spec(reset: Arc<dyn LobbyDailyResetPort>) -> BackgroundWorkerSpec {
    BackgroundWorkerSpec::new(
        LOBBY_DAILY_RESET_WORKER_NAME,
        Arc::new(LobbyDailyResetWorker::new(reset)),
    )
}

#[async_trait]
impl BackgroundWorker for LobbyDailyResetWorker {
    async fn run(&self, mut context: WorkerContext) -> Result<(), String> {
        loop {
            if context.shutdown_requested() {
                return Ok(());
            }

            let closed = self.reset.reset_left_over_lobbies().await;
            if closed > 0 {
                info!(closed, "closed lobbies left over from the night");
            }

            if !context.sleep(self.wake_interval).await {
                return Ok(());
            }
        }
    }
}
