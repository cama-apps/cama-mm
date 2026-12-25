//! Rating-history reads and the recalibration that resets a player's rating
//! uncertainty.

use std::path::{Path, PathBuf};

use cama_db_core::increment_openskill_revision;
use cama_domain::openskill::{CamaOpenSkillSystem, OPENSKILL_ALGORITHM_VERSION};
use cama_domain::rating::{MAX_GLICKO_RD, cap_glicko_rd};
use chrono::Utc;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use crate::open_runtime_connection;

/// Games a player needs before the first recalibration.
const RECALIBRATION_MIN_GAMES: i64 = 5;

/// Nullable rating values needed by the profile chart, which keeps rows where
/// Glicko is absent but an OpenSkill snapshot exists.
#[derive(Clone, Debug, PartialEq)]
pub struct RatingChartEntry {
    pub rating: Option<f64>,
    pub openskill_mu: Option<f64>,
    pub won: Option<bool>,
}

/// The per-match rating snapshot consumed by post-match debrief selection.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchRatingHistoryEntry {
    pub discord_id: i64,
    pub rating_before: Option<f64>,
    pub rating_after: Option<f64>,
    pub openskill_mu_before: Option<f64>,
    pub openskill_mu_after: Option<f64>,
    pub expected_team_win_prob: Option<f64>,
}

/// Repository for the existing `rating_history` table.
#[derive(Clone, Debug)]
pub struct RatingHistoryRepository {
    path: PathBuf,
}

impl RatingHistoryRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    /// Return the nullable Glicko/OpenSkill snapshots used by profile chart
    /// rendering, newest first.
    pub fn get_rating_chart_history(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<RatingChartEntry>, rusqlite::Error> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(
            "SELECT rating, os_mu_after, won
             FROM rating_history
             WHERE discord_id = ?1 AND guild_id = ?2
             ORDER BY timestamp DESC
             LIMIT ?3",
        )?;
        statement
            .query_map(
                params![
                    discord_id,
                    cama_domain::guild::normalize_guild_id(guild_id),
                    limit
                ],
                |row| {
                    Ok(RatingChartEntry {
                        rating: row.get(0)?,
                        openskill_mu: row.get(1)?,
                        won: row.get(2)?,
                    })
                },
            )?
            .collect()
    }

    /// Return the rating snapshots for one settled match in stable player
    /// order.  The Match provider uses this read only after the core match
    /// transaction commits, so a retry observes the same durable facts.
    pub fn get_match_rating_history(
        &self,
        match_id: i64,
        guild_id: Option<i64>,
    ) -> Result<Vec<MatchRatingHistoryEntry>, rusqlite::Error> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(
            "SELECT discord_id, rating_before, rating, os_mu_before,
                    os_mu_after, expected_team_win_prob
             FROM rating_history
             WHERE match_id = ?1 AND guild_id = ?2
             ORDER BY discord_id",
        )?;
        statement
            .query_map(
                params![match_id, cama_domain::guild::normalize_guild_id(guild_id)],
                |row| {
                    Ok(MatchRatingHistoryEntry {
                        discord_id: row.get(0)?,
                        rating_before: row.get(1)?,
                        rating_after: row.get(2)?,
                        openskill_mu_before: row.get(3)?,
                        openskill_mu_after: row.get(4)?,
                        expected_team_win_prob: row.get(5)?,
                    })
                },
            )?
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecalibrationConfig {
    pub cooldown_seconds: i64,
    pub initial_rd: f64,
    pub initial_volatility: f64,
    /// Fingerprint of the deployment's configured OpenSkill system.
    pub openskill_algorithm_fingerprint: String,
}

