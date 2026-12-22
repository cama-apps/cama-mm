//! Independent leaf command providers compiled beside the remaining runtime.

pub use cama_runtime_core::*;

#[path = "../../cama-runtime/src/advstats_provider.rs"]
pub mod advstats_provider;
#[path = "../../cama-runtime/src/ask_provider.rs"]
pub mod ask_provider;
#[path = "../../cama-runtime/src/blame_luke_provider.rs"]
pub mod blame_luke_provider;
#[path = "../../cama-runtime/src/dota_info_provider.rs"]
pub mod dota_info_provider;
#[path = "../../cama-runtime/src/herogrid_provider.rs"]
pub mod herogrid_provider;
#[path = "../../cama-runtime/src/info_provider.rs"]
pub mod info_provider;
#[path = "../../cama-runtime/src/profile_provider.rs"]
pub mod profile_provider;
#[path = "../../cama-runtime/src/rating_analysis_provider.rs"]
pub mod rating_analysis_provider;
#[path = "../../cama-runtime/src/scout_provider.rs"]
pub mod scout_provider;
#[path = "../../cama-runtime/src/tax_provider.rs"]
pub mod tax_provider;

#[cfg(test)]
#[allow(dead_code, unused_imports)]
#[path = "../../cama-runtime/src/test_support.rs"]
mod test_support;
