//! Runtime-ready vanity-tax eligibility, persistence, and announcement policy.
//!
//! Discord member snapshots are refreshed off the gateway event loop while
//! member updates continue to arrive on it.  The generation and mutation
//! journal below preserve those newer events when an older snapshot finishes,
//! and a separate I/O mutex serializes repository refreshes with manual admin
//! writes without holding the cache mutex across SQLite operations.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use cama_db::vanity_tax_repository::VanityTaxRepository;
use cama_domain::clock::unix_now;
use thiserror::Error;

pub const DEFAULT_VANITY_TAX_RATE: f64 = 0.3;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VanityMember {
    pub discord_id: i64,
    /// A global display name deliberately does not participate in this rule.
    pub nickname: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VanityEligibility {
    ManualTaxation,
    Taxable,
    NicknameExemption,
    Unknown,
}

#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum VanityTaxServiceError {
    #[error("vanity-tax persistence failed: {0}")]
    Persistence(String),
}

trait VanityTaxPersistence: Send + Sync {
    fn get_enforcements(&self, guild_id: i64) -> Result<BTreeSet<i64>, VanityTaxServiceError>;

    fn set_enforcement(
        &self,
        guild_id: i64,
        discord_id: i64,
        enforced: bool,
        actor_id: i64,
    ) -> Result<BTreeSet<i64>, VanityTaxServiceError>;
}

impl VanityTaxPersistence for VanityTaxRepository {
    fn get_enforcements(&self, guild_id: i64) -> Result<BTreeSet<i64>, VanityTaxServiceError> {
        self.get_vanity_tax_enforcements(Some(guild_id))
            .map_err(|error| VanityTaxServiceError::Persistence(error.to_string()))
    }

    fn set_enforcement(
        &self,
        guild_id: i64,
        discord_id: i64,
        enforced: bool,
        actor_id: i64,
    ) -> Result<BTreeSet<i64>, VanityTaxServiceError> {
        self.set_vanity_tax_enforcement(Some(guild_id), discord_id, enforced, actor_id, unix_now())
            .map_err(|error| VanityTaxServiceError::Persistence(error.to_string()))
    }
}

#[derive(Clone, Debug, Default)]
struct VanityCache {
    known: BTreeMap<i64, BTreeSet<i64>>,
    nickname_taxable: BTreeMap<i64, BTreeSet<i64>>,
    manual_taxable: BTreeMap<i64, BTreeSet<i64>>,
    mutated_members: BTreeMap<i64, BTreeSet<i64>>,
    refresh_generation: BTreeMap<i64, u64>,
}

pub struct VanityTaxService {
    repository: Arc<dyn VanityTaxPersistence>,
    rate: f64,
    cache: Mutex<VanityCache>,
    io_lock: Mutex<()>,
}

impl fmt::Debug for VanityTaxService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VanityTaxService")
            .field("rate", &self.rate)
            .finish_non_exhaustive()
    }
}

impl VanityTaxService {
    /// `rate` is the taxed fraction of profit, at most one half.
    #[must_use]
    pub fn new(database_path: impl AsRef<Path>, rate: f64) -> Self {
        Self::with_persistence(Arc::new(VanityTaxRepository::new(database_path)), rate)
    }

    fn with_persistence(repository: Arc<dyn VanityTaxPersistence>, rate: f64) -> Self {
        Self {
            repository,
            rate: rate.clamp(0.0, 0.5),
            cache: Mutex::new(VanityCache::default()),
            io_lock: Mutex::new(()),
        }
    }

    #[must_use]
    pub const fn rate(&self) -> f64 {
        self.rate
    }

    /// Begin a Discord member snapshot and return its monotonic generation.
    /// Events recorded after this call are replayed over the snapshot when it
    /// is eventually stored.
    #[must_use]
    pub fn begin_refresh(&self, guild_id: i64) -> u64 {
        let mut cache = self.cache.lock().expect("vanity-tax cache mutex poisoned");
        cache.mutated_members.remove(&guild_id);
        let generation = cache
            .refresh_generation
            .get(&guild_id)
            .copied()
            .unwrap_or_default()
            .saturating_add(1);
        cache.refresh_generation.insert(guild_id, generation);
        generation
    }

