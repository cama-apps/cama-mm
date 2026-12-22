//! Daily economy-event controller over the live SQLite schema.
//!
//! One transaction inserts the unique guild-day row, applies every direct
//! balance effect, and records its ledger context. This service decides what
//! that event is with the policy in [`crate::economy_event_service`].

use std::path::Path;

use cama_db::economy_event_repository as db;
use thiserror::Error;

use crate::economy_event_service::{
    EVENT_CATALOG, EconomyEventConfig, EconomyEventError, SECOND_ANNOUNCEMENT_DELAY_SECONDS,
    announcement_text, apply_reward_multiplier, band_for_weekly_deviation, daily_target_correction,
    estimate_effect, shortlist_index,
};

#[derive(Debug, Error)]
pub enum SqliteEconomyEventError {
    #[error(transparent)]
    Repository(#[from] db::EconomyEventRepositoryError),
    #[error(transparent)]
    Policy(#[from] EconomyEventError),
}

/// Production controller over the schema admitted by `cama-runtime`.
///
/// Methods are synchronous by design. Runtime callers must execute them on
/// Tokio's blocking pool because every operation may open SQLite connections.
pub struct SqliteEconomyEventService {
    repository: db::EconomyEventRepository,
    config: EconomyEventConfig,
}

impl SqliteEconomyEventService {
    #[must_use]
    pub fn new(database_path: impl AsRef<Path>, config: EconomyEventConfig) -> Self {
        Self {
            repository: db::EconomyEventRepository::new(database_path),
            config: config.normalized(),
        }
    }

    /// Also return the effective guild policy used for this wake's announcements.
    pub fn ensure_daily_event_with_target_at(
        &self,
        guild_id: i64,
        now: i64,
    ) -> Result<(Option<db::EconomyEvent>, bool, f64), SqliteEconomyEventError> {
        let event_date = self.config.event_date_for_timestamp(now)?;
        let policy_mode = if self.config.enabled {
            db::PolicyMode::Normal
        } else {
            db::PolicyMode::Disabled
        };
        let policy = self.repository.ensure_policy_state(
            Some(guild_id),
            policy_mode,
            self.config.normal_annual_rate,
            now,
        )?;
        if !self.config.enabled || policy.mode == db::PolicyMode::Disabled {
            return Ok((None, false, policy.target_annual_rate));
        }
        if let Some(existing) = self
            .repository
            .get_event_for_date(Some(guild_id), &event_date)?
        {
            self.ensure_activation_snapshot(guild_id, &event_date, now)?;
            return Ok((Some(existing), false, policy.target_annual_rate));
        }
        if self.config.is_before_daily_trigger(now)? {
            return Ok((None, false, policy.target_annual_rate));
        }

        let before = self.repository.capture_balance_sheet(Some(guild_id))?;
        self.repository.reconcile_prior_event(
            Some(guild_id),
            &event_date,
            before.monetary_stock,
        )?;
        let trends =
            self.repository
                .get_monetary_trends(Some(guild_id), before.monetary_stock, now)?;
        let (direction, severity, required_effect, observed_daily_flow) = trends
            .get(&7)
            .and_then(Option::as_ref)
            .map_or((db::EventDirection::Neutral, 1, 0, 0), |weekly| {
                let elapsed_days = weekly.elapsed_days.max(1.0);
                let target_period_rate =
                    (1.0 + policy.target_annual_rate).powf(elapsed_days / 365.0) - 1.0;
                let weekly_deviation = weekly.period_rate - target_period_rate;
                let (direction, severity) = band_for_weekly_deviation(weekly_deviation);
                let required_effect = daily_target_correction(
                    weekly.anchor_stock,
                    target_period_rate,
                    weekly.change_jc,
                    elapsed_days,
                );
                let observed_daily_flow =
                    (weekly.change_jc as f64 / elapsed_days).round_ties_even() as i64;
                (direction, severity, required_effect, observed_daily_flow)
            });
        let volumes = self.repository.get_surface_daily_volumes(
            Some(guild_id),
            self.config.lookback_days,
            now,
        )?;
        let mut candidates = EVENT_CATALOG
            .iter()
            .copied()
            .filter(|template| template.direction == direction)
            .map(|template| {
                let effects = self.config.effects_for(template, severity, &before);
                let expected = estimate_effect(&effects, &volumes);
                (
                    required_effect.abs_diff(expected),
                    template,
                    effects,
                    expected,
                )
            })
            .collect::<Vec<_>>();
        candidates.sort_by_key(|candidate| candidate.0);
        let picked = shortlist_index(guild_id, &event_date, candidates.len().min(3));
        let (_, template, effects, expected_effect_jc) = candidates.swap_remove(picked);
        let (starts_at, ends_at) = self.config.event_window(&event_date)?;
        let announcement = announcement_text(
            template,
            severity,
            &effects,
            required_effect,
            observed_daily_flow,
        );
        let draft = db::EventDraft {
            event_date: event_date.clone(),
            name: template.name.to_owned(),
            hero: template.hero.to_owned(),
            direction,
            severity: i64::from(severity),
            target_effect_jc: required_effect,
            forecast_flow_jc: observed_daily_flow,
            expected_effect_jc,
            monetary_stock_before: before.monetary_stock,
            effects,
            announcement,
            starts_at,
            ends_at,
            created_at: now,
        };
        let activated = self
            .repository
            .activate_event_atomic(Some(guild_id), &draft)?;
        self.ensure_activation_snapshot(guild_id, &event_date, now)?;
        Ok((
            Some(activated.event),
            activated.created,
            policy.target_annual_rate,
        ))
    }

    pub fn seconds_until_next_trigger_at(&self, now: i64) -> Result<i64, SqliteEconomyEventError> {
        Ok(self.config.seconds_until_next_trigger(now)?)
    }

    /// Apply the active event's reward multiplier to an already scaled amount.
    pub fn adjust_reward_at(
        &self,
        guild_id: i64,
        amount: i64,
        now: i64,
    ) -> Result<i64, SqliteEconomyEventError> {
        if amount <= 0 || !self.config.enabled {
            return Ok(amount);
        }
        let multiplier = self.effects_at(guild_id, now)?.reward_multiplier;
        Ok(apply_reward_multiplier(amount, multiplier))
    }

    /// The active event's effects; neutral when no event covers `now`.
    pub fn effects_at(
        &self,
        guild_id: i64,
        now: i64,
    ) -> Result<db::EventEffects, SqliteEconomyEventError> {
        if !self.config.enabled {
            return Ok(db::EventEffects::default());
        }
        let event_date = self.config.event_date_for_timestamp(now)?;
        Ok(self
            .repository
            .get_event_for_date(Some(guild_id), &event_date)?
            .filter(|event| event.starts_at <= now && now < event.ends_at)
            .map(|event| event.effects)
            .unwrap_or_default())
    }

    #[must_use]
    pub fn pending_announcement_slot(event: &db::EconomyEvent, now: i64) -> Option<&'static str> {
        if event.announced_at.is_none() {
            return Some("initial");
        }
        if event.reminder_announced_at.is_some() {
            return None;
        }
        let reminder_at = event.starts_at + SECOND_ANNOUNCEMENT_DELAY_SECONDS;
        (reminder_at <= now && now < event.ends_at).then_some("reminder")
    }

    pub fn mark_event_announced_at(
        &self,
        guild_id: i64,
        event_id: i64,
        now: i64,
    ) -> Result<bool, SqliteEconomyEventError> {
        Ok(self
            .repository
            .mark_event_announced(Some(guild_id), event_id, now)?)
    }

    pub fn mark_event_reminder_announced_at(
        &self,
        guild_id: i64,
        event_id: i64,
        now: i64,
    ) -> Result<bool, SqliteEconomyEventError> {
        Ok(self
            .repository
            .mark_event_reminder_announced(Some(guild_id), event_id, now)?)
    }

    fn ensure_activation_snapshot(
        &self,
        guild_id: i64,
        event_date: &str,
        now: i64,
    ) -> Result<(), SqliteEconomyEventError> {
        let already_captured = self
            .repository
            .get_latest_snapshot(Some(guild_id))?
            .is_some_and(|snapshot| snapshot.snapshot_date == event_date);
        if !already_captured {
            let after = self.repository.capture_balance_sheet(Some(guild_id))?;
            self.repository
                .save_snapshot(Some(guild_id), event_date, &after, now)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use super::db::{BalanceSheet, EconomyEvent, EventDirection, EventDraft, EventEffects};
    use super::*;
    use crate::test_support::{FastTestDatabase, fast_migrated_database, open_test_database};

    const GUILD: i64 = 8_871;
    const DATE: &str = "2026-07-18";
    const DAY: i64 = 86_400;

    struct Fixture {
        database: FastTestDatabase,
        service: SqliteEconomyEventService,
    }

    fn fixture(config: EconomyEventConfig) -> Fixture {
        let database = fast_migrated_database();
        let service = SqliteEconomyEventService::new(database.path(), config);
        Fixture { database, service }
    }

    impl Fixture {
        fn repository(&self) -> &db::EconomyEventRepository {
            &self.service.repository
        }

        fn ensure(&self, now: i64) -> (Option<EconomyEvent>, bool, f64) {
            self.service
                .ensure_daily_event_with_target_at(GUILD, now)
                .expect("ensure daily event")
        }

        fn store_event(
            &self,
            event_date: &str,
            (starts_at, ends_at): (i64, i64),
            effects: EventEffects,
        ) -> EconomyEvent {
            self.repository()
                .activate_event_atomic(
                    Some(GUILD),
                    &EventDraft {
                        event_date: event_date.to_owned(),
                        name: "Focused event".to_owned(),
                        hero: "Axe".to_owned(),
                        direction: EventDirection::Neutral,
                        severity: 1,
                        target_effect_jc: 0,
                        forecast_flow_jc: 0,
                        expected_effect_jc: 0,
                        monetary_stock_before: 0,
                        effects,
                        announcement: "Focused event".to_owned(),
                        starts_at,
                        ends_at,
                        created_at: starts_at,
                    },
                )
                .expect("store event")
                .event
        }

        fn stored_event(&self, event_date: &str) -> Option<EconomyEvent> {
            self.repository()
                .get_event_for_date(Some(GUILD), event_date)
                .expect("read event")
        }
    }

    fn window(event_date: &str) -> (i64, i64) {
        EconomyEventConfig::default()
            .event_window(event_date)
            .expect("event window")
    }

    fn rewards(reward_multiplier: f64) -> EventEffects {
        EventEffects {
            reward_multiplier,
            ..EventEffects::default()
        }
    }

    #[test]
    fn the_daily_event_is_created_once_at_the_trigger() {
        let fixture = fixture(EconomyEventConfig::default());
        let trigger = window(DATE).0;

        assert_eq!(fixture.ensure(trigger - 60), (None, false, 0.05));
        assert_eq!(fixture.stored_event("2026-07-17"), None);

        let (event, created, _) = fixture.ensure(trigger);
        let event = event.expect("event at the trigger");
        assert!(created);
        assert_eq!(
            (event.event_date.as_str(), event.starts_at),
            (DATE, trigger)
        );
        // Without a seven-day-old snapshot there is no trend to correct.
        assert_eq!(
            (event.direction, event.severity),
            (EventDirection::Neutral, 1)
        );
        let snapshot = fixture
            .repository()
            .get_latest_snapshot(Some(GUILD))
            .expect("read snapshot")
            .expect("activation snapshot");
        assert_eq!(snapshot.snapshot_date, DATE);

        let (again, created, _) = fixture.ensure(trigger);
        assert!(!created);
        assert_eq!(again.expect("stored event").event_id, event.event_id);
    }

    #[test]
    fn the_prior_event_stays_in_force_until_the_trigger() {
        let fixture = fixture(EconomyEventConfig::default());
        let trigger = window(DATE).0;
        let prior = fixture.store_event("2026-07-17", window("2026-07-17"), rewards(0.8));
        fixture.store_event(DATE, window(DATE), rewards(0.6));

        let (event, created, _) = fixture.ensure(trigger - 60);
        assert!(!created);
        assert_eq!(event.expect("prior event").event_id, prior.event_id);
        for (now, expected) in [(trigger - 1, 0.8), (trigger, 0.6)] {
            let effects = fixture
                .service
                .effects_at(GUILD, now)
                .expect("read effects");
            assert_eq!(effects.reward_multiplier, expected);
        }
    }

    #[test]
    fn a_large_weekly_rise_brings_a_level_five_deflationary_event() {
        let fixture = fixture(EconomyEventConfig::default());
        let trigger = window(DATE).0;
        let connection = open_test_database(fixture.database.path());
        for (discord_id, balance) in [(1, 1_000), (2, 500)] {
            connection
                .execute(
                    "INSERT INTO players (guild_id, discord_id, discord_username, jopacoin_balance)
                     VALUES (?1, ?2, 'Player', ?3)",
                    params![GUILD, discord_id, balance],
                )
                .expect("add player");
        }
        connection
            .execute(
                "INSERT INTO nonprofit_fund (guild_id, total_collected) VALUES (?1, 1000)",
                [GUILD],
            )
            .expect("fund the reserve");
        fixture
            .repository()
            .save_snapshot(
                Some(GUILD),
                "2026-07-11",
                &BalanceSheet {
                    monetary_stock: 1_000,
                    ..BalanceSheet::default()
                },
                trigger - 7 * DAY,
            )
            .expect("seven-day-old snapshot");
        let before = fixture
            .repository()
            .capture_balance_sheet(Some(GUILD))
            .expect("read balances");
        assert_eq!(before.monetary_stock, 2_500);

        let event = fixture.ensure(trigger).0.expect("event at the trigger");
        assert_eq!(
            (event.direction, event.severity),
            (EventDirection::Deflationary, 5)
        );
        let template = EVENT_CATALOG
            .into_iter()
            .find(|template| template.name == event.name)
            .expect("catalog event");
        let reward_at = |severity| {
            fixture
                .service
                .config
                .effects_for(template, severity, &before)
                .reward_multiplier
        };
        assert_eq!(event.effects.reward_multiplier, reward_at(5));
        assert_ne!(event.effects.reward_multiplier, reward_at(4));
    }

    #[test]
    fn a_disabled_controller_creates_nothing_and_leaves_rewards_alone() {
        let fixture = fixture(EconomyEventConfig {
            enabled: false,
            ..EconomyEventConfig::default()
        });
        let trigger = window(DATE).0;
        assert_eq!(fixture.ensure(trigger), (None, false, 0.05));
        fixture.store_event(DATE, window(DATE), rewards(0.5));
        assert_eq!(
            fixture.service.effects_at(GUILD, trigger).expect("effects"),
            EventEffects::default()
        );
        assert_eq!(
            fixture
                .service
                .adjust_reward_at(GUILD, 100, trigger)
                .expect("reward"),
            100
        );
    }

    #[test]
    fn the_configured_annual_target_is_the_one_announced() {
        let fixture = fixture(EconomyEventConfig {
            normal_annual_rate: 0.15,
            ..EconomyEventConfig::default()
        });
        assert_eq!(fixture.ensure(window(DATE).0).2, 0.15);
    }

    #[test]
    fn effects_apply_only_inside_the_event_window() {
        let fixture = fixture(EconomyEventConfig::default());
        let trigger = window(DATE).0;
        assert_eq!(
            fixture.service.effects_at(GUILD, trigger).expect("effects"),
            EventEffects::default()
        );
        let effects = EventEffects {
            bet_payout_multiplier: 0.73,
            ..rewards(1.15)
        };
        fixture.store_event(DATE, (trigger + 60, trigger + 120), effects.clone());
        for (now, expected, reward) in [
            (trigger + 59, EventEffects::default(), 100),
            (trigger + 60, effects, 115),
            (trigger + 120, EventEffects::default(), 100),
        ] {
            assert_eq!(
                fixture.service.effects_at(GUILD, now).expect("effects"),
                expected
            );
            assert_eq!(
                fixture
                    .service
                    .adjust_reward_at(GUILD, 100, now)
                    .expect("reward"),
                reward
            );
        }
    }

    #[test]
    fn an_event_is_announced_once_and_reminded_once_twelve_hours_in() {
        let fixture = fixture(EconomyEventConfig::default());
        let (starts_at, ends_at) = window(DATE);
        let reminder_at = starts_at + SECOND_ANNOUNCEMENT_DELAY_SECONDS;
        let slot = |now| {
            let event = fixture.stored_event(DATE).expect("stored event");
            SqliteEconomyEventService::pending_announcement_slot(&event, now)
        };
        let event = fixture.store_event(DATE, (starts_at, ends_at), EventEffects::default());

        assert_eq!(slot(starts_at), Some("initial"));
        assert!(
            fixture
                .service
                .mark_event_announced_at(GUILD, event.event_id, starts_at)
                .expect("mark announced")
        );
        assert_eq!(slot(reminder_at - 1), None);
        assert_eq!(slot(reminder_at), Some("reminder"));
        assert_eq!(slot(ends_at), None);
        assert!(
            fixture
                .service
                .mark_event_reminder_announced_at(GUILD, event.event_id, reminder_at)
                .expect("mark reminded")
        );
        assert_eq!(slot(reminder_at + 1), None);
    }
}
