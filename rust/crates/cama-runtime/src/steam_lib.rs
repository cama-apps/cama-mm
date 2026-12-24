//! Dota and Deadlock Steam lobby hosting isolated behind its own crate.

pub use cama_runtime_lobby::{deadlock_config, match_provider};
pub use cama_runtime_shared::*;
pub use cama_runtime_spectator::dota_live;

pub mod admin_match_correction;
pub mod admin_provider;
pub mod deadlock_host;
pub mod dota_host;

#[cfg(test)]
#[allow(dead_code, unused_imports)]
pub(crate) mod test_support;
