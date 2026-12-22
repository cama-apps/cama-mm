//! Neon desks for the feature tests.

use std::path::Path;
use std::sync::Arc;

use cama_app::neon_degen::NeonConfig;

use super::NeonDesk;
use crate::serenity_transport::SerenityDiscordTransport;

/// A desk that never posts, for tests about something else.
pub(crate) fn quiet_neon(database_path: impl AsRef<Path>) -> Arc<NeonDesk> {
    Arc::new(NeonDesk::new(
        database_path,
        NeonConfig {
            enabled: false,
            ..NeonConfig::default()
        },
        Arc::new(SerenityDiscordTransport::default()),
        None,
    ))
}

/// Decide a desk's next roll: 0.0 always fires a line and 1.0 never does. The
/// wording of a line takes rolls too, so queue again before the next one.
pub(crate) async fn queue_neon_rolls(neon: &NeonDesk, rolls: Vec<f64>) {
    neon.roll(move |neon| {
        neon.queue_rolls(rolls);
        None::<()>
    })
    .await;
}

/// The chances a desk has rolled for so far.
pub(crate) async fn neon_chances(neon: &NeonDesk) -> Vec<f64> {
    neon.roll(|neon| Some(neon.observed_chances().to_vec()))
        .await
        .unwrap_or_default()
}