/// Why a recalibration did not happen. Nothing was written.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecalibrationRejection {
    NotRegistered,
    NoRating,
    InsufficientGames { games_played: i64, min_games: i64 },
    OnCooldown { cooldown_ends_at: i64 },
    InsufficientBalance { cost: i64, balance: i64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecalibrationSuccess {
    pub cost: i64,
    pub rating: f64,
    pub old_rd: f64,
    pub new_rd: f64,
    pub old_os_sigma: Option<f64>,
    pub new_os_sigma: Option<f64>,
    pub total_recalibrations: i64,
    pub cooldown_ends_at: i64,
}

pub type RecalibrationOutcome = Result<RecalibrationSuccess, RecalibrationRejection>;

/// Resets rating uncertainty for `/shop` purchases and the admin command.
#[derive(Clone, Debug)]
pub struct RecalibrationRepository {
    path: PathBuf,
    config: RecalibrationConfig,
}

impl RecalibrationRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>, config: RecalibrationConfig) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            config,
        }
    }

    /// Recalibrate for free.
    pub fn recalibrate(
        &self,
        discord_id: i64,
        guild_id: i64,
        now: i64,
    ) -> Result<RecalibrationOutcome, rusqlite::Error> {
        self.execute(discord_id, guild_id, now, None)
    }

    /// Recalibrate for `base_cost`, less the discount of an unspent Island
    /// drawn on `mana_day`.
    pub fn purchase(
        &self,
        discord_id: i64,
        guild_id: i64,
        now: i64,
        base_cost: i64,
        mana_day: &str,
    ) -> Result<RecalibrationOutcome, rusqlite::Error> {
        self.execute(discord_id, guild_id, now, Some((base_cost, mana_day)))
    }

    /// Check eligibility, charge the player, reset both rating systems'
    /// uncertainty and advance the durable counter in one `BEGIN IMMEDIATE`
    /// transaction.
    fn execute(
        &self,
        discord_id: i64,
        guild_id: i64,
        now: i64,
        shop_price: Option<(i64, &str)>,
    ) -> Result<RecalibrationOutcome, rusqlite::Error> {
        let mut connection = open_runtime_connection(&self.path)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let player = match eligible_player(&transaction, discord_id, guild_id)? {
            Ok(player) => player,
            Err(rejection) => return Ok(Err(rejection)),
        };
        let (last_at, total) = transaction
            .query_row(
                "SELECT COALESCE(last_recalibration_at, 0), COALESCE(total_recalibrations, 0)
                 FROM recalibration_state
                 WHERE discord_id = ?1 AND guild_id = ?2",
                params![discord_id, guild_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?
            .unwrap_or((0, 0));
        // An admin reset stores zero.
        let cooldown_ends_at = last_at.saturating_add(self.config.cooldown_seconds);
        if last_at != 0 && now < cooldown_ends_at {
            return Ok(Err(RecalibrationRejection::OnCooldown { cooldown_ends_at }));
        }
        let cost = match shop_price {
            Some((base_cost, mana_day)) => {
                match charge_shop_price(&transaction, discord_id, guild_id, base_cost, mana_day)? {
                    Ok(cost) => cost,
                    Err(rejection) => return Ok(Err(rejection)),
                }
            }
            None => 0,
        };

        let new_rd = player.rd.max(self.config.initial_rd).min(MAX_GLICKO_RD);
        let new_os_sigma = player.os_sigma.map(|_| CamaOpenSkillSystem::DEFAULT_SIGMA);
        let fingerprint = self.config.openskill_algorithm_fingerprint.as_str();
        transaction.execute(
            "UPDATE players
             SET glicko_rd = ?1, glicko_volatility = ?2,
                 os_sigma = COALESCE(?3, os_sigma),
                 os_rating_version = CASE
                     WHEN ?3 IS NULL THEN os_rating_version ELSE ?4
                 END,
                 os_algorithm_fingerprint = CASE
                     WHEN ?3 IS NULL THEN os_algorithm_fingerprint ELSE ?5
                 END,
                 updated_at = CURRENT_TIMESTAMP
             WHERE discord_id = ?6 AND guild_id = ?7",
            params![
                new_rd,
                self.config.initial_volatility,
                new_os_sigma,
                OPENSKILL_ALGORITHM_VERSION,
                fingerprint,
                discord_id,
                guild_id
            ],
        )?;
        let total_recalibrations = total.saturating_add(1);
        transaction.execute(
            "INSERT INTO recalibration_state (
                 discord_id, guild_id, last_recalibration_at,
                 total_recalibrations, rating_at_recalibration, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, CURRENT_TIMESTAMP)
             ON CONFLICT(discord_id, guild_id) DO UPDATE SET
                 last_recalibration_at = excluded.last_recalibration_at,
                 total_recalibrations = excluded.total_recalibrations,
                 rating_at_recalibration = excluded.rating_at_recalibration,
                 updated_at = CURRENT_TIMESTAMP",
            params![
                discord_id,
                guild_id,
                now,
                total_recalibrations,
                player.rating
            ],
        )?;
        if let Some(new_os_sigma) = new_os_sigma {
            transaction.execute(
                "INSERT INTO openskill_rating_events (
                     guild_id,discord_id,event_type,value,event_at,reason,actor_id,
                     os_algorithm_version,os_algorithm_fingerprint
                 ) VALUES (?1,?2,'set_sigma',?3,?4,'player_recalibration',?2,?5,?6)",
                params![
                    guild_id,
                    discord_id,
                    new_os_sigma,
                    chrono::DateTime::from_timestamp(now, 0)
                        .unwrap_or_else(Utc::now)
                        .to_rfc3339(),
                    OPENSKILL_ALGORITHM_VERSION,
                    fingerprint,
                ],
            )?;
            increment_openskill_revision(&transaction, guild_id)?;
        }
        transaction.commit()?;
        Ok(Ok(RecalibrationSuccess {
            cost,
            rating: player.rating,
            old_rd: player.rd,
            new_rd,
            old_os_sigma: player.os_sigma,
            new_os_sigma,
            total_recalibrations,
            cooldown_ends_at: now.saturating_add(self.config.cooldown_seconds),
        }))
    }
}