    /// Publish the member snapshot begun as `generation`. Returns `false`, and
    /// changes nothing, when a newer refresh has begun since.
    pub fn refresh_guild(
        &self,
        guild_id: i64,
        members: &[VanityMember],
        generation: u64,
    ) -> Result<bool, VanityTaxServiceError> {
        let mut known = members
            .iter()
            .map(|member| member.discord_id)
            .collect::<BTreeSet<_>>();
        let mut nickname_taxable = members
            .iter()
            .filter(|member| member.nickname.is_none())
            .map(|member| member.discord_id)
            .collect::<BTreeSet<_>>();

        let _io = self.io_lock.lock().expect("vanity-tax I/O mutex poisoned");
        let manual_taxable = self.repository.get_enforcements(guild_id)?;
        let mut cache = self.cache.lock().expect("vanity-tax cache mutex poisoned");
        if cache.refresh_generation.get(&guild_id) != Some(&generation) {
            return Ok(false);
        }

        let mutated = cache.mutated_members.remove(&guild_id).unwrap_or_default();
        if !mutated.is_empty() {
            let live_known = cache.known.get(&guild_id).cloned().unwrap_or_default();
            let live_taxable = cache
                .nickname_taxable
                .get(&guild_id)
                .cloned()
                .unwrap_or_default();
            for discord_id in mutated {
                if live_known.contains(&discord_id) {
                    known.insert(discord_id);
                    if live_taxable.contains(&discord_id) {
                        nickname_taxable.insert(discord_id);
                    } else {
                        nickname_taxable.remove(&discord_id);
                    }
                } else {
                    known.remove(&discord_id);
                    nickname_taxable.remove(&discord_id);
                }
            }
        }
        cache.known.insert(guild_id, known);
        cache.nickname_taxable.insert(guild_id, nickname_taxable);
        cache.manual_taxable.insert(guild_id, manual_taxable);
        Ok(true)
    }

    pub fn update_member(&self, guild_id: i64, discord_id: i64, nickname: Option<&str>) {
        let mut cache = self.cache.lock().expect("vanity-tax cache mutex poisoned");
        cache.known.entry(guild_id).or_default().insert(discord_id);
        let taxable = cache.nickname_taxable.entry(guild_id).or_default();
        if nickname.is_none() {
            taxable.insert(discord_id);
        } else {
            taxable.remove(&discord_id);
        }
        cache
            .mutated_members
            .entry(guild_id)
            .or_default()
            .insert(discord_id);
    }

    pub fn remove_member(&self, guild_id: i64, discord_id: i64) {
        let mut cache = self.cache.lock().expect("vanity-tax cache mutex poisoned");
        cache.known.entry(guild_id).or_default().remove(&discord_id);
        cache
            .nickname_taxable
            .entry(guild_id)
            .or_default()
            .remove(&discord_id);
        cache
            .mutated_members
            .entry(guild_id)
            .or_default()
            .insert(discord_id);
    }

    pub fn set_manual_taxation(
        &self,
        guild_id: i64,
        discord_id: i64,
        enforced: bool,
        actor_id: i64,
    ) -> Result<(), VanityTaxServiceError> {
        // Held until the cache is written, so concurrent writes publish their
        // rosters in the order they were committed.
        let _io = self.io_lock.lock().expect("vanity-tax I/O mutex poisoned");
        let manual = self
            .repository
            .set_enforcement(guild_id, discord_id, enforced, actor_id)?;
        self.cache
            .lock()
            .expect("vanity-tax cache mutex poisoned")
            .manual_taxable
            .insert(guild_id, manual);
        Ok(())
    }

    #[must_use]
    pub fn eligibility_status(&self, guild_id: i64, discord_id: i64) -> VanityEligibility {
        let cache = self.cache.lock().expect("vanity-tax cache mutex poisoned");
        if cache
            .manual_taxable
            .get(&guild_id)
            .is_some_and(|members| members.contains(&discord_id))
        {
            return VanityEligibility::ManualTaxation;
        }
        if !cache
            .known
            .get(&guild_id)
            .is_some_and(|members| members.contains(&discord_id))
        {
            return VanityEligibility::Unknown;
        }
        if cache
            .nickname_taxable
            .get(&guild_id)
            .is_some_and(|members| members.contains(&discord_id))
        {
            VanityEligibility::Taxable
        } else {
            VanityEligibility::NicknameExemption
        }
    }

    #[must_use]
    pub fn taxable_ids(&self, guild_id: i64) -> BTreeSet<i64> {
        let cache = self.cache.lock().expect("vanity-tax cache mutex poisoned");
        cache
            .nickname_taxable
            .get(&guild_id)
            .into_iter()
            .chain(cache.manual_taxable.get(&guild_id))
            .flatten()
            .copied()
            .collect()
    }

    #[must_use]
    pub fn calculate_tax(&self, discord_id: i64, guild_id: i64, profit: i64) -> i64 {
        match self.eligibility_status(guild_id, discord_id) {
            VanityEligibility::ManualTaxation | VanityEligibility::Taxable => {
                (profit.max(0) as f64 * self.rate) as i64
            }
            VanityEligibility::NicknameExemption | VanityEligibility::Unknown => 0,
        }
    }
}

#[cfg(test)]
#[path = "vanity_tax_service/tests.rs"]
mod tests;
