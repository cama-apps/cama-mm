//! Live Dota GSI, spectator map/recap, and match enrichment runtime services.

pub use cama_runtime_shared::*;

pub mod dota_live;
pub mod dota_spectator;
pub mod dota_spectator_map;
#[doc(hidden)]
pub mod dota_spectator_recap;
pub mod enrichment_provider;

#[cfg(test)]
#[allow(dead_code, unused_imports)]
pub(crate) mod test_support;

pub use enrichment_provider::{
    EnrichmentProviderBuildError, EnrichmentRegistrationProvider, RecordedMatchDiscovery,
    RecordedMatchDiscoveryOutcome,
};
