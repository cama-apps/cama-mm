//! Complete read-only projections for the live `/wrapped` story.
//!
//! These queries mirror `repositories.wrapped_repository.WrappedRepository`
//! against the Rust-migrated schema.  The command is intentionally read-only:
//! generation state is held by Discord for ten minutes and no Wrapped query
//! mutates match, economy, or rating history.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cama_domain::wrapped_distinct::{DistinctMatch, DistinctPlayer};
use rusqlite::{OptionalExtension, params};
use thiserror::Error;

use crate::open_runtime_connection;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WrappedServerSummary {
    pub total_matches: i64,
    pub total_players: i64,
    pub unique_heroes: i64,
    pub total_wagered: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WrappedPlayerStats {
    pub discord_id: i64,
    pub discord_username: String,
    pub games_played: i64,
    pub wins: i64,
    pub losses: i64,
    pub avg_gpm: f64,
    pub avg_xpm: f64,
    pub avg_kda: f64,
    pub total_kills: i64,
    pub total_deaths: i64,
    pub total_assists: i64,
    pub total_wards: i64,
    pub total_fantasy: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WrappedHeroStats {
    pub hero_id: i64,
    pub picks: i64,
    pub wins: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WrappedPlayerHeroStats {
    pub discord_id: i64,
    pub hero_id: i64,
    pub picks: i64,
    pub wins: i64,
    pub total_kills: i64,
    pub total_deaths: i64,
    pub total_assists: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WrappedRatingChange {
    pub discord_id: i64,
    pub discord_username: String,
    pub first_rating: f64,
    pub last_rating: f64,
    pub rating_change: f64,
    pub rating_variance: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WrappedBettingStats {
    pub discord_id: i64,
    pub discord_username: String,
    pub total_bets: i64,
    pub total_wagered: i64,
    pub net_pnl: i64,
    pub wins: i64,
    pub losses: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrappedBetsAgainst {
    pub discord_id: i64,
    pub discord_username: String,
    pub bets_against: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrappedBankruptcy {
    pub discord_id: i64,
    pub discord_username: String,
    pub bankruptcy_count: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WrappedYearMatch {
    pub match_id: i64,
    pub discord_id: i64,
    pub hero_id: Option<i64>,
    pub kills: Option<i64>,
    pub deaths: Option<i64>,
    pub assists: Option<i64>,
    pub last_hits: Option<i64>,
    pub denies: Option<i64>,
    pub gpm: Option<i64>,
    pub xpm: Option<i64>,
    pub hero_damage: Option<i64>,
    pub tower_damage: Option<i64>,
    pub hero_healing: Option<i64>,
    pub obs_placed: Option<i64>,
    pub sen_placed: Option<i64>,
    pub stuns: Option<f64>,
    pub towers_killed: Option<i64>,
    pub won: Option<bool>,
    pub match_date: Option<String>,
    pub duration_seconds: Option<i64>,
    pub valve_match_id: Option<i64>,
    pub side: Option<String>,
    pub radiant_score: Option<i64>,
    pub dire_score: Option<i64>,
    pub enrichment_present: bool,
    pub actions_per_min: Option<f64>,
    pub courier_kills: Option<i64>,
    pub pings: Option<i64>,
    pub rapier_count: i64,
    pub lane_role: Option<i32>,
    pub comeback: Option<f64>,
    pub throw: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WrappedRatingPoint {
    pub rating: Option<f64>,
    pub rating_before: Option<f64>,
    pub os_mu_after: Option<f64>,
    pub won: Option<bool>,
    pub timestamp: String,
}

#[derive(Debug, Error)]
pub enum WrappedLiveRepositoryError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
}

/// `{"blink":1,"tango":2}` sorted by key; `{}` is a parsed log with no
/// purchase, and malformed text is unknown.
fn parse_item_counts(raw: &str) -> Option<Vec<(String, i64)>> {
    serde_json::from_str::<BTreeMap<String, i64>>(raw)
        .map(|counts| counts.into_iter().collect())
        .ok()
}

#[derive(Clone, Debug)]
pub struct WrappedLiveRepository {
    path: PathBuf,
}

impl WrappedLiveRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    pub fn server_summary(
        &self,
        guild_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<WrappedServerSummary, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let (total_matches, total_players, unique_heroes) = connection.query_row(
            "SELECT COUNT(DISTINCT m.match_id),
                    COUNT(DISTINCT mp.discord_id),
                    COUNT(DISTINCT mp.hero_id)
               FROM matches AS m
               JOIN match_participants AS mp ON mp.match_id = m.match_id AND mp.guild_id = m.guild_id
              WHERE m.winning_team IS NOT NULL
                AND m.guild_id = ?1
                AND datetime(m.match_date, 'auto') >= datetime(?2, 'unixepoch')
                AND datetime(m.match_date, 'auto') < datetime(?3, 'unixepoch')",
            params![guild_id, start_ts, end_ts],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let total_wagered = connection.query_row(
            "SELECT COALESCE(SUM(b.amount * COALESCE(b.leverage, 1)), 0)
               FROM bets AS b
               JOIN matches AS m ON m.match_id = b.match_id AND m.guild_id = b.guild_id
              WHERE m.winning_team IS NOT NULL
                AND b.guild_id = ?1
                AND b.bet_time >= ?2
                AND b.bet_time < ?3",
            params![guild_id, start_ts, end_ts],
            |row| row.get(0),
        )?;
        Ok(WrappedServerSummary {
            total_matches,
            total_players,
            unique_heroes,
            total_wagered,
        })
    }

    pub fn player_stats(
        &self,
        guild_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<Vec<WrappedPlayerStats>, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(
            "SELECT mp.discord_id, p.discord_username,
                    COUNT(*),
                    SUM(CASE WHEN mp.won = 1 THEN 1 ELSE 0 END),
                    SUM(CASE WHEN mp.won = 0 THEN 1 ELSE 0 END),
                    COALESCE(AVG(mp.gpm), 0), COALESCE(AVG(mp.xpm), 0),
                    COALESCE(AVG(CASE WHEN mp.deaths > 0
                         THEN (CAST(mp.kills AS REAL) + mp.assists) / mp.deaths
                         ELSE mp.kills + mp.assists END), 0),
                    COALESCE(SUM(mp.kills), 0), COALESCE(SUM(mp.deaths), 0),
                    COALESCE(SUM(mp.assists), 0),
                    COALESCE(SUM(COALESCE(mp.obs_placed, 0) + COALESCE(mp.sen_placed, 0)), 0),
                    COALESCE(SUM(mp.fantasy_points), 0)
               FROM matches AS m
              CROSS JOIN match_participants AS mp ON mp.match_id = m.match_id AND mp.guild_id = m.guild_id
              CROSS JOIN players AS p ON p.discord_id = mp.discord_id AND p.guild_id = m.guild_id
              WHERE m.winning_team IS NOT NULL
                AND m.guild_id = ?1
                AND datetime(m.match_date, 'auto') >= datetime(?2, 'unixepoch')
                AND datetime(m.match_date, 'auto') < datetime(?3, 'unixepoch')
           GROUP BY mp.discord_id
           ORDER BY COUNT(*) DESC, mp.discord_id",
        )?;
        statement
            .query_map(params![guild_id, start_ts, end_ts], |row| {
                Ok(WrappedPlayerStats {
                    discord_id: row.get(0)?,
                    discord_username: row.get(1)?,
                    games_played: row.get(2)?,
                    wins: row.get(3)?,
                    losses: row.get(4)?,
                    avg_gpm: row.get(5)?,
                    avg_xpm: row.get(6)?,
                    avg_kda: row.get(7)?,
                    total_kills: row.get(8)?,
                    total_deaths: row.get(9)?,
                    total_assists: row.get(10)?,
                    total_wards: row.get(11)?,
                    total_fantasy: row.get(12)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn hero_stats(
        &self,
        guild_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<Vec<WrappedHeroStats>, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(
            "SELECT mp.hero_id, COUNT(*),
                    SUM(CASE WHEN mp.won = 1 THEN 1 ELSE 0 END)
               FROM match_participants AS mp
               JOIN matches AS m ON m.match_id = mp.match_id AND m.guild_id = mp.guild_id
              WHERE m.winning_team IS NOT NULL AND mp.hero_id IS NOT NULL
                AND m.guild_id = ?1
                AND datetime(m.match_date, 'auto') >= datetime(?2, 'unixepoch')
                AND datetime(m.match_date, 'auto') < datetime(?3, 'unixepoch')
           GROUP BY mp.hero_id ORDER BY COUNT(*) DESC",
        )?;
        statement
            .query_map(params![guild_id, start_ts, end_ts], |row| {
                Ok(WrappedHeroStats {
                    hero_id: row.get(0)?,
                    picks: row.get(1)?,
                    wins: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn player_hero_stats(
        &self,
        guild_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<Vec<WrappedPlayerHeroStats>, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(
            "SELECT mp.discord_id, mp.hero_id, COUNT(*),
                    SUM(CASE WHEN mp.won = 1 THEN 1 ELSE 0 END),
                    COALESCE(SUM(mp.kills), 0), COALESCE(SUM(mp.deaths), 0),
                    COALESCE(SUM(mp.assists), 0)
               FROM match_participants AS mp
               JOIN matches AS m ON m.match_id = mp.match_id AND m.guild_id = mp.guild_id
              WHERE m.winning_team IS NOT NULL AND mp.hero_id IS NOT NULL
                AND m.guild_id = ?1
                AND datetime(m.match_date, 'auto') >= datetime(?2, 'unixepoch')
                AND datetime(m.match_date, 'auto') < datetime(?3, 'unixepoch')
           GROUP BY mp.discord_id, mp.hero_id
           ORDER BY mp.discord_id, COUNT(*) DESC",
        )?;
        statement
            .query_map(params![guild_id, start_ts, end_ts], |row| {
                Ok(WrappedPlayerHeroStats {
                    discord_id: row.get(0)?,
                    hero_id: row.get(1)?,
                    picks: row.get(2)?,
                    wins: row.get(3)?,
                    total_kills: row.get(4)?,
                    total_deaths: row.get(5)?,
                    total_assists: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn rating_changes(
        &self,
        guild_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<Vec<WrappedRatingChange>, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(
            "WITH annual AS (
                 SELECT discord_id, id, rating_before, rating, julianday(timestamp, 'auto') AS at
                   FROM rating_history
                  WHERE guild_id = ?3
                    AND datetime(timestamp, 'auto') >= datetime(?1, 'unixepoch')
                    AND datetime(timestamp, 'auto') < datetime(?2, 'unixepoch')
             ), ranked AS (
                 SELECT annual.*,
                        ROW_NUMBER() OVER (
                            PARTITION BY discord_id ORDER BY rating_before IS NULL, at, id
                        ) AS first_row,
                        ROW_NUMBER() OVER (
                            PARTITION BY discord_id ORDER BY rating IS NULL, at DESC, id DESC
                        ) AS last_row
                   FROM annual
             )
             SELECT r.discord_id, p.discord_username,
                    MAX(CASE WHEN first_row = 1 THEN rating_before END) AS first_rating,
                    MAX(CASE WHEN last_row = 1 THEN rating END) AS last_rating,
                    AVG(rating * rating) - AVG(rating) * AVG(rating)
               FROM ranked AS r
               JOIN players AS p ON p.discord_id = r.discord_id AND p.guild_id = ?3
           GROUP BY r.discord_id
             HAVING first_rating IS NOT NULL AND last_rating IS NOT NULL
           ORDER BY last_rating - first_rating DESC, r.discord_id",
        )?;
        statement
            .query_map(params![start_ts, end_ts, guild_id], |row| {
                let first_rating = row.get(2)?;
                let last_rating = row.get(3)?;
                Ok(WrappedRatingChange {
                    discord_id: row.get(0)?,
                    discord_username: row.get(1)?,
                    first_rating,
                    last_rating,
                    rating_change: last_rating - first_rating,
                    rating_variance: row.get::<_, Option<f64>>(4)?.map(|value| value.max(0.0)),
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn betting_stats(
        &self,
        guild_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<Vec<WrappedBettingStats>, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(concat!(
            "WITH settled AS (",
            include_str!("gambling_stats/settled_dota_bets.sql"),
            ")
             SELECT b.discord_id, p.discord_username, COUNT(*),
                    SUM(b.effective_bet), SUM(b.net_profit), SUM(b.won), SUM(1 - b.won)
               FROM settled AS b
               JOIN players AS p ON p.discord_id = b.discord_id AND p.guild_id = b.guild_id
              WHERE b.guild_id = ?1
                AND b.bet_time >= ?2 AND b.bet_time < ?3
           GROUP BY b.discord_id ORDER BY 4 DESC, b.discord_id"
        ))?;
        statement
            .query_map(params![guild_id, start_ts, end_ts], |row| {
                Ok(WrappedBettingStats {
                    discord_id: row.get(0)?,
                    discord_username: row.get(1)?,
                    total_bets: row.get(2)?,
                    total_wagered: row.get(3)?,
                    net_pnl: row.get(4)?,
                    wins: row.get(5)?,
                    losses: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn bets_against(
        &self,
        guild_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<Vec<WrappedBetsAgainst>, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(
            "SELECT mp.discord_id, p.discord_username, COUNT(b.bet_id)
               FROM match_participants AS mp
               JOIN matches AS m ON m.match_id = mp.match_id AND m.guild_id = mp.guild_id
               JOIN bets AS b ON b.match_id = m.match_id AND b.guild_id = m.guild_id
                 AND b.discord_id != mp.discord_id
                 AND (((mp.side = 'radiant' OR (mp.side IS NULL AND mp.team_number = 1)) AND b.team_bet_on = 'dire')
                   OR ((mp.side = 'dire' OR (mp.side IS NULL AND mp.team_number = 2)) AND b.team_bet_on = 'radiant'))
               JOIN players AS p ON p.discord_id = mp.discord_id AND p.guild_id = ?1
              WHERE m.winning_team IS NOT NULL AND b.guild_id = ?1
                AND b.bet_time >= ?2 AND b.bet_time < ?3
           GROUP BY mp.discord_id ORDER BY COUNT(b.bet_id) DESC",
        )?;
        statement
            .query_map(params![guild_id, start_ts, end_ts], |row| {
                Ok(WrappedBetsAgainst {
                    discord_id: row.get(0)?,
                    discord_username: row.get(1)?,
                    bets_against: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn bankruptcies(
        &self,
        guild_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<Vec<WrappedBankruptcy>, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(
            // One declaration writes exactly one ledger row (the balance
            // reset trigger), so rows in the window are this year's events.
            // `related_id` holds the player, not an event id.
            "SELECT le.account_id, p.discord_username, COUNT(*) AS events
               FROM economy_ledger_entries AS le
               JOIN players AS p ON p.discord_id = le.account_id AND p.guild_id = ?1
              WHERE le.guild_id = ?1 AND le.account_type = 'player'
                AND le.related_type = 'bankruptcy'
                AND le.created_at >= ?2 AND le.created_at < ?3
           GROUP BY le.account_id
           ORDER BY events DESC, le.account_id ASC",
        )?;
        statement
            .query_map(params![guild_id, start_ts, end_ts], |row| {
                Ok(WrappedBankruptcy {
                    discord_id: row.get(0)?,
                    discord_username: row.get(1)?,
                    bankruptcy_count: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn player_year_matches(
        &self,
        discord_id: i64,
        guild_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<Vec<WrappedYearMatch>, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(
            "SELECT mp.match_id, mp.discord_id, mp.hero_id, mp.kills, mp.deaths,
                    mp.assists, mp.last_hits, mp.denies, mp.gpm, mp.xpm,
                    mp.hero_damage, mp.tower_damage, mp.hero_healing,
                    mp.obs_placed, mp.sen_placed, mp.stuns, mp.towers_killed,
                    mp.won, datetime(m.match_date, 'auto'), m.duration_seconds, m.valve_match_id,
                    mp.side, m.radiant_score, m.dire_score, wf.match_id,
                    wf.actions_per_min, wf.courier_kills, wf.pings,
                    COALESCE(wf.rapier_count, 0), wf.lane_role, wf.comeback, wf.throw
               FROM match_participants AS mp
               JOIN matches AS m ON m.match_id = mp.match_id AND m.guild_id = mp.guild_id
          LEFT JOIN wrapped_enrichment_facts AS wf
                 ON wf.guild_id = m.guild_id AND wf.match_id = mp.match_id
                AND wf.discord_id = mp.discord_id
              WHERE mp.discord_id = ?1 AND m.guild_id = ?2
                AND m.winning_team IS NOT NULL
                AND datetime(m.match_date, 'auto') >= datetime(?3, 'unixepoch')
                AND datetime(m.match_date, 'auto') < datetime(?4, 'unixepoch')
           ORDER BY julianday(m.match_date, 'auto'), m.match_id",
        )?;
        statement
            .query_map(params![discord_id, guild_id, start_ts, end_ts], |row| {
                Ok(WrappedYearMatch {
                    match_id: row.get(0)?,
                    discord_id: row.get(1)?,
                    hero_id: row.get(2)?,
                    kills: row.get(3)?,
                    deaths: row.get(4)?,
                    assists: row.get(5)?,
                    last_hits: row.get(6)?,
                    denies: row.get(7)?,
                    gpm: row.get(8)?,
                    xpm: row.get(9)?,
                    hero_damage: row.get(10)?,
                    tower_damage: row.get(11)?,
                    hero_healing: row.get(12)?,
                    obs_placed: row.get(13)?,
                    sen_placed: row.get(14)?,
                    stuns: row.get(15)?,
                    towers_killed: row.get(16)?,
                    won: row.get(17)?,
                    match_date: row.get(18)?,
                    duration_seconds: row.get(19)?,
                    valve_match_id: row.get(20)?,
                    side: row.get(21)?,
                    radiant_score: row.get(22)?,
                    dire_score: row.get(23)?,
                    enrichment_present: row.get::<_, Option<i64>>(24)?.is_some(),
                    actions_per_min: row.get(25)?,
                    courier_kills: row.get(26)?,
                    pings: row.get(27)?,
                    rapier_count: row.get(28)?,
                    lane_role: row.get(29)?,
                    comeback: row.get(30)?,
                    throw: row.get(31)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn rating_history(
        &self,
        discord_id: i64,
        guild_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<Vec<WrappedRatingPoint>, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(
            "SELECT rating, rating_before, os_mu_after, won, CAST(timestamp AS TEXT)
               FROM rating_history
              WHERE discord_id = ?1 AND guild_id = ?2
                AND datetime(timestamp, 'auto') >= datetime(?3, 'unixepoch')
                AND datetime(timestamp, 'auto') < datetime(?4, 'unixepoch')
           ORDER BY julianday(timestamp, 'auto') DESC, id DESC",
        )?;
        statement
            .query_map(params![discord_id, guild_id, start_ts, end_ts], |row| {
                Ok(WrappedRatingPoint {
                    rating: row.get(0)?,
                    rating_before: row.get(1)?,
                    os_mu_after: row.get(2)?,
                    won: row.get(3)?,
                    timestamp: row.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// One row per participant of every recorded guild match in the window,
    /// for registered players only, plus those players' time zones.
    pub fn guild_year_rows(
        &self,
        guild_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<(Vec<DistinctMatch>, Vec<DistinctPlayer>), WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        // Correction replays can leave several rating rows for one player and
        // match; the latest id is the one that stands. Walk the year's matches
        // and their rosters, then probe just that match's rating rows.
        let mut statement = connection.prepare(
            "SELECT mp.match_id, mp.discord_id, mp.side, mp.won, unixepoch(m.match_date, 'auto'),
                    m.duration_seconds, mp.hero_id, mp.kills, mp.deaths, mp.assists,
                    mp.last_hits, mp.gpm, mp.hero_damage, mp.hero_healing,
                    CASE WHEN mp.obs_placed IS NULL AND mp.sen_placed IS NULL THEN NULL
                         ELSE COALESCE(mp.obs_placed, 0) + COALESCE(mp.sen_placed, 0) END,
                    mp.camps_stacked, mp.rune_pickups, mp.stuns,
                    wf.match_id IS NOT NULL, wf.courier_kills, wf.pings,
                    wf.actions_per_min, wf.rapier_count, wf.buybacks, wf.item_counts,
                    wf.comeback, wf.throw,
                    rh.expected_team_win_prob, rh.rating - rh.rating_before,
                    p.timezone, mp.firstblood_claimed, mp.roshans_killed,
                    mp.derived_role, mp.last_hits_at_10, mp.teamfight_participation,
                    mp.net_worth, mp.denies, mp.tower_damage
               FROM matches AS m
              CROSS JOIN match_participants AS mp ON mp.match_id = m.match_id AND mp.guild_id = m.guild_id
              CROSS JOIN players AS p ON p.discord_id = mp.discord_id AND p.guild_id = m.guild_id
          LEFT JOIN wrapped_enrichment_facts AS wf
                 ON wf.guild_id = m.guild_id AND wf.match_id = mp.match_id
                AND wf.discord_id = mp.discord_id
          LEFT JOIN rating_history AS rh
                 ON rh.id = (SELECT MAX(r2.id) FROM rating_history AS r2 INDEXED BY idx_rating_history_match_id
                              WHERE r2.match_id = mp.match_id
                                AND r2.discord_id = mp.discord_id
                                AND r2.guild_id = m.guild_id)
              WHERE m.winning_team IS NOT NULL
                AND m.guild_id = ?1
                AND datetime(m.match_date, 'auto') >= datetime(?2, 'unixepoch')
                AND datetime(m.match_date, 'auto') < datetime(?3, 'unixepoch')
           ORDER BY julianday(m.match_date, 'auto'), mp.match_id, mp.discord_id",
        )?;
        let mut matches = Vec::new();
        let mut players = BTreeMap::new();
        let mut rows = statement.query(params![guild_id, start_ts, end_ts])?;
        while let Some(row) = rows.next()? {
            let discord_id: i64 = row.get(1)?;
            let item_counts: Option<String> = row.get(24)?;
            matches.push(DistinctMatch {
                match_id: row.get(0)?,
                discord_id,
                side: row.get(2)?,
                won: row.get::<_, Option<i64>>(3)?.map(|won| won != 0),
                finished_at: row.get(4)?,
                duration_seconds: row.get(5)?,
                hero_id: row.get(6)?,
                kills: row.get(7)?,
                deaths: row.get(8)?,
                assists: row.get(9)?,
                last_hits: row.get(10)?,
                gpm: row.get(11)?,
                hero_damage: row.get(12)?,
                hero_healing: row.get(13)?,
                wards: row.get(14)?,
                camps_stacked: row.get(15)?,
                rune_pickups: row.get(16)?,
                stuns: row.get(17)?,
                enriched: row.get(18)?,
                courier_kills: row.get(19)?,
                pings: row.get(20)?,
                actions_per_min: row.get(21)?,
                rapiers: row.get(22)?,
                buybacks: row.get(23)?,
                items: item_counts.as_deref().and_then(parse_item_counts),
                comeback: row.get(25)?,
                throw: row.get(26)?,
                expected_win: row.get(27)?,
                rating_delta: row.get(28)?,
                first_blood: row.get::<_, Option<i64>>(30)?.map(|claimed| claimed != 0),
                roshans: row.get(31)?,
                position: row
                    .get::<_, Option<String>>(32)?
                    .and_then(|role| role.trim().parse::<i64>().ok())
                    .filter(|position| (1..=5).contains(position)),
                last_hits_at_10: row.get(33)?,
                teamfight_participation: row.get(34)?,
                net_worth: row.get(35)?,
                denies: row.get(36)?,
                tower_damage: row.get(37)?,
            });
            players
                .entry(discord_id)
                .or_insert(row.get::<_, Option<String>>(29)?);
        }
        let players = players
            .into_iter()
            .map(|(discord_id, timezone)| DistinctPlayer {
                discord_id,
                timezone,
            })
            .collect();
        Ok((matches, players))
    }

    /// `(hero_id, games)` for each hero the opposing team banned in the
    /// player's recorded games in the window, most-banned first.
    ///
    /// `match_bans.team` is OpenDota's `picks_bans[].team`: 0 for Radiant and
    /// 1 for Dire. A participant on team 1 (`side = 'radiant'`) therefore
    /// faces the bans with `team = 1`, and one on team 2 (`side = 'dire'`)
    /// those with `team = 0`. `side` decides only when `team_number` is
    /// neither; a participant with no known team has no bans counted.
    pub fn bans_against(
        &self,
        guild_id: i64,
        discord_id: i64,
        start_ts: i64,
        end_ts: i64,
    ) -> Result<Vec<(i64, i64)>, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let mut statement = connection.prepare(
            "SELECT mb.hero_id, COUNT(DISTINCT mb.match_id) AS games
               FROM match_participants AS mp
               JOIN matches AS m ON m.match_id = mp.match_id AND m.guild_id = mp.guild_id
               JOIN players AS p ON p.discord_id = mp.discord_id AND p.guild_id = ?1
               JOIN match_bans AS mb
                 ON mb.match_id = mp.match_id
                AND mb.team = CASE WHEN mp.team_number = 1 THEN 1
                                   WHEN mp.team_number = 2 THEN 0
                                   WHEN mp.side = 'radiant' THEN 1
                                   WHEN mp.side = 'dire' THEN 0 END
              WHERE mp.discord_id = ?2
                AND m.winning_team IS NOT NULL
                AND m.guild_id = ?1
                AND datetime(m.match_date, 'auto') >= datetime(?3, 'unixepoch')
                AND datetime(m.match_date, 'auto') < datetime(?4, 'unixepoch')
           GROUP BY mb.hero_id
           ORDER BY games DESC, mb.hero_id ASC",
        )?;
        statement
            .query_map(params![guild_id, discord_id, start_ts, end_ts], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Radiant gold advantage per minute, when the match was parsed.
    pub fn gold_advantage(
        &self,
        guild_id: i64,
        match_id: i64,
    ) -> Result<Option<Vec<f64>>, WrappedLiveRepositoryError> {
        let connection = open_runtime_connection(&self.path)?;
        let raw: Option<String> = connection
            .query_row(
                "SELECT enrichment_data FROM matches WHERE match_id = ?1 AND guild_id = ?2",
                params![match_id, guild_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let series = raw
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|payload| {
                payload
                    .get("radiant_gold_adv")?
                    .as_array()?
                    .iter()
                    .map(serde_json::Value::as_f64)
                    .collect::<Option<Vec<_>>>()
            });
        Ok(series)
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::copy_migrated_database;
    use rusqlite::Connection;
    use tempfile::NamedTempFile;

    use super::*;

    #[test]
    fn annual_betting_uses_settled_outcomes_and_charges_tax_on_the_first_win() {
        let file = NamedTempFile::new().unwrap();
        copy_migrated_database(file.path()).unwrap();
        let db = Connection::open(file.path()).unwrap();
        db.execute_batch(
            "PRAGMA foreign_keys=OFF;
             INSERT INTO players(discord_id,guild_id,discord_username) VALUES(7,42,'Seven');
             INSERT INTO matches(match_id,team1_players,team2_players,winning_team,guild_id)
                VALUES(1,'[]','[]',1,42);
             INSERT INTO bet_settlement_taxes(match_id,guild_id,discord_id,vanity_tax,bankruptcy_penalty)
                VALUES(1,42,7,10,10);
             INSERT INTO bets(guild_id,match_id,discord_id,team_bet_on,amount,bet_time,payout)
                VALUES(42,1,7,'radiant',100,10,200),(42,1,7,'radiant',30,20,NULL),
                      (42,1,7,'dire',10,21,0);",
        ).unwrap();
        let repo = WrappedLiveRepository::new(file.path());
        let first = repo.betting_stats(42, 10, 20).unwrap().remove(0);
        assert_eq!((first.net_pnl, first.wins), (80, 1));
        let second = repo.betting_stats(42, 20, 22).unwrap().remove(0);
        assert_eq!((second.net_pnl, second.wins, second.losses), (20, 1, 1));
        let both = repo.betting_stats(42, 10, 22).unwrap().remove(0);
        assert_eq!((both.net_pnl, both.total_wagered), (100, 140));
        assert!(repo.betting_stats(99, 10, 22).unwrap().is_empty());
    }

    #[test]
    fn migrated_sqlite_projects_annual_summary_and_compact_enrichment() {
        let file = NamedTempFile::new().unwrap();
        copy_migrated_database(file.path()).unwrap();
        let connection = Connection::open(file.path()).unwrap();
        connection
            .pragma_update(None, "foreign_keys", false)
            .unwrap();
        connection
            .execute(
                "INSERT INTO players(discord_id,guild_id,discord_username) VALUES(7,42,'Seven')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO matches(match_id,team1_players,team2_players,winning_team,match_date,guild_id,duration_seconds)
                 VALUES(1,'[]','[]',1,'2026-06-01 00:00:00',42,2400)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO match_participants(match_id,discord_id,guild_id,won,hero_id,kills,deaths,assists,gpm,xpm)
                 VALUES(1,7,42,1,2,10,2,15,600,700)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO wrapped_enrichment_facts(guild_id,match_id,discord_id,actions_per_min,lane_role)
                 VALUES(42,1,7,321,2)",
                [],
            )
            .unwrap();
        drop(connection);

        let repository = WrappedLiveRepository::new(file.path());
        let start = 1_767_225_600;
        let end = 1_798_761_600;
        assert_eq!(
            repository
                .server_summary(42, start, end)
                .unwrap()
                .total_matches,
            1
        );
        let rows = repository.player_year_matches(7, 42, start, end).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].enrichment_present);
        assert_eq!(rows[0].actions_per_min, Some(321.0));
        assert_eq!(rows[0].lane_role, Some(2));
    }

    #[test]
    fn player_aggregate_preserves_python_null_kda_semantics() {
        let file = NamedTempFile::new().unwrap();
        copy_migrated_database(file.path()).unwrap();
        let connection = Connection::open(file.path()).unwrap();
        connection
            .pragma_update(None, "foreign_keys", false)
            .unwrap();
        connection
            .execute(
                "INSERT INTO players(discord_id,guild_id,discord_username) VALUES(7,42,'Seven')",
                [],
            )
            .unwrap();
        for match_id in 1..=2 {
            connection
                .execute(
                    "INSERT INTO matches(match_id,team1_players,team2_players,winning_team,match_date,guild_id)
                     VALUES(?1,'[]','[]',1,?2,42)",
                    params![match_id, format!("2026-0{match_id}-01 00:00:00")],
                )
                .unwrap();
        }
        connection
            .execute(
                "INSERT INTO match_participants(match_id,discord_id,guild_id,won,kills,deaths,assists)
                 VALUES(1,7,42,1,NULL,0,5),(2,7,42,0,5,0,5)",
                [],
            )
            .unwrap();
        drop(connection);
        let row = WrappedLiveRepository::new(file.path())
            .player_stats(42, 1_767_225_600, 1_798_761_600)
            .unwrap()
            .remove(0);
        assert_eq!(row.avg_kda, 10.0, "NULL row is excluded from SQLite AVG");
    }

    const START: i64 = 1_767_225_600;
    const END: i64 = 1_798_761_600;

    fn year_fixture() -> (NamedTempFile, Connection) {
        let file = NamedTempFile::new().unwrap();
        copy_migrated_database(file.path()).unwrap();
        let connection = Connection::open(file.path()).unwrap();
        connection
            .pragma_update(None, "foreign_keys", false)
            .unwrap();
        (file, connection)
    }

    fn add_match(
        connection: &Connection,
        match_id: i64,
        guild_id: i64,
        date: &str,
        players: &[i64],
    ) {
        connection
            .execute(
                "INSERT INTO matches(match_id,team1_players,team2_players,winning_team,match_date,guild_id,duration_seconds)
                 VALUES(?1,'[]','[]',1,?2,?3,2400)",
                params![match_id, date, guild_id],
            )
            .unwrap();
        for player in players {
            connection
                .execute(
                    "INSERT OR IGNORE INTO players(discord_id,guild_id,discord_username,timezone)
                     VALUES(?1,?2,'P','Europe/Berlin')",
                    params![player, guild_id],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO match_participants(match_id,discord_id,guild_id,won,side,hero_id,kills,deaths,assists,gpm)
                     VALUES(?1,?2,?3,1,'radiant',5,3,2,1,500)",
                    params![match_id, player, guild_id],
                )
                .unwrap();
        }
    }

    #[test]
    fn guild_year_rows_covers_every_participant_and_isolates_guilds() {
        let (file, db) = year_fixture();
        add_match(&db, 1, 42, "2026-03-14T21:05:00+00:00", &[7, 8]);
        add_match(&db, 2, 99, "2026-03-14 21:05:00", &[7, 9]);
        let (matches, players) = WrappedLiveRepository::new(file.path())
            .guild_year_rows(42, START, END)
            .unwrap();
        let mut ids: Vec<_> = matches.iter().map(|m| (m.match_id, m.discord_id)).collect();
        ids.sort_unstable();
        assert_eq!(ids, [(1, 7), (1, 8)]);
        assert_eq!(players.len(), 2);
        assert_eq!(players[0].timezone.as_deref(), Some("Europe/Berlin"));
        let row = &matches[0];
        assert_eq!(row.finished_at, Some(1_773_522_300));
        assert_eq!(row.side.as_deref(), Some("radiant"));
        assert_eq!((row.won, row.duration_seconds), (Some(true), Some(2400)));
        assert_eq!(
            (row.kills, row.gpm, row.hero_id),
            (Some(3), Some(500), Some(5))
        );
    }

    #[test]
    fn guild_year_rows_respects_year_bounds() {
        let (file, db) = year_fixture();
        add_match(&db, 1, 42, "2025-12-31T23:59:59+00:00", &[7]);
        add_match(&db, 2, 42, "2025-12-31 23:59:59", &[7]);
        add_match(&db, 3, 42, "2026-01-01 00:00:00", &[7]);
        add_match(&db, 4, 42, "2026-12-31T23:59:59+00:00", &[7]);
        add_match(&db, 5, 42, "2027-01-01T00:00:00+00:00", &[7]);
        add_match(&db, 6, 42, "2027-01-01 00:00:00", &[7]);
        let (matches, _) = WrappedLiveRepository::new(file.path())
            .guild_year_rows(42, START, END)
            .unwrap();
        let mut ids: Vec<_> = matches.iter().map(|m| m.match_id).collect();
        ids.sort_unstable();
        assert_eq!(ids, [3, 4]);
        let finished: Vec<_> = matches.iter().map(|m| m.finished_at).collect();
        assert!(finished.contains(&Some(START)));
        assert!(finished.contains(&Some(END - 1)));
    }

    #[test]
    fn annual_queries_use_utc_for_numeric_and_mixed_format_match_dates() {
        let (file, db) = year_fixture();
        for (id, date) in [
            (1, START.to_string()),
            (2, "2026-06-10T07:00:00Z".into()),
            (3, "2026-06-10 22:00:00".into()),
            (4, "2025-12-31T21:01:00-03:00".into()),
            (5, "2026-12-31T23:59:59-05:00".into()),
            (6, "2026-01-01T00:00:00+02:00".into()),
            (7, "2026-06-10 08:00:00.125".into()),
            (8, "2026-01-01T03:00:00+05:00".into()),
        ] {
            add_match(&db, id, 42, &date, &[7]);
            db.execute(
                "INSERT INTO match_bans(match_id,ban_index,team,hero_id) VALUES (?1,0,1,?1)",
                [id],
            )
            .unwrap();
        }
        let repo = WrappedLiveRepository::new(file.path());
        let summary = repo.server_summary(42, START, END).unwrap();
        assert_eq!(summary.total_matches, 5);
        assert_eq!(
            repo.player_stats(42, START, END).unwrap()[0].games_played,
            5
        );
        assert_eq!(repo.hero_stats(42, START, END).unwrap()[0].picks, 5);
        assert_eq!(repo.player_hero_stats(42, START, END).unwrap()[0].picks, 5);
        let games = repo.player_year_matches(7, 42, START, END).unwrap();
        assert_eq!(
            games.iter().map(|g| g.match_id).collect::<Vec<_>>(),
            [1, 4, 2, 7, 3]
        );
        assert_eq!(games[1].match_date.as_deref(), Some("2026-01-01 00:01:00"));
        let (rows, _) = repo.guild_year_rows(42, START, END).unwrap();
        assert_eq!(
            rows.iter().map(|g| g.match_id).collect::<Vec<_>>(),
            [1, 4, 2, 7, 3]
        );
        assert!(rows.iter().all(|g| g.finished_at.is_some()));
        assert_eq!(
            repo.bans_against(42, 7, START, END).unwrap(),
            [(1, 1), (2, 1), (3, 1), (4, 1), (7, 1)]
        );
    }

    #[test]
    fn annual_ratings_use_actual_time_then_history_id() {
        let (file, db) = year_fixture();
        db.execute_batch(
            "INSERT INTO players(discord_id,guild_id,discord_username) VALUES(7,42,'P');
             INSERT INTO rating_history(discord_id,guild_id,rating_before,rating,timestamp)
             VALUES(7,42,900,950,'2026-01-01T00:00:00+02:00'),
                   (7,42,1000,1100,'2025-12-31T22:00:00-02:00'),
                   (7,42,1100,1200,1767229200),
                   (7,42,1200,1300,'2026-01-01 02:00:00'),
                   (7,42,1300,1400,'2026-01-01 02:00:00'),
                   (7,42,1500,1600,'2026-12-31T23:59:59-02:00');",
        )
        .unwrap();
        let repo = WrappedLiveRepository::new(file.path());
        let ratings = repo.rating_history(7, 42, START, END).unwrap();
        assert_eq!(
            ratings.iter().filter_map(|r| r.rating).collect::<Vec<_>>(),
            [1400.0, 1300.0, 1200.0, 1100.0]
        );
        let change = repo.rating_changes(42, START, END).unwrap().remove(0);
        assert_eq!(
            (
                change.first_rating,
                change.last_rating,
                change.rating_change
            ),
            (1000.0, 1400.0, 400.0)
        );
    }

    #[test]
    fn annual_bets_and_participants_must_belong_to_the_match_guild() {
        let (file, db) = year_fixture();
        add_match(&db, 1, 42, "2026-06-10 22:00:00", &[7]);
        add_match(&db, 2, 99, "2026-06-10 22:00:00", &[7]);
        db.execute_batch(
            "INSERT INTO players(discord_id,guild_id,discord_username) VALUES(8,42,'P');
             INSERT INTO match_participants(match_id,discord_id,guild_id,side,hero_id)
                VALUES(1,8,99,'radiant',22);
             INSERT INTO bets(guild_id,match_id,discord_id,team_bet_on,amount,bet_time)
                VALUES(42,1,9,'dire',10,1767225601),(42,2,9,'dire',100,1767225601);
             INSERT INTO match_bans(match_id,ban_index,team,hero_id) VALUES(1,0,1,22);",
        )
        .unwrap();
        let repo = WrappedLiveRepository::new(file.path());
        let summary = repo.server_summary(42, START, END).unwrap();
        assert_eq!(
            (
                summary.total_matches,
                summary.total_players,
                summary.unique_heroes,
                summary.total_wagered
            ),
            (1, 1, 1, 10)
        );
        assert_eq!(repo.player_stats(42, START, END).unwrap().len(), 1);
        assert_eq!(repo.hero_stats(42, START, END).unwrap().len(), 1);
        assert_eq!(repo.player_hero_stats(42, START, END).unwrap().len(), 1);
        assert!(
            repo.player_year_matches(8, 42, START, END)
                .unwrap()
                .is_empty()
        );
        assert_eq!(repo.guild_year_rows(42, START, END).unwrap().0.len(), 1);
        assert!(repo.bans_against(42, 8, START, END).unwrap().is_empty());
        let against = repo.bets_against(42, START, END).unwrap();
        assert_eq!(against.len(), 1);
        assert_eq!((against[0].discord_id, against[0].bets_against), (7, 1));
    }

    #[test]
    fn guild_year_rows_keeps_unenriched_values_null() {
        let (file, db) = year_fixture();
        add_match(&db, 1, 42, "2026-03-14 21:05:00", &[7, 8]);
        db.execute(
            "UPDATE match_participants SET obs_placed=3, sen_placed=NULL WHERE discord_id=8",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO wrapped_enrichment_facts(guild_id,match_id,discord_id,actions_per_min,
                 courier_kills,pings,rapier_count,buybacks,item_counts)
             VALUES(42,1,8,250,1,9,2,3,'{\"magic_wand\":2,\"blink\":1}')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO rating_history(discord_id,guild_id,rating_before,rating,timestamp,match_id,expected_team_win_prob)
             VALUES(8,42,1500,1520,'2026-03-14 21:10:00',1,0.4),
                   (8,42,1520,1530,'2026-03-14 21:11:00',1,0.45)",
            [],
        )
        .unwrap();
        let (matches, _) = WrappedLiveRepository::new(file.path())
            .guild_year_rows(42, START, END)
            .unwrap();
        let bare = matches.iter().find(|m| m.discord_id == 7).unwrap();
        assert!(!bare.enriched);
        assert_eq!(bare.wards, None);
        assert_eq!(bare.items, None);
        assert_eq!(
            (
                bare.rapiers,
                bare.buybacks,
                bare.expected_win,
                bare.rating_delta
            ),
            (None, None, None, None)
        );
        let full = matches.iter().find(|m| m.discord_id == 8).unwrap();
        assert!(full.enriched);
        assert_eq!(full.wards, Some(3));
        assert_eq!(
            full.items,
            Some(vec![("blink".to_owned(), 1), ("magic_wand".to_owned(), 2)])
        );
        assert_eq!((full.rapiers, full.buybacks), (Some(2), Some(3)));
        assert_eq!((full.courier_kills, full.pings), (Some(1), Some(9)));
        assert_eq!(full.actions_per_min, Some(250.0));
        assert_eq!(full.expected_win, Some(0.45), "latest rating row wins");
        assert_eq!(full.rating_delta, Some(10.0));
        db.execute(
            "UPDATE wrapped_enrichment_facts SET item_counts='not json'",
            [],
        )
        .unwrap();
        let (matches, _) = WrappedLiveRepository::new(file.path())
            .guild_year_rows(42, START, END)
            .unwrap();
        let malformed = matches.iter().find(|m| m.discord_id == 8).unwrap();
        assert!(malformed.enriched);
        assert_eq!(malformed.items, None, "malformed counts are unknown");
        db.execute("UPDATE wrapped_enrichment_facts SET item_counts='{}'", [])
            .unwrap();
        let (matches, _) = WrappedLiveRepository::new(file.path())
            .guild_year_rows(42, START, END)
            .unwrap();
        let empty = matches.iter().find(|m| m.discord_id == 8).unwrap();
        assert_eq!(empty.items, Some(Vec::new()), "a parsed log bought nothing");
    }

    #[test]
    fn guild_year_rows_reads_first_blood_and_roshans() {
        let (file, db) = year_fixture();
        add_match(&db, 1, 42, "2026-03-14 21:05:00", &[7, 8, 9]);
        db.execute(
            "UPDATE match_participants SET firstblood_claimed=1, roshans_killed=2
              WHERE discord_id=8",
            [],
        )
        .unwrap();
        db.execute(
            "UPDATE match_participants SET firstblood_claimed=0, roshans_killed=0
              WHERE discord_id=9",
            [],
        )
        .unwrap();
        let (matches, _) = WrappedLiveRepository::new(file.path())
            .guild_year_rows(42, START, END)
            .unwrap();
        let row = |id: i64| matches.iter().find(|m| m.discord_id == id).unwrap();
        let facts = |id: i64| (row(id).first_blood, row(id).roshans);
        assert_eq!(facts(8), (Some(true), Some(2)));
        // A parsed zero is known; an unparsed game stays unknown.
        assert_eq!(facts(9), (Some(false), Some(0)));
        assert_eq!(facts(7), (None, None));
    }

    #[test]
    fn guild_year_rows_reads_position_and_laning_columns() {
        let (file, db) = year_fixture();
        add_match(
            &db,
            1,
            42,
            "2026-03-14 21:05:00",
            &[7, 8, 9, 10, 11, 12, 13],
        );
        db.execute_batch(
            "UPDATE match_participants
                SET derived_role='3', last_hits_at_10=61, teamfight_participation=0.625,
                    net_worth=18250, denies=14, tower_damage=3120
              WHERE discord_id=7;
             UPDATE match_participants
                SET derived_role='0', last_hits_at_10=0, teamfight_participation=0,
                    net_worth=0, denies=0, tower_damage=0
              WHERE discord_id=8;
             UPDATE match_participants SET derived_role='6' WHERE discord_id=9;
             UPDATE match_participants SET derived_role='carry' WHERE discord_id=10;
             -- The enrichment writer binds an integer; the column stores it as text.
             UPDATE match_participants SET derived_role=1 WHERE discord_id=12;
             UPDATE match_participants SET derived_role='5' WHERE discord_id=13;",
        )
        .unwrap();
        let (matches, _) = WrappedLiveRepository::new(file.path())
            .guild_year_rows(42, START, END)
            .unwrap();
        let row = |id: i64| matches.iter().find(|m| m.discord_id == id).unwrap();
        let laning = |id: i64| {
            let row = row(id);
            (
                row.last_hits_at_10,
                row.teamfight_participation,
                row.net_worth,
                row.denies,
                row.tower_damage,
            )
        };
        assert_eq!(row(7).position, Some(3));
        assert_eq!(
            laning(7),
            (Some(61), Some(0.625), Some(18_250), Some(14), Some(3_120))
        );
        // A stored zero is known; an unparsed game stays unknown.
        assert_eq!(laning(8), (Some(0), Some(0.0), Some(0), Some(0), Some(0)));
        assert_eq!(laning(11), (None, None, None, None, None));
        // Only a numeric position from 1 to 5 is a position.
        let positions: Vec<_> = (8..=13).map(|id| row(id).position).collect();
        assert_eq!(positions, [None, None, None, None, Some(1), Some(5)]);
    }

    fn bans_fixture() -> (NamedTempFile, Connection) {
        let (file, db) = year_fixture();
        db.execute_batch(
            "INSERT INTO players(discord_id,guild_id,discord_username)
                VALUES(7,42,'Seven'),(8,42,'Eight'),(7,99,'Seven');
             INSERT INTO matches(match_id,team1_players,team2_players,winning_team,match_date,guild_id)
                VALUES(1,'[]','[]',1,'2026-03-01 20:00:00',42),
                      (2,'[]','[]',2,'2026-03-02 20:00:00',42),
                      (3,'[]','[]',1,'2026-03-03 20:00:00',42),
                      (4,'[]','[]',1,'2026-03-04 20:00:00',42),
                      -- Unresolved, before the window, after it, and another guild.
                      (5,'[]','[]',NULL,'2026-03-05 20:00:00',42),
                      (6,'[]','[]',1,'2025-12-31 23:59:59',42),
                      (7,'[]','[]',1,'2027-01-01 00:00:00',42),
                      (8,'[]','[]',1,'2026-03-08 20:00:00',99);
             INSERT INTO match_participants(match_id,discord_id,guild_id,team_number,side,won)
                VALUES(1,7,42,1,'radiant',1),(1,8,42,2,'dire',0),
                      (2,7,42,2,'dire',1),(2,8,42,1,'radiant',0),
                      (3,7,42,NULL,'dire',0),
                      (4,7,42,NULL,NULL,1),
                      (5,7,42,1,'radiant',NULL),(6,7,42,1,'radiant',1),
                      (7,7,42,1,'radiant',1),(8,7,99,1,'radiant',1);
             INSERT INTO match_bans(match_id,ban_index,team,hero_id)
                VALUES
                -- Game 1: player 7 is Radiant, so the Dire (team 1) bans count.
                (1,0,0,50),(1,1,1,10),(1,2,1,20),(1,3,1,10),
                -- Game 2: player 7 is Dire, so the Radiant (team 0) bans count.
                (2,0,0,10),(2,1,1,50),(2,2,0,30),
                -- Game 3: no team number, and the side says Dire.
                (3,0,0,20),(3,1,1,60),
                -- Game 4: no known team.
                (4,0,0,80),(4,1,1,80),
                (5,0,1,70),(6,0,1,70),(7,0,1,70),(8,0,1,70);",
        )
        .unwrap();
        (file, db)
    }

    #[test]
    fn bans_against_counts_games_where_the_opposing_team_banned_the_hero() {
        let (file, _db) = bans_fixture();
        let repo = WrappedLiveRepository::new(file.path());
        // Hero 10 was banned twice in game 1 and counts one game there; heroes
        // 50 and 60 were banned by player 7's own team.
        assert_eq!(
            repo.bans_against(42, 7, START, END).unwrap(),
            [(10, 2), (20, 2), (30, 1)]
        );
        assert_eq!(repo.bans_against(42, 8, START, END).unwrap(), [(50, 2)]);
    }

    #[test]
    fn bans_against_skips_other_guilds_windows_and_unresolved_matches() {
        let (file, db) = bans_fixture();
        let repo = WrappedLiveRepository::new(file.path());
        let in_guild = repo.bans_against(42, 7, START, END).unwrap();
        assert!(in_guild.iter().all(|(hero_id, _)| *hero_id != 70));
        assert_eq!(repo.bans_against(99, 7, START, END).unwrap(), [(70, 1)]);
        assert!(repo.bans_against(99, 8, START, END).unwrap().is_empty());
        // Each excluded game appears once its own filter is lifted.
        assert_eq!(
            repo.bans_against(42, 7, START - 1, START).unwrap(),
            [(70, 1)]
        );
        assert_eq!(repo.bans_against(42, 7, END, END + 1).unwrap(), [(70, 1)]);
        db.execute("UPDATE matches SET winning_team=1 WHERE match_id=5", [])
            .unwrap();
        assert!(
            repo.bans_against(42, 7, START, END)
                .unwrap()
                .contains(&(70, 1))
        );
    }

    #[test]
    fn gold_advantage_reads_series_and_is_none_without_data() {
        let (file, db) = year_fixture();
        add_match(&db, 1, 42, "2026-03-14 21:05:00", &[7]);
        add_match(&db, 2, 42, "2026-03-15 21:05:00", &[7]);
        db.execute(
            "UPDATE matches SET enrichment_data='{\"radiant_gold_adv\":[0,150,-300.5]}' WHERE match_id=1",
            [],
        )
        .unwrap();
        let repo = WrappedLiveRepository::new(file.path());
        assert_eq!(
            repo.gold_advantage(42, 1).unwrap(),
            Some(vec![0.0, 150.0, -300.5])
        );
        assert_eq!(repo.gold_advantage(42, 2).unwrap(), None);
        assert_eq!(repo.gold_advantage(99, 1).unwrap(), None);
        assert_eq!(repo.gold_advantage(42, 404).unwrap(), None);
    }

    #[test]
    fn rating_history_is_year_scoped() {
        let (file, db) = year_fixture();
        for (n, ts) in [
            "2025-12-31 23:59:59",
            "2026-02-01 10:00:00",
            "2026-06-01 10:00:00",
            "2027-01-01 00:00:00",
        ]
        .into_iter()
        .enumerate()
        {
            db.execute(
                "INSERT INTO rating_history(discord_id,guild_id,rating_before,rating,timestamp,match_id)
                 VALUES(7,42,1500,?1,?2,?3)",
                params![1500 + n as i64, ts, n as i64 + 1],
            )
            .unwrap();
        }
        let rows = WrappedLiveRepository::new(file.path())
            .rating_history(7, 42, START, END)
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|row| matches!(row.rating, Some(1501.0 | 1502.0)))
        );
    }

    #[test]
    fn bankruptcies_count_this_years_events_only() {
        let (file, db) = year_fixture();
        db.execute_batch(&format!(
            "INSERT INTO players(discord_id,guild_id,discord_username)
                VALUES(7,42,'Seven'),(8,42,'Eight'),(42,42,'FortyTwo');
             INSERT INTO bankruptcy_state(discord_id,guild_id,last_bankruptcy_at,penalty_games_remaining,bankruptcy_count)
                VALUES(7,42,{m},0,3),(8,42,{p},0,2);
             INSERT INTO economy_ledger_entries(guild_id,account_type,account_id,delta,balance_before,
                  balance_after,source,related_type,related_id,created_at)
             VALUES (42,'player',7,500,-500,0,'bankruptcy','bankruptcy','7',{p}),
                    (42,'player',7,500,-500,0,'bankruptcy','bankruptcy','7',{p2}),
                    (42,'player',7,500,-500,0,'bankruptcy','bankruptcy','7',{m}),
                    (42,'player',7,-20,100,80,'pet','pet','7',{m}),
                    (99,'player',7,500,-500,0,'bankruptcy','bankruptcy','7',{m}),
                    (42,'player',8,500,-500,0,'bankruptcy','bankruptcy','8',{p}),
                    -- The guild's nonprofit account shares its id with player 42.
                    (42,'nonprofit',42,500,0,500,'bankruptcy','bankruptcy','42',{m});",
            m = START + 86_400,
            p = START - 86_400,
            p2 = START - 2 * 86_400,
        ))
        .unwrap();
        let rows = WrappedLiveRepository::new(file.path())
            .bankruptcies(42, START, END)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].discord_id, rows[0].bankruptcy_count), (7, 1));
    }
}
