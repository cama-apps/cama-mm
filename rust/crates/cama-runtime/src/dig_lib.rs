//! Dig runtime provider compiled independently from the rest of the runtime.

pub use cama_runtime_shared::*;

pub mod dig_provider;

#[cfg(test)]
#[allow(dead_code, unused_imports)]
pub(crate) mod test_support;

pub use dig_provider::{
    DigChannelSnapshot, DigDiscordPort, DigProviderBuildError, DigPublicHistory,
    DigPublicHistoryMessage, DigRegistrationProvider, DigRuntimePorts,
};
