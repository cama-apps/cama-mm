//! Dota and Deadlock Steam lobby hosting isolated behind its own crate.

#[cfg(test)]
pub(crate) use cama_runtime_lobby::deadlock_config;
pub use cama_runtime_lobby::match_provider;
pub use cama_runtime_shared::*;
pub use cama_runtime_spectator::dota_live;

pub mod admin_match_correction;
pub mod admin_provider;
pub mod deadlock_host;
pub mod dota_host;

#[cfg(test)]
#[allow(dead_code, unused_imports)]
pub(crate) mod test_support;
