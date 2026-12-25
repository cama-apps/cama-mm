//! Existing-schema Steam-account persistence for OpenDota player lookups.
//!
//! The Rust runtime consumes the initialized canonical schema. Production
//! methods in this module only open an already-migrated database through
//! [`crate::open_runtime_connection`]. Every multi-statement write uses
//! `BEGIN IMMEDIATE`; DDL exists solely in the child test fixture.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use cama_domain::guild::normalize_guild_id;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value as JsonValue;
use thiserror::Error;

use crate::{
    json_numeric::{coerce_integral_i64, number_f64},
    open_runtime_connection, steam_identity,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamLinkedPlayer {
    pub discord_id: i64,
    pub guild_id: i64,
    pub name: String,
    pub steam_id: Option<i64>,
    pub dotabuff_url: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamIdBackfillCandidate {
    pub discord_id: i64,
    pub guild_id: i64,
    pub dotabuff_url: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BulkSteamIdLinkResult {
    pub success: bool,
    pub is_primary: bool,
    pub error: Option<String>,
}

#[derive(Debug, Error)]
pub enum OpenDotaPlayerRepositoryError {
    #[error("Steam ID {steam_id} is already linked to another player ({owner_id})")]
    SteamIdAlreadyLinked { steam_id: i64, owner_id: i64 },
    #[error(
        "Steam ID {steam_id} is used by a Deadlock enrollment. Ask an admin for an audited Deadlock account migration before unlinking it."
    )]
    SteamIdUsedByDeadlock { steam_id: i64 },
    #[error("OpenDota player SQLite operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Clone, Debug)]
pub struct OpenDotaPlayerRepository {
    path: PathBuf,
}

impl OpenDotaPlayerRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    fn connection(&self) -> Result<crate::RuntimeConnection, rusqlite::Error> {
        open_runtime_connection(&self.path)
    }

    /// Return the global primary account used by the Python player service.
    ///
    /// The migrated junction table is authoritative. `players.steam_id` is a
    /// backward-compatible fallback for rows predating that table.
    pub fn get_steam_id(
        &self,
        discord_id: i64,
    ) -> Result<Option<i64>, OpenDotaPlayerRepositoryError> {
        let connection = self.connection()?;
        let primary = connection
            .query_row(
                "SELECT steam_id FROM player_steam_ids
                 WHERE discord_id=?1 AND is_primary=1
                 ORDER BY added_at,id LIMIT 1",
                params![discord_id],
                |row| row.get(0),
            )
            .optional()?;
        if primary.is_some() {
            return Ok(primary);
        }
        connection
            .query_row(
                "SELECT steam_id FROM players
                 WHERE discord_id=?1 AND steam_id IS NOT NULL
                 ORDER BY guild_id LIMIT 1",
                params![discord_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Return every globally linked account for a Discord identity, primary first.
    ///
    /// Any junction row makes the migrated table authoritative. The legacy
    /// column is consulted only for an identity with no junction memberships.
    pub fn get_steam_ids(
        &self,
        discord_id: i64,
    ) -> Result<Vec<i64>, OpenDotaPlayerRepositoryError> {
        let connection = self.connection()?;
        get_steam_ids(&connection, discord_id).map_err(Into::into)
    }

    /// Resolve many identities with one connection and junction-first fallback.
    ///
    /// Duplicate inputs are collapsed in first-seen order. `guild_id` scopes
    /// only the legacy fallback because junction memberships are global.
    pub fn get_steam_ids_bulk(
        &self,
        discord_ids: &[i64],
        guild_id: Option<i64>,
    ) -> Result<HashMap<i64, Vec<i64>>, OpenDotaPlayerRepositoryError> {
        if discord_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let connection = self.connection()?;
        steam_identity::steam_ids_bulk(&connection, discord_ids, guild_id).map_err(Into::into)
    }

    #[cfg(any(test, feature = "test-support"))]
    /// Atomically update the compatibility column and global primary junction.
    ///
    /// This intentionally mirrors Python's cross-guild primary-account model:
    /// all rows for one Discord identity receive the same legacy value. Guild
    /// isolation is applied when resolving a Steam account back to a player.
    pub fn set_steam_id(
        &self,
        discord_id: i64,
        steam_id: i64,
        added_at: i64,
    ) -> Result<(), OpenDotaPlayerRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let membership_added = !has_exact_junction_membership(&transaction, discord_id, steam_id)?;
        let players = transaction.execute(
            "UPDATE players SET steam_id=?1,updated_at=CURRENT_TIMESTAMP
             WHERE discord_id=?2",
            params![steam_id, discord_id],
        )?;
        if players == 0 {
            transaction.rollback()?;
            return Err(rusqlite::Error::QueryReturnedNoRows.into());
        }
        transaction.execute(
            "UPDATE player_steam_ids SET is_primary=0 WHERE discord_id=?1",
            params![discord_id],
        )?;
        transaction.execute(
            "INSERT INTO player_steam_ids (discord_id,steam_id,is_primary,added_at)
             VALUES (?1,?2,1,?3)
             ON CONFLICT(discord_id,steam_id) DO UPDATE SET is_primary=1",
            params![discord_id, steam_id, added_at],
        )?;
        if membership_added {
            refresh_wrapped_enrichment_facts(&transaction, &[discord_id])?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Add or update one global account membership atomically.
    pub fn add_steam_id(
        &self,
        discord_id: i64,
        steam_id: i64,
        is_primary: bool,
        added_at: i64,
    ) -> Result<(), OpenDotaPlayerRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        reject_other_owner(&transaction, discord_id, steam_id)?;
        let membership_added = !has_exact_junction_membership(&transaction, discord_id, steam_id)?;

        if is_primary {
            transaction.execute(
                "UPDATE player_steam_ids SET is_primary=0 WHERE discord_id=?1",
                [discord_id],
            )?;
        }
        transaction.execute(
            "INSERT INTO player_steam_ids (discord_id,steam_id,is_primary,added_at)
             VALUES (?1,?2,?3,?4)
             ON CONFLICT(discord_id,steam_id)
             DO UPDATE SET is_primary=excluded.is_primary",
            params![discord_id, steam_id, i64::from(is_primary), added_at],
        )?;
        let effective_primary = if is_primary {
            Some(steam_id)
        } else {
            let has_primary: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM player_steam_ids WHERE discord_id=?1 AND is_primary=1)",
                [discord_id],
                |row| row.get(0),
            )?;
            if !has_primary {
                let fallback: Option<i64> = transaction
                    .query_row(
                        "SELECT steam_id FROM player_steam_ids
                         WHERE discord_id=?1 ORDER BY added_at ASC, id ASC LIMIT 1",
                        [discord_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(promoted) = fallback {
                    transaction.execute(
                        "UPDATE player_steam_ids SET is_primary=1
                         WHERE discord_id=?1 AND steam_id=?2",
                        params![discord_id, promoted],
                    )?;
                }
                fallback
            } else {
                None
            }
        };
        if let Some(primary_steam_id) = effective_primary {
            transaction.execute(
                "UPDATE players SET steam_id=?1,updated_at=CURRENT_TIMESTAMP
                 WHERE discord_id=?2",
                params![primary_steam_id, discord_id],
            )?;
        }
        if membership_added {
            refresh_wrapped_enrichment_facts(&transaction, &[discord_id])?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Link ordered candidates with one connection and one immediate transaction.
    ///
    /// Ownership conflicts produce aligned failures without preventing later
    /// candidates from succeeding. The first successful account for an
    /// identity with no effective account becomes primary.
    pub fn add_steam_ids_bulk(
        &self,
        steam_ids: &[(i64, i64)],
        added_at: i64,
    ) -> Result<Vec<BulkSteamIdLinkResult>, OpenDotaPlayerRepositoryError> {
        if steam_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut results = Vec::with_capacity(steam_ids.len());
        let mut affected_discord_ids = BTreeSet::new();
        for &(discord_id, steam_id) in steam_ids {
            if let Some(owner_id) = other_owner(&transaction, discord_id, steam_id)? {
                results.push(BulkSteamIdLinkResult {
                    success: false,
                    is_primary: false,
                    error: Some(format!(
                        "Steam ID {steam_id} is already linked to another player"
                    )),
                });
                debug_assert_ne!(owner_id, discord_id);
                continue;
            }

            let membership_added =
                !has_exact_junction_membership(&transaction, discord_id, steam_id)?;
            let is_primary = !has_effective_steam_id(&transaction, discord_id)?;
            if is_primary {
                transaction.execute(
                    "UPDATE player_steam_ids SET is_primary=0 WHERE discord_id=?1",
                    [discord_id],
                )?;
            }
            transaction.execute(
                "INSERT INTO player_steam_ids (discord_id,steam_id,is_primary,added_at)
                 VALUES (?1,?2,?3,?4)
                 ON CONFLICT(discord_id,steam_id)
                 DO UPDATE SET is_primary=excluded.is_primary",
                params![discord_id, steam_id, i64::from(is_primary), added_at],
            )?;
            if is_primary {
                transaction.execute(
                    "UPDATE players SET steam_id=?1,updated_at=CURRENT_TIMESTAMP
                     WHERE discord_id=?2",
                    params![steam_id, discord_id],
                )?;
            }
            if membership_added {
                affected_discord_ids.insert(discord_id);
            }
            results.push(BulkSteamIdLinkResult {
                success: true,
                is_primary,
                error: None,
            });
        }
        let affected_discord_ids = affected_discord_ids.into_iter().collect::<Vec<_>>();
        refresh_wrapped_enrichment_facts(&transaction, &affected_discord_ids)?;
        transaction.commit()?;
        Ok(results)
    }

    /// Remove a membership and promote the oldest remaining account atomically.
    pub fn remove_steam_id(
        &self,
        discord_id: i64,
        steam_id: i64,
    ) -> Result<bool, OpenDotaPlayerRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let enrolled: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM deadlock_players WHERE discord_id=?1 AND steam_id=?2)",
            params![discord_id, steam_id],
            |row| row.get(0),
        )?;
        if enrolled {
            return Err(OpenDotaPlayerRepositoryError::SteamIdUsedByDeadlock { steam_id });
        }
        let was_primary = transaction
            .query_row(
                "SELECT is_primary FROM player_steam_ids
                 WHERE discord_id=?1 AND steam_id=?2",
                params![discord_id, steam_id],
                |row| row.get::<_, bool>(0),
            )
            .optional()?;
        let removed = transaction.execute(
            "DELETE FROM player_steam_ids WHERE discord_id=?1 AND steam_id=?2",
            params![discord_id, steam_id],
        )?;

        if removed == 0 {
            let legacy_removed = transaction.execute(
                "UPDATE players SET steam_id=NULL,updated_at=CURRENT_TIMESTAMP
                 WHERE discord_id=?1 AND steam_id=?2",
                params![discord_id, steam_id],
            )?;
            if legacy_removed > 0 {
                refresh_wrapped_enrichment_facts(&transaction, &[discord_id])?;
            }
            transaction.commit()?;
            return Ok(legacy_removed > 0);
        }

        if was_primary == Some(true) {
            let next = transaction
                .query_row(
                    "SELECT steam_id FROM player_steam_ids
                     WHERE discord_id=?1 ORDER BY added_at ASC,id ASC LIMIT 1",
                    [discord_id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            if let Some(next) = next {
                transaction.execute(
                    "UPDATE player_steam_ids SET is_primary=1
                     WHERE discord_id=?1 AND steam_id=?2",
                    params![discord_id, next],
                )?;
                transaction.execute(
                    "UPDATE players SET steam_id=?1,updated_at=CURRENT_TIMESTAMP
                     WHERE discord_id=?2",
                    params![next, discord_id],
                )?;
            } else {
                transaction.execute(
                    "UPDATE players SET steam_id=NULL,updated_at=CURRENT_TIMESTAMP
                     WHERE discord_id=?1",
                    [discord_id],
                )?;
            }
        } else if !has_junction_membership(&transaction, discord_id)? {
            transaction.execute(
                "UPDATE players SET steam_id=NULL,updated_at=CURRENT_TIMESTAMP
                 WHERE discord_id=?1 AND steam_id=?2",
                params![discord_id, steam_id],
            )?;
        }
        refresh_wrapped_enrichment_facts(&transaction, &[discord_id])?;
        transaction.commit()?;
        Ok(true)
    }

    /// Promote an existing membership and update every legacy guild row.
    pub fn set_primary_steam_id(
        &self,
        discord_id: i64,
        steam_id: i64,
    ) -> Result<bool, OpenDotaPlayerRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let linked = transaction
            .query_row(
                "SELECT 1 FROM player_steam_ids
                 WHERE discord_id=?1 AND steam_id=?2",
                params![discord_id, steam_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !linked {
            transaction.commit()?;
            return Ok(false);
        }
        transaction.execute(
            "UPDATE player_steam_ids SET is_primary=0 WHERE discord_id=?1",
            [discord_id],
        )?;
        transaction.execute(
            "UPDATE player_steam_ids SET is_primary=1
             WHERE discord_id=?1 AND steam_id=?2",
            params![discord_id, steam_id],
        )?;
        transaction.execute(
            "UPDATE players SET steam_id=?1,updated_at=CURRENT_TIMESTAMP
             WHERE discord_id=?2",
            params![steam_id, discord_id],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// Return the global owner from the junction table, then legacy fallback.
    pub fn get_steam_id_owner(
        &self,
        steam_id: i64,
    ) -> Result<Option<i64>, OpenDotaPlayerRepositoryError> {
        let connection = self.connection()?;
        steam_identity::steam_id_owner(&connection, steam_id).map_err(Into::into)
    }

    /// Resolve only migrated junction membership in one normalized guild.
    pub fn get_player_by_any_steam_id(
        &self,
        steam_id: i64,
        guild_id: Option<i64>,
    ) -> Result<Option<SteamLinkedPlayer>, OpenDotaPlayerRepositoryError> {
        let connection = self.connection()?;
        connection
            .query_row(
                "SELECT p.discord_id,p.guild_id,p.discord_username,
                        p.steam_id,p.dotabuff_url
                 FROM players p
                 JOIN player_steam_ids psi ON p.discord_id=psi.discord_id
                 WHERE psi.steam_id=?1 AND p.guild_id=?2
                 ORDER BY p.discord_id LIMIT 1",
                params![steam_id, normalize_guild_id(guild_id)],
                player_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Resolve any linked account to the corresponding player in one guild.
    pub fn get_by_steam_id(
        &self,
        steam_id: i64,
        guild_id: Option<i64>,
    ) -> Result<Option<SteamLinkedPlayer>, OpenDotaPlayerRepositoryError> {
        let guild_id = normalize_guild_id(guild_id);
        let linked = self.get_player_by_any_steam_id(steam_id, Some(guild_id))?;
        if linked.is_some() {
            return Ok(linked);
        }
        let connection = self.connection()?;
        let junction_claimed: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM player_steam_ids WHERE steam_id=?1)",
            [steam_id],
            |row| row.get(0),
        )?;
        if junction_claimed {
            return Ok(None);
        }
        connection
            .query_row(
                "SELECT discord_id,guild_id,discord_username,steam_id,dotabuff_url
                 FROM players WHERE steam_id=?1 AND guild_id=?2
                 ORDER BY discord_id LIMIT 1",
                params![steam_id, guild_id],
                player_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Return legacy backfill candidates exactly as selected by Python.
    pub fn get_all_with_dotabuff_no_steam_id(
        &self,
    ) -> Result<Vec<SteamIdBackfillCandidate>, OpenDotaPlayerRepositoryError> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT discord_id,guild_id,dotabuff_url
             FROM players
             WHERE dotabuff_url IS NOT NULL AND dotabuff_url!=''
               AND steam_id IS NULL
             ORDER BY guild_id,discord_id",
        )?;
        statement
            .query_map([], |row| {
                Ok(SteamIdBackfillCandidate {
                    discord_id: row.get(0)?,
                    guild_id: row.get(1)?,
                    dotabuff_url: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }
}

/// Rebuild only the compact historical facts whose Steam membership changed.
///
/// The caller owns the surrounding immediate transaction, so deleting stale
/// attribution, changing memberships, parsing shared matches, and inserting
/// replacement facts either commit together or roll back together. Junction
/// rows are global and authoritative; a guild-scoped legacy ID is used only
/// when an identity has no junction membership.
fn refresh_wrapped_enrichment_facts(
    transaction: &rusqlite::Transaction<'_>,
    discord_ids: &[i64],
) -> Result<usize, rusqlite::Error> {
    if discord_ids.is_empty() {
        return Ok(0);
    }

    let mut steam_ids_by_discord = discord_ids
        .iter()
        .copied()
        .map(|discord_id| (discord_id, BTreeSet::new()))
        .collect::<BTreeMap<_, _>>();
    let ids_json = serde_json::to_string(discord_ids)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    transaction.execute(
        "DELETE FROM wrapped_enrichment_facts
          WHERE discord_id IN (SELECT value FROM json_each(?1))",
        [&ids_json],
    )?;
    let mut memberships = transaction.prepare(
        "SELECT discord_id,steam_id FROM player_steam_ids
          WHERE discord_id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut rows = memberships.query([&ids_json])?;
    while let Some(row) = rows.next()? {
        steam_ids_by_discord
            .get_mut(&row.get::<_, i64>(0)?)
            .expect("affected Discord ID was initialized")
            .insert(row.get::<_, i64>(1)?);
    }

    // Sort only participant keys. A shared match's full payload is read and
    // parsed once, then released as soon as the cursor moves to the next match.
    let mut participants = transaction.prepare(
        "SELECT mp.match_id,mp.guild_id,mp.discord_id,p.steam_id
           FROM match_participants AS mp
           JOIN matches AS m ON m.match_id=mp.match_id AND m.guild_id=mp.guild_id
           LEFT JOIN players AS p ON p.discord_id=mp.discord_id AND p.guild_id=mp.guild_id
          WHERE mp.discord_id IN (SELECT value FROM json_each(?1))
            AND m.enrichment_data IS NOT NULL
          ORDER BY mp.match_id",
    )?;
    let mut payloads =
        transaction.prepare("SELECT enrichment_data FROM matches WHERE match_id=?1")?;
    let mut rows = participants.query([&ids_json])?;
    let mut last_match = None;
    let mut payload = JsonValue::Null;
    let mut parsed_matches = 0;
    while let Some(row) = rows.next()? {
        let match_id: i64 = row.get(0)?;
        let guild_id: i64 = row.get(1)?;
        let discord_id: i64 = row.get(2)?;
        let legacy_steam_id: Option<i64> = row.get(3)?;
        if last_match != Some(match_id) {
            let raw: String = payloads.query_row([match_id], |row| row.get(0))?;
            payload = serde_json::from_str(&raw).unwrap_or(JsonValue::Null);
            last_match = Some(match_id);
            parsed_matches += 1;
        }
        let Some(match_data) = payload.as_object() else {
            continue;
        };
        let players = match_data
            .get("players")
            .and_then(JsonValue::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let linked = steam_ids_by_discord
            .get(&discord_id)
            .expect("affected Discord ID was initialized");
        let player = players.iter().find(|candidate| {
            candidate
                .as_object()
                .and_then(|fields| fields.get("account_id"))
                .and_then(coerce_integral_i64)
                .is_some_and(|account_id| {
                    linked.contains(&account_id)
                        || (linked.is_empty() && legacy_steam_id == Some(account_id))
                })
        });
        let player = player.and_then(JsonValue::as_object);
        let purchases = crate::json_numeric::wrapped_purchase_facts(player)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        transaction.execute(
            "INSERT INTO wrapped_enrichment_facts (
                 guild_id,match_id,discord_id,actions_per_min,
                 courier_kills,pings,rapier_count,lane_role,comeback,throw,
                 buybacks,item_counts
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                guild_id,
                match_id,
                discord_id,
                number_f64(player.and_then(|fields| fields.get("actions_per_min"))),
                player
                    .and_then(|fields| fields.get("courier_kills"))
                    .and_then(JsonValue::as_i64),
                player
                    .and_then(|fields| fields.get("pings"))
                    .and_then(JsonValue::as_i64),
                purchases.rapier_count,
                player
                    .and_then(|fields| fields.get("lane_role"))
                    .and_then(JsonValue::as_i64),
                number_f64(match_data.get("comeback")),
                number_f64(match_data.get("throw")),
                player
                    .and_then(|fields| fields.get("buyback_count"))
                    .and_then(coerce_integral_i64),
                purchases.item_counts,
            ],
        )?;
    }
    Ok(parsed_matches)
}

fn get_steam_ids(connection: &Connection, discord_id: i64) -> Result<Vec<i64>, rusqlite::Error> {
    let mut statement = connection.prepare(
        "SELECT steam_id FROM player_steam_ids
         WHERE discord_id=?1 ORDER BY is_primary DESC,added_at ASC,id ASC",
    )?;
    let junction = statement
        .query_map([discord_id], |row| row.get::<_, i64>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if !junction.is_empty() {
        return Ok(junction);
    }
    connection
        .query_row(
            "SELECT steam_id FROM players
             WHERE discord_id=?1 AND steam_id IS NOT NULL
             ORDER BY guild_id LIMIT 1",
            [discord_id],
            |row| row.get(0),
        )
        .optional()
        .map(|steam_id| steam_id.into_iter().collect())
}

fn other_owner(
    connection: &Connection,
    discord_id: i64,
    steam_id: i64,
) -> Result<Option<i64>, rusqlite::Error> {
    let junction_owner = connection
        .query_row(
            "SELECT discord_id FROM player_steam_ids WHERE steam_id=?1",
            [steam_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?;
    if junction_owner.is_some_and(|owner| owner != discord_id) {
        return Ok(junction_owner);
    }
    connection
        .query_row(
            "SELECT discord_id FROM (
                 SELECT discord_id FROM players WHERE steam_id=?1 AND discord_id!=?2
                 UNION
                 SELECT discord_id FROM deadlock_players WHERE steam_id=?1 AND discord_id!=?2
             ) ORDER BY discord_id ASC LIMIT 1",
            params![steam_id, discord_id],
            |row| row.get(0),
        )
        .optional()
}

fn reject_other_owner(
    connection: &Connection,
    discord_id: i64,
    steam_id: i64,
) -> Result<(), OpenDotaPlayerRepositoryError> {
    if let Some(owner_id) = other_owner(connection, discord_id, steam_id)? {
        return Err(OpenDotaPlayerRepositoryError::SteamIdAlreadyLinked { steam_id, owner_id });
    }
    Ok(())
}

fn has_junction_membership(
    connection: &Connection,
    discord_id: i64,
) -> Result<bool, rusqlite::Error> {
    connection
        .query_row(
            "SELECT 1 FROM player_steam_ids WHERE discord_id=?1 LIMIT 1",
            [discord_id],
            |_| Ok(()),
        )
        .optional()
        .map(|row| row.is_some())
}

fn has_exact_junction_membership(
    connection: &Connection,
    discord_id: i64,
    steam_id: i64,
) -> Result<bool, rusqlite::Error> {
    connection
        .query_row(
            "SELECT 1 FROM player_steam_ids
             WHERE discord_id=?1 AND steam_id=?2",
            params![discord_id, steam_id],
            |_| Ok(()),
        )
        .optional()
        .map(|row| row.is_some())
}

fn has_effective_steam_id(
    connection: &Connection,
    discord_id: i64,
) -> Result<bool, rusqlite::Error> {
    if has_junction_membership(connection, discord_id)? {
        return Ok(true);
    }
    connection
        .query_row(
            "SELECT 1 FROM players
             WHERE discord_id=?1 AND steam_id IS NOT NULL LIMIT 1",
            [discord_id],
            |_| Ok(()),
        )
        .optional()
        .map(|row| row.is_some())
}

fn player_from_row(row: &rusqlite::Row<'_>) -> Result<SteamLinkedPlayer, rusqlite::Error> {
    Ok(SteamLinkedPlayer {
        discord_id: row.get(0)?,
        guild_id: row.get(1)?,
        name: row.get(2)?,
        steam_id: row.get(3)?,
        dotabuff_url: row.get(4)?,
    })
}

#[cfg(test)]
#[path = "opendota_player/tests.rs"]
mod tests;
