//! Pending reminder DMs.
//!
//! [`ReminderService`] holds at most one pending DM for each player, guild and
//! kind, always rebuilt from the stored cooldown it waits on. Callers only say
//! which reminder may have changed. The runtime owns the timers and the
//! delivery, and calls this service from the blocking pool.

use std::collections::BTreeMap;

pub use cama_db::notifications::{ReminderKind, ReminderPreferences};
use cama_domain::dota_lobby::LobbyKind;
use cama_domain::guild::{GuildId, UserId};

use crate::reminder_sqlite::{ReminderStoreError, SqliteReminderStore};
use crate::wheel::next_wheel_reset_at;

const WHEEL_REMINDER_MESSAGE: &str = "Your wheel cooldown has expired! You can `/gamba` again now.";
const TRIVIA_REMINDER_MESSAGE: &str =
    "Your trivia cooldown has expired! You can `/trivia` again now.";
const DIG_REMINDER_MESSAGE: &str =
    "Your free dig cooldown has expired! You can `/dig go` again now.";

/// Identifies one armed reminder, so the timer of a replaced or cancelled one
/// cannot deliver anything.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TaskId(u64);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ReminderTaskKey {
    pub user_id: UserId,
    pub guild_id: GuildId,
    pub kind: ReminderKind,
}