struct EligiblePlayer {
    rating: f64,
    rd: f64,
    os_sigma: Option<f64>,
}

fn eligible_player(
    transaction: &Transaction<'_>,
    discord_id: i64,
    guild_id: i64,
) -> Result<Result<EligiblePlayer, RecalibrationRejection>, rusqlite::Error> {
    let Some((rating, rd, volatility, os_sigma, games_played)) = transaction
        .query_row(
            "SELECT glicko_rating,glicko_rd,glicko_volatility,os_sigma,
                    COALESCE(wins,0)+COALESCE(losses,0)
             FROM players WHERE discord_id=?1 AND guild_id=?2",
            params![discord_id, guild_id],
            |row| {
                Ok((
                    row.get::<_, Option<f64>>(0)?,
                    row.get::<_, Option<f64>>(1)?,
                    row.get::<_, Option<f64>>(2)?,
                    row.get::<_, Option<f64>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(Err(RecalibrationRejection::NotRegistered));
    };
    let (Some(rating), Some(rd), Some(_)) = (rating, rd, volatility) else {
        return Ok(Err(RecalibrationRejection::NoRating));
    };
    if games_played < RECALIBRATION_MIN_GAMES {
        return Ok(Err(RecalibrationRejection::InsufficientGames {
            games_played,
            min_games: RECALIBRATION_MIN_GAMES,
        }));
    }
    Ok(Ok(EligiblePlayer {
        rating,
        rd: cap_glicko_rd(rd),
        os_sigma,
    }))
}

fn charge_shop_price(
    transaction: &Transaction<'_>,
    discord_id: i64,
    guild_id: i64,
    base_cost: i64,
    mana_day: &str,
) -> Result<Result<i64, RecalibrationRejection>, rusqlite::Error> {
    let island: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM player_mana WHERE discord_id=?1 AND guild_id=?2
         AND current_land='Island' AND assigned_date=?3 AND consumed_today=0)",
        params![discord_id, guild_id, mana_day],
        |row| row.get(0),
    )?;
    let price = if island {
        (base_cost as f64 * 0.9).floor() as i64
    } else {
        base_cost
    };
    let cost = price.max(1);
    if cama_db_core::shop_purchase::try_spend(
        transaction,
        discord_id,
        guild_id,
        cost,
        "shop_recalibrate",
        "shop recalibration purchase",
    )? {
        return Ok(Ok(cost));
    }
    let balance = cama_db_core::balances::player_balance(transaction, discord_id, guild_id)?
        .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    Ok(Err(RecalibrationRejection::InsufficientBalance {
        cost,
        balance,
    }))
}

#[cfg(test)]
#[path = "rating_history/tests.rs"]
mod tests;
