//! Per-player profit withholding injected into the Dig runtimes.

use std::fmt;

use crate::vanity_tax_service::VanityTaxService;

/// A tax on one player's profit, such as the vanity or low-priority tax. Every
/// tax reads the same gross profit and is accounted separately.
pub trait ProfitTax: fmt::Debug + Send + Sync {
    fn calculate_tax(&self, discord_id: i64, guild_id: i64, gross_profit: i64) -> i64;
}

/// Withholds nothing.
#[derive(Clone, Copy, Debug)]
pub struct NoProfitTax;

impl ProfitTax for NoProfitTax {
    fn calculate_tax(&self, _discord_id: i64, _guild_id: i64, _gross_profit: i64) -> i64 {
        0
    }
}

impl ProfitTax for VanityTaxService {
    fn calculate_tax(&self, discord_id: i64, guild_id: i64, gross_profit: i64) -> i64 {
        self.calculate_tax(discord_id, guild_id, gross_profit)
    }
}