impl ReminderTaskKey {
    #[must_use]
    pub const fn new(user_id: UserId, guild_id: GuildId, kind: ReminderKind) -> Self {
        Self {
            user_id,
            guild_id,
            kind,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduledReminder {
    pub id: TaskId,
    pub due_at: i64,
    pub message: String,
}

/// One DM for several players.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReminderDelivery {
    pub recipients: Vec<UserId>,
    pub message: String,
}

pub struct ReminderService {
    store: SqliteReminderStore,
    trivia_cooldown_seconds: i64,
    tasks: BTreeMap<ReminderTaskKey, ScheduledReminder>,
    last_task_id: u64,
}

impl ReminderService {
    #[must_use]
    pub const fn new(store: SqliteReminderStore, trivia_cooldown_seconds: i64) -> Self {
        Self {
            store,
            trivia_cooldown_seconds,
            tasks: BTreeMap::new(),
            last_task_id: 0,
        }
    }

    #[must_use]
    pub const fn tasks(&self) -> &BTreeMap<ReminderTaskKey, ScheduledReminder> {
        &self.tasks
    }

    #[must_use]
    pub fn task(&self, key: ReminderTaskKey) -> Option<&ScheduledReminder> {
        self.tasks.get(&key)
    }

    pub fn preferences(
        &self,
        user_id: UserId,
        guild_id: GuildId,
    ) -> Result<ReminderPreferences, ReminderStoreError> {
        self.store.preferences(user_id, guild_id)
    }

    /// Flip one reminder and return whether it is now on. Switching it off
    /// drops its pending DM; switching it on leaves arming to [`Self::rearm`].
    pub fn toggle_preference(&mut self, key: ReminderTaskKey) -> Result<bool, ReminderStoreError> {
        let enabled = !self.enabled(key)?;
        self.store.set_preference(key, enabled)?;
        if !enabled {
            self.tasks.remove(&key);
        }
        Ok(enabled)
    }

    /// Rebuild one reminder from its stored cooldown, or drop it if the player
    /// has it switched off.
    pub fn rearm(&mut self, key: ReminderTaskKey, now: i64) -> Result<(), ReminderStoreError> {
        if self.enabled(key)? {
            return self.arm(key.guild_id, key.kind, &[key.user_id], now);
        }
        self.tasks.remove(&key);
        Ok(())
    }

    /// Rebuild every reminder of `guild_ids` after a restart. A failed read is
    /// returned and skips only what it covered: one kind in one guild, or one
    /// player's pet.
    pub fn reschedule_all(
        &mut self,
        guild_ids: &[GuildId],
        now: i64,
    ) -> Vec<(GuildId, ReminderStoreError)> {
        let mut failures = Vec::new();
        for &guild_id in guild_ids {
            for kind in [
                ReminderKind::Wheel,
                ReminderKind::Trivia,
                ReminderKind::Dig,
                ReminderKind::Pet,
            ] {
                let subscribers = match self.store.enabled_users(guild_id, kind) {
                    Ok(subscribers) => subscribers,
                    Err(error) => {
                        failures.push((guild_id, error));
                        continue;
                    }
                };
                self.tasks.retain(|key, _| {
                    key.guild_id != guild_id
                        || key.kind != kind
                        || subscribers.contains(&key.user_id)
                });
                // Pets are read one by one, so a bad row costs only its owner.
                let batch = if kind == ReminderKind::Pet {
                    1
                } else {
                    usize::MAX
                };
                for users in subscribers.chunks(batch) {
                    if let Err(error) = self.arm(guild_id, kind, users, now) {
                        failures.push((guild_id, error));
                    }
                }
            }
        }
        failures
    }

    /// Take a reminder for delivery once its timer has run, unless it was
    /// replaced or cancelled in the meantime.
    pub fn claim_task(
        &mut self,
        key: ReminderTaskKey,
        task_id: TaskId,
    ) -> Option<ScheduledReminder> {
        if self.task(key)?.id != task_id {
            return None;
        }
        self.tasks.remove(&key)
    }

    /// Move pending reminders to the account that replaced `old`, keeping
    /// their deadlines even if one passed during the move. Returns every key
    /// whose reminder changed.
    pub fn transfer_pending_tasks(&mut self, old: UserId, new: UserId) -> Vec<ReminderTaskKey> {
        let moved: Vec<_> = self
            .tasks
            .extract_if(.., |key, _| key.user_id == old)
            .collect();
        let mut changed = Vec::with_capacity(moved.len() * 2);
        for (key, task) in moved {
            let replacement = ReminderTaskKey {
                user_id: new,
                ..key
            };
            // Startup recovery may already have armed the replacement from its
            // transferred cooldown.
            if !self.tasks.contains_key(&replacement) {
                self.register_task(replacement, task.due_at, task.message);
            }
            changed.extend([key, replacement]);
        }
        changed
    }

    /// The DM for everyone who asked to hear when a match opens for betting.
    pub fn betting_delivery(
        &self,
        guild_id: GuildId,
        lobby: LobbyKind,
        pending_match_id: i64,
        bet_lock_until: i64,
        now: i64,
    ) -> Result<ReminderDelivery, ReminderStoreError> {
        let minutes = bet_lock_until.saturating_sub(now).max(0) / 60;
        Ok(ReminderDelivery {
            recipients: self.store.enabled_users(guild_id, ReminderKind::Betting)?,
            message: format!(
                "A new {} match (Match #{pending_match_id}) has been shuffled! Betting is open for ~{minutes} more minutes. Use `/bet` now!",
                lobby.label()
            ),
        })
    }

    fn enabled(&self, key: ReminderTaskKey) -> Result<bool, ReminderStoreError> {
        Ok(self
            .store
            .preferences(key.user_id, key.guild_id)?
            .enabled(key.kind))
    }

    /// Rebuild the `kind` reminders of `users`, who all have them switched on.
    fn arm(
        &mut self,
        guild_id: GuildId,
        kind: ReminderKind,
        users: &[UserId],
        now: i64,
    ) -> Result<(), ReminderStoreError> {
        let mut due = self.due_reminders(guild_id, kind, users, now)?;
        for &user_id in users {
            let key = ReminderTaskKey::new(user_id, guild_id, kind);
            match due.remove(&user_id) {
                Some((due_at, message)) if due_at > now => {
                    self.register_task(key, due_at, message);
                }
                // Nothing is cooling down any more. A reminder that has just
                // come due still goes out.
                _ => {
                    if self.task(key).is_some_and(|task| task.due_at > now) {
                        self.tasks.remove(&key);
                    }
                }
            }
        }
        Ok(())
    }

    /// When each player's `kind` reminder is due and what it says. Players
    /// with nothing to wait for are left out.
    fn due_reminders(
        &self,
        guild_id: GuildId,
        kind: ReminderKind,
        users: &[UserId],
        now: i64,
    ) -> Result<BTreeMap<UserId, (i64, String)>, ReminderStoreError> {
        let mut due = BTreeMap::new();
        match kind {
            ReminderKind::Wheel => {
                for (user_id, last) in self.store.cooldown_anchors(users, guild_id)? {
                    if let Some(last_spin) = last.last_wheel_spin {
                        let ready_at = next_wheel_reset_at(last_spin);
                        due.insert(user_id, (ready_at, WHEEL_REMINDER_MESSAGE.to_owned()));
                    }
                }
            }
            ReminderKind::Trivia => {
                for (user_id, last) in self.store.cooldown_anchors(users, guild_id)? {
                    if let Some(last_session) = last.last_trivia_session {
                        let ready_at = last_session.saturating_add(self.trivia_cooldown_seconds);
                        due.insert(user_id, (ready_at, TRIVIA_REMINDER_MESSAGE.to_owned()));
                    }
                }
            }
            ReminderKind::Dig => {
                for (user_id, ready_at) in self.store.dig_ready_times(users, guild_id, now)? {
                    due.insert(user_id, (ready_at, DIG_REMINDER_MESSAGE.to_owned()));
                }
            }
            ReminderKind::Pet => {
                for &user_id in users {
                    if let Some(warning) = self.store.pet_warning(user_id, guild_id, now)? {
                        let message = format!(
                            "🦙 **{}** is getting hungry! Check `/pet status` and feed it before it starves.",
                            warning.pet_name
                        );
                        due.insert(user_id, (warning.warning_at, message));
                    }
                }
            }
            // Sent when a match or a lobby opens, not after a cooldown.
            ReminderKind::Betting | ReminderKind::Lobby => {}
        }
        Ok(due)
    }

    fn register_task(&mut self, key: ReminderTaskKey, due_at: i64, message: String) {
        self.last_task_id += 1;
        self.tasks.insert(
            key,
            ScheduledReminder {
                id: TaskId(self.last_task_id),
                due_at,
                message,
            },
        );
    }
}

#[cfg(test)]
#[path = "reminders/tests.rs"]
mod tests;
