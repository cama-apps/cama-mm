//! The stored preferences and cooldowns behind reminder DMs.
//!
//! Every method opens SQLite, so runtime callers use `spawn_blocking`.

use std::collections::BTreeMap;
use std::path::Path;

use cama_db::core_repositories::{CoreRepositoryError, PlayerRepository, ReminderTimestamps};
use cama_db::mana_service_repository::{ManaRepository, ManaRepositoryError};
use cama_db::notifications::{
    NotificationRepository, NotificationRepositoryError, ReminderKind, ReminderPreferences,
};
use cama_db::pet_repository::{PetRepository, PetRepositoryError};
use cama_db::reminder_repository::{ReminderRepository, ReminderRepositoryError};
use cama_domain::clock::unix_now;
use cama_domain::guild::{GuildId, UserId};
use cama_domain::mana::mana_day_label_at;
use cama_domain::pet::{PetError, UNHATCHED_SPECIES, WARNING_HUNGER};
use thiserror::Error;

use crate::dig_service::effective_dig_cooldown;
use crate::reminders::ReminderTaskKey;

#[derive(Debug, Error)]
pub enum ReminderStoreError {
    #[error(transparent)]
    Preferences(#[from] NotificationRepositoryError),
    #[error(transparent)]
    Players(#[from] CoreRepositoryError),
    #[error(transparent)]
    Tunnels(#[from] ReminderRepositoryError),
    #[error(transparent)]
    Mana(#[from] ManaRepositoryError),
    #[error(transparent)]
    Pets(#[from] PetRepositoryError),
    #[error(transparent)]
    PetHunger(#[from] PetError),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PetWarning {
    pub warning_at: i64,
    pub pet_name: String,
}

#[derive(Clone, Debug)]
pub struct SqliteReminderStore {
    notifications: NotificationRepository,
    players: PlayerRepository,
    reminders: ReminderRepository,
    mana: ManaRepository,
    pets: PetRepository,
    pet_hunger_decay_per_day: i64,
}

impl SqliteReminderStore {
    #[must_use]
    pub fn new(database_path: impl AsRef<Path>, pet_hunger_decay_per_day: i64) -> Self {
        let path = database_path.as_ref();
        Self {
            notifications: NotificationRepository::new(path),
            players: PlayerRepository::new(path),
            reminders: ReminderRepository::new(path),
            mana: ManaRepository::new(path),
            pets: PetRepository::new(path),
            pet_hunger_decay_per_day,
        }
    }

    pub fn preferences(
        &self,
        user_id: UserId,
        guild_id: GuildId,
    ) -> Result<ReminderPreferences, ReminderStoreError> {
        Ok(self
            .notifications
            .get_preferences(user_id.0, Some(guild_id.0))?)
    }

    pub fn set_preference(
        &self,
        key: ReminderTaskKey,
        enabled: bool,
    ) -> Result<(), ReminderStoreError> {
        Ok(self.notifications.set_preference(
            key.user_id.0,
            Some(key.guild_id.0),
            key.kind,
            enabled,
            unix_now(),
        )?)
    }

    pub fn enabled_users(
        &self,
        guild_id: GuildId,
        kind: ReminderKind,
    ) -> Result<Vec<UserId>, ReminderStoreError> {
        let user_ids = self.notifications.enabled_users(Some(guild_id.0), kind)?;
        Ok(user_ids.into_iter().map(UserId).collect())
    }

    /// When each player last spun the wheel and last played trivia.
    pub fn cooldown_anchors(
        &self,
        user_ids: &[UserId],
        guild_id: GuildId,
    ) -> Result<Vec<(UserId, ReminderTimestamps)>, ReminderStoreError> {
        let anchors = self
            .players
            .get_reminder_timestamps_bulk(&raw_ids(user_ids), Some(guild_id.0))?;
        Ok(anchors
            .into_iter()
            .map(|(user_id, anchor)| (UserId(user_id), anchor))
            .collect())
    }

    /// When each player's free dig is ready again, under the mana they hold on
    /// the day of `now`. Players who never dug are left out.
    pub fn dig_ready_times(
        &self,
        user_ids: &[UserId],
        guild_id: GuildId,
        now: i64,
    ) -> Result<BTreeMap<UserId, i64>, ReminderStoreError> {
        let anchors = self
            .reminders
            .dig_anchors_bulk(&raw_ids(user_ids), Some(guild_id.0))?;
        let mana: BTreeMap<_, _> = self
            .mana
            .get_all_mana(Some(guild_id.0))?
            .into_iter()
            .map(|row| (row.discord_id, row.mana))
            .collect();
        let today = mana_day_label_at(now);
        Ok(anchors
            .into_iter()
            .map(|(user_id, anchor)| {
                let mana_reduction = mana.get(&user_id).map_or(0, |row| {
                    row.effects_on(&today).dig_cooldown_reduction_seconds
                });
                let cooldown = effective_dig_cooldown(
                    anchor.stat_stamina,
                    anchor.mutations_json.as_deref(),
                    anchor.injury_state_json.as_deref(),
                    anchor.temp_curse_json.as_deref(),
                    mana_reduction,
                );
                (UserId(user_id), anchor.last_dig_at.saturating_add(cooldown))
            })
            .collect())
    }

    /// When the player's active pet gets hungry enough to warn about. Eggs and
    /// pets that have already starved have no warning.
    pub fn pet_warning(
        &self,
        user_id: UserId,
        guild_id: GuildId,
        now: i64,
    ) -> Result<Option<PetWarning>, ReminderStoreError> {
        let Some(pet) = self
            .pets
            .get_active_pet(user_id.0, Some(guild_id.0))?
            .filter(|pet| pet.species != UNHATCHED_SPECIES && now >= pet.hatched_at)
        else {
            return Ok(None);
        };
        if pet.is_starved(now, self.pet_hunger_decay_per_day)? {
            return Ok(None);
        }
        Ok(Some(PetWarning {
            warning_at: pet.hunger_crossing_time(WARNING_HUNGER, self.pet_hunger_decay_per_day)?,
            pet_name: pet.name,
        }))
    }
}

fn raw_ids(user_ids: &[UserId]) -> Vec<i64> {
    user_ids.iter().map(|user_id| user_id.0).collect()
}

#[cfg(test)]
#[path = "reminder_sqlite/tests.rs"]
mod tests;
