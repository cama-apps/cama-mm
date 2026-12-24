//! Existing-schema persistence for mana-shop purchases and timed buffs.
//!
//! Schema creation and migration belong to the startup schema manager. This
//! adapter only opens an already-migrated SQLite database via
//! [`crate::open_runtime_connection`]. Multi-row state changes use
//! `BEGIN IMMEDIATE` to serialize claim, debit, and refund.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cama_db_core::ledger::{self, LedgerContext};
use cama_db_core::{balances, sql};
use cama_domain::guild::normalize_guild_id;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
    types::Value,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::open_runtime_connection;

pub const PENDING_PURCHASE_STALE_SECONDS: i64 = 60;

#[derive(Debug, Error)]
pub enum ManashopRepositoryError {
    #[error("Manashop cost cannot be negative")]
    NegativeCost,
    #[error("Dark Bargain settlement exceeds the wallet balance range")]
    DarkBargainBalanceOverflow,
    #[error("manashop buff data JSON is corrupt")]
    CorruptBuffData,
    #[error("manashop state changed during atomic operation: {0}")]
    StateChanged(&'static str),
    #[error("manashop SQLite operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("manashop effect failed: {0}")]
    Shop(#[from] crate::shop_runtime::ShopRuntimeRepositoryError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PurchaseFailureReason {
    NotRegistered,
    PurchaseInProgress,
    AlreadyUsed,
    ManaTapped,
    InsufficientBalance,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PurchaseResult {
    pub success: bool,
    pub reason: Option<PurchaseFailureReason>,
    pub balance: i64,
    pub purchase_id: Option<String>,
}

impl PurchaseResult {
    fn rejected(reason: PurchaseFailureReason, balance: i64) -> Self {
        Self {
            success: false,
            reason: Some(reason),
            balance,
            purchase_id: None,
        }
    }

    fn purchased(purchase_id: &str, balance: i64) -> Self {
        Self {
            success: true,
            reason: None,
            balance,
            purchase_id: Some(purchase_id.to_owned()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PurchaseRequest<'a> {
    pub purchase_id: &'a str,
    pub discord_id: i64,
    pub guild_id: Option<i64>,
    pub item_id: &'a str,
    pub used_date: &'a str,
    pub cost: i64,
    pub tap_mana: bool,
    pub now: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PurchaseRecord {
    pub purchase_id: String,
    pub discord_id: i64,
    pub guild_id: i64,
    pub item_id: String,
    pub used_date: String,
    pub cost: i64,
    pub tap_mana: bool,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct BuffData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity_remaining: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rolling_retroactive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caster_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ally_id: Option<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub protected_user_ids: Vec<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charges_remaining: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skimmed_total: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skim_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_due: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_paid: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_penalty: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_penalty_games: Option<i64>,
}

impl BuffData {
    /// A buff stored without readable data has no limits or members.
    fn from_stored(raw: Option<&str>) -> Self {
        raw.and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default()
    }

    fn try_from_stored(raw: Option<&str>) -> Result<Self, ManashopRepositoryError> {
        let Some(raw) = raw else {
            return Ok(Self::default());
        };
        serde_json::from_str(raw).map_err(|_| ManashopRepositoryError::CorruptBuffData)
    }

    fn to_json(&self) -> String {
        serde_json::to_string(self).expect("buff data has string keys and finite numbers")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BuffRecord {
    pub id: i64,
    pub discord_id: i64,
    pub guild_id: i64,
    pub buff_type: String,
    pub target_id: Option<i64>,
    pub granted_at: i64,
    pub expires_at: i64,
    pub triggered: bool,
    pub data: BuffData,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GrantBuffRequest<'a> {
    pub discord_id: i64,
    pub guild_id: Option<i64>,
    pub buff_type: &'a str,
    pub target_id: Option<i64>,
    pub granted_at: i64,
    pub expires_at: i64,
    pub data: Option<&'a BuffData>,
}

/// Local effect operations sharing the purchase's SQLite transaction.
#[derive(Clone, Copy)]
pub struct ManashopPurchaseEffects<'a> {
    connection: &'a Connection,
}

impl ManashopPurchaseEffects<'_> {
    pub fn grant_buff(
        &self,
        request: GrantBuffRequest<'_>,
    ) -> Result<i64, ManashopRepositoryError> {
        self.connection.execute(
            "INSERT INTO manashop_buffs (
                 discord_id, guild_id, buff_type, target_id, granted_at,
                 expires_at, triggered, data
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
            params![
                request.discord_id,
                normalize_guild_id(request.guild_id),
                request.buff_type,
                request.target_id,
                request.granted_at,
                request.expires_at,
                request.data.map(BuffData::to_json)
            ],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    /// Replace the player's active buffs of this kind instead of stacking them.
    pub fn refresh_buff(
        &self,
        request: GrantBuffRequest<'_>,
    ) -> Result<i64, ManashopRepositoryError> {
        self.connection.execute(
            "UPDATE manashop_buffs SET triggered = 1
             WHERE discord_id = ?1 AND guild_id = ?2 AND buff_type = ?3
               AND triggered = 0 AND expires_at > ?4",
            params![
                request.discord_id,
                normalize_guild_id(request.guild_id),
                request.buff_type,
                request.granted_at
            ],
        )?;
        self.grant_buff(request)
    }

    /// Book a Dark Bargain's debt and credit its principal.
    ///
    /// The default penalty is charged off the debt alone, so a missing player
    /// fails the purchase and leaves no debt behind.
    pub fn grant_dark_bargain(
        &self,
        request: GrantBuffRequest<'_>,
        principal: i64,
    ) -> Result<i64, ManashopRepositoryError> {
        let buff_id = self.grant_buff(request)?;
        if self.connection.execute(
            "UPDATE players SET jopacoin_balance = COALESCE(jopacoin_balance, 0) + ?1
             WHERE discord_id = ?2 AND guild_id = ?3",
            params![
                principal,
                request.discord_id,
                normalize_guild_id(request.guild_id)
            ],
        )? != 1
        {
            return Err(ManashopRepositoryError::StateChanged("dark bargain player"));
        }
        Ok(buff_id)
    }

    pub fn adjust_balance(
        &self,
        discord_id: i64,
        guild_id: i64,
        delta: i64,
        ledger: &LedgerContext<'_>,
    ) -> Result<i64, ManashopRepositoryError> {
        crate::shop_runtime::adjust_balance_in(
            self.connection,
            discord_id,
            guild_id,
            delta,
            Some(ledger),
        )
        .map_err(Into::into)
    }

    pub fn shave_dig_cooldown(
        &self,
        discord_id: i64,
        guild_id: i64,
        seconds: i64,
    ) -> Result<i64, ManashopRepositoryError> {
        crate::shop_runtime::shave_dig_cooldown_in(self.connection, discord_id, guild_id, seconds)
            .map_err(Into::into)
    }

    pub fn set_dig_temp_buff(
        &self,
        discord_id: i64,
        guild_id: i64,
        payload: &serde_json::Value,
    ) -> Result<(), ManashopRepositoryError> {
        crate::shop_runtime::set_dig_temp_buff_in(self.connection, discord_id, guild_id, payload)
            .map_err(Into::into)
    }

    pub fn apply_hostile_losses(
        &self,
        requests: &[crate::shop_runtime::HostileLossRequest],
    ) -> Result<
        Vec<Result<crate::shop_runtime::HostileLossSettlement, String>>,
        ManashopRepositoryError,
    > {
        crate::shop_runtime::apply_hostile_losses_in(self.connection, requests).map_err(Into::into)
    }

    pub fn credit_spell_proceeds(
        &self,
        guild_id: i64,
        buyer_id: i64,
        spell_id: &str,
        amount: i64,
    ) -> Result<(), ManashopRepositoryError> {
        if amount > 0 {
            LedgerContext::new("manashop", "spell proceeds after caster reward")
                .actor(buyer_id)
                .related("mana_spell", spell_id)
                .set(self.connection)?;
            balances::credit_nonprofit(self.connection, guild_id, amount)?;
            ledger::clear(self.connection)?;
        }
        Ok(())
    }

    pub fn reconcile_purchased_pool(
        &self,
        discord_id: i64,
        guild_id: i64,
        buff_id: i64,
        since_ts: i64,
        now: i64,
    ) -> Result<i64, ManashopRepositoryError> {
        crate::shop_runtime::reconcile_purchased_pool_in(
            self.connection,
            discord_id,
            guild_id,
            buff_id,
            since_ts,
            now,
        )
        .map_err(Into::into)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BloodPactClaim {
    pub buff_id: i64,
    pub skimmer_id: i64,
    pub amount: i64,
    pub new_total: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DarkBargainStatus {
    Paid,
    Defaulted,
    MissingPlayer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DarkBargainSettlement {
    pub discord_id: i64,
    pub guild_id: i64,
    pub status: DarkBargainStatus,
    pub amount: i64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SlowDripState {
    pub claimed_today: i64,
    pub last_claim_at: i64,
}

#[derive(Clone, Debug)]
pub struct ManashopRepository {
    path: PathBuf,
}

impl ManashopRepository {
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    fn connection(&self) -> Result<crate::RuntimeConnection, rusqlite::Error> {
        open_runtime_connection(&self.path)
    }

    pub fn try_purchase_item_atomic(
        &self,
        request: PurchaseRequest<'_>,
    ) -> Result<PurchaseResult, ManashopRepositoryError> {
        if request.cost < 0 {
            return Err(ManashopRepositoryError::NegativeCost);
        }
        let guild_id = normalize_guild_id(request.guild_id);
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut balance) =
            balances::player_balance(&transaction, request.discord_id, guild_id)?
        else {
            transaction.commit()?;
            return Ok(PurchaseResult::rejected(
                PurchaseFailureReason::NotRegistered,
                0,
            ));
        };

        let existing = transaction
            .query_row(
                "SELECT uses.purchase_id, purchases.status, purchases.cost,
                        purchases.tap_mana, purchases.updated_at
                 FROM manashop_daily_uses AS uses
                 LEFT JOIN manashop_purchases AS purchases
                   ON purchases.purchase_id = uses.purchase_id
                 WHERE uses.discord_id = ?1 AND uses.guild_id = ?2
                   AND uses.item_id = ?3 AND uses.used_date = ?4",
                params![
                    request.discord_id,
                    guild_id,
                    request.item_id,
                    request.used_date
                ],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                    ))
                },
            )
            .optional()?;
        if let Some((purchase_id, status, cost, tap_mana, updated_at)) = existing {
            let stale_pending = purchase_id.is_some()
                && status.as_deref() == Some("pending")
                && updated_at.unwrap_or(0)
                    <= request.now.saturating_sub(PENDING_PURCHASE_STALE_SECONDS);
            if !stale_pending {
                let reason = if status.as_deref() == Some("pending") {
                    PurchaseFailureReason::PurchaseInProgress
                } else {
                    PurchaseFailureReason::AlreadyUsed
                };
                transaction.commit()?;
                return Ok(PurchaseResult::rejected(reason, balance));
            }
            let stale_id = purchase_id.unwrap_or_default();
            let stale_cost = cost.unwrap_or(0);
            if transaction.execute(
                "UPDATE manashop_purchases
                 SET status = 'refunded', updated_at = ?1
                 WHERE purchase_id = ?2 AND status = 'pending'",
                params![request.now, stale_id],
            )? != 1
            {
                return Err(ManashopRepositoryError::StateChanged("stale purchase"));
            }
            transaction.execute(
                "DELETE FROM manashop_daily_uses WHERE purchase_id = ?1",
                params![stale_id],
            )?;
            transaction.execute(
                "UPDATE players
                 SET jopacoin_balance = COALESCE(jopacoin_balance, 0) + ?1,
                     updated_at = CURRENT_TIMESTAMP
                 WHERE discord_id = ?2 AND guild_id = ?3",
                params![stale_cost, request.discord_id, guild_id],
            )?;
            balance = balance.saturating_add(stale_cost);
            if tap_mana.unwrap_or(0) != 0 {
                transaction.execute(
                    "UPDATE player_mana
                     SET consumed_today = 0, updated_at = CURRENT_TIMESTAMP
                     WHERE discord_id = ?1 AND guild_id = ?2
                       AND assigned_date = ?3
                       AND NOT EXISTS (
                           SELECT 1 FROM manashop_purchases
                           WHERE discord_id = ?1 AND guild_id = ?2
                             AND used_date = ?3 AND tap_mana = 1
                             AND status IN ('pending', 'applying', 'completed')
                       )",
                    params![request.discord_id, guild_id, request.used_date],
                )?;
            }
        }

        if request.tap_mana {
            let available = transaction
                .query_row(
                    "SELECT consumed_today FROM player_mana
                     WHERE discord_id = ?1 AND guild_id = ?2 AND assigned_date = ?3",
                    params![request.discord_id, guild_id, request.used_date],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .is_some_and(|consumed| consumed == 0);
            if !available {
                transaction.commit()?;
                return Ok(PurchaseResult::rejected(
                    PurchaseFailureReason::ManaTapped,
                    balance,
                ));
            }
        }
        if balance < request.cost {
            transaction.commit()?;
            return Ok(PurchaseResult::rejected(
                PurchaseFailureReason::InsufficientBalance,
                balance,
            ));
        }

        transaction.execute(
            "INSERT INTO manashop_purchases (
                 purchase_id, discord_id, guild_id, item_id, used_date,
                 cost, tap_mana, status, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?8)",
            params![
                request.purchase_id,
                request.discord_id,
                guild_id,
                request.item_id,
                request.used_date,
                request.cost,
                i64::from(request.tap_mana),
                request.now
            ],
        )?;
        transaction.execute(
            "INSERT INTO manashop_daily_uses
                 (discord_id, guild_id, item_id, used_date, purchase_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                request.discord_id,
                guild_id,
                request.item_id,
                request.used_date,
                request.purchase_id
            ],
        )?;
        if request.tap_mana
            && transaction.execute(
                "UPDATE player_mana
                 SET consumed_today = 1, updated_at = CURRENT_TIMESTAMP
                 WHERE discord_id = ?1 AND guild_id = ?2 AND assigned_date = ?3
                   AND consumed_today = 0",
                params![request.discord_id, guild_id, request.used_date],
            )? != 1
        {
            return Err(ManashopRepositoryError::StateChanged("mana tap"));
        }
        if transaction.execute(
            "UPDATE players
             SET jopacoin_balance = COALESCE(jopacoin_balance, 0) - ?1,
                 updated_at = CURRENT_TIMESTAMP
             WHERE discord_id = ?2 AND guild_id = ?3
               AND COALESCE(jopacoin_balance, 0) >= ?1",
            params![request.cost, request.discord_id, guild_id],
        )? != 1
        {
            return Err(ManashopRepositoryError::StateChanged("balance debit"));
        }
        transaction.execute(
            "UPDATE players SET lowest_balance_ever = jopacoin_balance
             WHERE discord_id = ?1 AND guild_id = ?2
               AND (lowest_balance_ever IS NULL OR jopacoin_balance < lowest_balance_ever)",
            params![request.discord_id, guild_id],
        )?;
        let balance_after = balance - request.cost;
        transaction.commit()?;
        Ok(PurchaseResult::purchased(
            request.purchase_id,
            balance_after,
        ))
    }

    pub fn recover_stale_pending_purchases(
        &self,
        now: i64,
    ) -> Result<usize, ManashopRepositoryError> {
        self.recover_pending_purchases(now, None)
    }

    pub fn recover_stale_pending_purchases_for_player(
        &self,
        discord_id: i64,
        guild_id: i64,
        now: i64,
    ) -> Result<usize, ManashopRepositoryError> {
        self.recover_pending_purchases(now, Some((discord_id, guild_id)))
    }

    fn recover_pending_purchases(
        &self,
        now: i64,
        player: Option<(i64, i64)>,
    ) -> Result<usize, ManashopRepositoryError> {
        let connection = self.connection()?;
        let cutoff = now.saturating_sub(PENDING_PURCHASE_STALE_SECONDS);
        let purchase_ids = if let Some((discord_id, guild_id)) = player {
            connection
                .prepare(
                    "SELECT purchases.purchase_id FROM manashop_daily_uses AS uses
                 JOIN manashop_purchases AS purchases ON purchases.purchase_id=uses.purchase_id
                 WHERE uses.discord_id=?1 AND uses.guild_id=?2
                   AND purchases.status='pending' AND purchases.updated_at<=?3",
                )?
                .query_map(params![discord_id, guild_id, cutoff], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            connection.prepare(
                "SELECT purchase_id FROM manashop_purchases WHERE status='pending' AND updated_at<=?1",
            )?.query_map([cutoff], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        drop(connection);
        let mut recovered = 0;
        for purchase_id in purchase_ids {
            // Re-check pending state inside the refund transaction: settlement
            // may have completed after the recovery query released its read.
            recovered += usize::from(self.refund_purchase(&purchase_id, now, true)?);
        }
        Ok(recovered)
    }

    /// Effects, the successful rebate, and completion commit together. Until
    /// then the debit remains pending and can use the existing stale refund.
    pub fn settle_item_purchase_atomic<T>(
        &self,
        purchase_id: &str,
        now: i64,
        rebate: i64,
        effect: impl FnOnce(ManashopPurchaseEffects<'_>) -> Result<T, ManashopRepositoryError>,
    ) -> Result<T, ManashopRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let purchase = transaction.query_row(
            "SELECT purchase_id,discord_id,guild_id,item_id,used_date,cost,tap_mana,status,created_at,updated_at
             FROM manashop_purchases WHERE purchase_id=?1 AND status='pending'",
            [purchase_id], map_purchase,
        ).optional()?.ok_or(ManashopRepositoryError::StateChanged("pending purchase"))?;
        if rebate < 0 || rebate > purchase.cost || (rebate > 0 && !purchase.tap_mana) {
            return Err(ManashopRepositoryError::StateChanged("purchase rebate"));
        }
        let result = effect(ManashopPurchaseEffects {
            connection: &transaction,
        })?;
        if rebate > 0 {
            crate::shop_runtime::adjust_balance_in(
                &transaction,
                purchase.discord_id,
                purchase.guild_id,
                rebate,
                None,
            )?;
        }
        if !complete_purchase_in(&transaction, purchase_id, "pending", now, rebate)? {
            return Err(ManashopRepositoryError::StateChanged("purchase completion"));
        }
        transaction.commit()?;
        Ok(result)
    }

    pub fn refund_item_purchase_atomic(
        &self,
        purchase_id: &str,
        now: i64,
    ) -> Result<bool, ManashopRepositoryError> {
        self.refund_purchase(purchase_id, now, false)
    }

    fn refund_purchase(
        &self,
        purchase_id: &str,
        now: i64,
        pending_only: bool,
    ) -> Result<bool, ManashopRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(purchase) = transaction
            .query_row(
                "SELECT purchase_id, discord_id, guild_id, item_id, used_date,
                        cost, tap_mana, status, created_at, updated_at
                 FROM manashop_purchases WHERE purchase_id = ?1",
                params![purchase_id],
                map_purchase,
            )
            .optional()?
        else {
            transaction.commit()?;
            return Ok(false);
        };
        if purchase.status != "pending" && (pending_only || purchase.status != "applying") {
            transaction.commit()?;
            return Ok(false);
        }
        if transaction.execute(
            "UPDATE manashop_purchases SET status = 'refunded', updated_at = ?1
             WHERE purchase_id = ?2 AND status IN ('pending', 'applying')",
            params![now, purchase_id],
        )? != 1
        {
            transaction.commit()?;
            return Ok(false);
        }
        transaction.execute(
            "DELETE FROM manashop_daily_uses WHERE purchase_id = ?1",
            params![purchase_id],
        )?;
        if transaction.execute(
            "UPDATE players
             SET jopacoin_balance = COALESCE(jopacoin_balance, 0) + ?1,
                 updated_at = CURRENT_TIMESTAMP
             WHERE discord_id = ?2 AND guild_id = ?3",
            params![purchase.cost, purchase.discord_id, purchase.guild_id],
        )? != 1
        {
            return Err(ManashopRepositoryError::StateChanged("refund player"));
        }
        if purchase.tap_mana {
            transaction.execute(
                "UPDATE player_mana
                 SET consumed_today = 0, updated_at = CURRENT_TIMESTAMP
                 WHERE discord_id = ?1 AND guild_id = ?2
                   AND assigned_date = ?3
                   AND NOT EXISTS (
                       SELECT 1 FROM manashop_purchases
                       WHERE discord_id = ?1 AND guild_id = ?2
                         AND used_date = ?3 AND tap_mana = 1
                         AND status IN ('pending', 'applying', 'completed')
                   )",
                params![purchase.discord_id, purchase.guild_id, purchase.used_date],
            )?;
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Seeds a buff without the purchase that would normally grant it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn grant_buff(
        &self,
        request: GrantBuffRequest<'_>,
    ) -> Result<i64, ManashopRepositoryError> {
        let connection = self.connection()?;
        ManashopPurchaseEffects {
            connection: &connection,
        }
        .grant_buff(request)
    }

    pub fn active_for(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
        buff_type: &str,
        now: i64,
    ) -> Result<Vec<BuffRecord>, ManashopRepositoryError> {
        let connection = self.connection()?;
        query_buffs(
            &connection,
            "SELECT id, discord_id, guild_id, buff_type, target_id,
                    granted_at, expires_at, triggered, data
             FROM manashop_buffs
             WHERE discord_id = ?1 AND guild_id = ?2 AND buff_type = ?3
               AND triggered = 0 AND expires_at > ?4
             ORDER BY granted_at DESC, id DESC",
            params![discord_id, normalize_guild_id(guild_id), buff_type, now],
        )
    }

    /// The players among `target_ids` whose winnings a Blood Pact skims.
    pub fn blood_pact_targets(
        &self,
        target_ids: &[i64],
        guild_id: i64,
        now: i64,
    ) -> Result<BTreeSet<i64>, ManashopRepositoryError> {
        let unique = target_ids.iter().copied().collect::<BTreeSet<_>>();
        if unique.is_empty() {
            return Ok(BTreeSet::new());
        }
        let placeholders = sql::placeholders(unique.len());
        let sql = format!(
            "SELECT DISTINCT target_id FROM manashop_buffs
             WHERE target_id IN ({placeholders})
               AND guild_id = ? AND buff_type = 'blood_pact'
               AND triggered = 0 AND expires_at > ?"
        );
        let mut bindings = unique
            .iter()
            .copied()
            .map(Value::Integer)
            .collect::<Vec<_>>();
        bindings.extend([Value::Integer(guild_id), Value::Integer(now)]);
        let connection = self.connection()?;
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(bindings), |row| row.get(0))?;
        rows.collect::<Result<BTreeSet<i64>, _>>()
            .map_err(Into::into)
    }

    /// Reserve one Blood Pact claim inside a caller-owned transaction.
    ///
    /// The ordinary public method above remains a standalone atomic claim.
    /// Dig's post-commit settlement uses this lower-level seam so the claim,
    /// hostile-loss audit, protection consumption, and balance transfer share
    /// one `BEGIN IMMEDIATE` boundary.
    pub(crate) fn claim_blood_pact_skim_in(
        connection: &Connection,
        target_id: i64,
        guild_id: i64,
        earning: i64,
        now: i64,
    ) -> Result<Option<BloodPactClaim>, rusqlite::Error> {
        if earning <= 0 {
            return Ok(None);
        }
        let row = connection
            .query_row(
                "SELECT id, discord_id, data FROM manashop_buffs
                 WHERE target_id = ?1 AND guild_id = ?2 AND buff_type = 'blood_pact'
                   AND triggered = 0 AND granted_at <= ?3 AND expires_at > ?3
                 ORDER BY granted_at DESC, id DESC LIMIT 1",
                params![target_id, guild_id, now],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((buff_id, skimmer_id, raw_data)) = row else {
            return Ok(None);
        };
        let data = BuffData::try_from_stored(raw_data.as_deref()).ok();
        let Some(mut data) = data else {
            return Ok(None);
        };
        let current = data.skimmed_total.unwrap_or(0);
        let Some(rate) = data
            .skim_rate
            .filter(|rate| rate.is_finite() && *rate > 0.0)
        else {
            return Ok(None);
        };
        let skim_amount = ((earning as f64 * rate) as i64).max(1);
        let amount = match data.cap {
            Some(cap) => {
                let remaining = cap.saturating_sub(current);
                if remaining <= 0 {
                    return Ok(None);
                }
                remaining.min(skim_amount)
            }
            None => skim_amount,
        };
        if amount <= 0 {
            return Ok(None);
        }
        let new_total = current.saturating_add(amount);
        data.skimmed_total = Some(new_total);
        connection.execute(
            "UPDATE manashop_buffs SET data = ?1 WHERE id = ?2",
            params![data.to_json(), buff_id],
        )?;
        Ok(Some(BloodPactClaim {
            buff_id,
            skimmer_id,
            amount,
            new_total,
        }))
    }

    /// Reserve scaled Blood Pact capacity inside a caller-owned transaction.
    pub(crate) fn claim_blood_pact_extra_in(
        connection: &Connection,
        buff_id: i64,
        amount: i64,
    ) -> Result<i64, rusqlite::Error> {
        if amount <= 0 {
            return Ok(0);
        }
        let raw = connection
            .query_row(
                "SELECT data FROM manashop_buffs WHERE id = ?1",
                params![buff_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?;
        let Some(raw) = raw else {
            return Ok(0);
        };
        let mut data = BuffData::from_stored(raw.as_deref());
        let current = data.skimmed_total.unwrap_or(0);
        // A missing cap means an uncapped pact, matching
        // `claim_blood_pact_skim_in`; it must never read as zero headroom.
        let granted = match data.cap {
            Some(cap) => amount.min(cap.saturating_sub(current)).max(0),
            None => amount,
        };
        data.skimmed_total = Some(current.saturating_add(granted));
        connection.execute(
            "UPDATE manashop_buffs SET data = ?1 WHERE id = ?2",
            params![data.to_json(), buff_id],
        )?;
        Ok(granted)
    }

    /// Reconcile a reservation with the amount actually applied by protection.
    ///
    /// The caller owns the transaction, so a failed hostile settlement rolls
    /// back the reservation automatically. A successful but partially
    /// absorbed settlement leaves only the applied amount counted against the
    /// Blood Pact cap, matching Python's revert-after-protection behavior.
    pub(crate) fn settle_blood_pact_skim_in(
        connection: &Connection,
        buff_id: i64,
        reserved_amount: i64,
        applied_amount: i64,
    ) -> Result<(), rusqlite::Error> {
        if reserved_amount <= 0 {
            return Ok(());
        }
        let raw = connection
            .query_row(
                "SELECT data FROM manashop_buffs WHERE id = ?1",
                params![buff_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?;
        let Some(raw) = raw else {
            return Ok(());
        };
        let mut data = BuffData::from_stored(raw.as_deref());
        let current = data.skimmed_total.unwrap_or(0);
        let released = current.saturating_sub(reserved_amount);
        data.skimmed_total = Some(released.saturating_add(applied_amount.max(0)));
        connection.execute(
            "UPDATE manashop_buffs SET data = ?1 WHERE id = ?2",
            params![data.to_json(), buff_id],
        )?;
        Ok(())
    }

    /// Consume one Overgrowth charge inside a caller-owned Dig transaction.
    ///
    /// Dig settlement already holds a `BEGIN IMMEDIATE` transaction for the
    /// tunnel, wallet, inventory, and audit rows. Opening a second connection
    /// here would let a successful Dig commit while its charge spend fails (or
    /// vice versa), so the live runtime calls this helper before committing
    /// that transaction. `true` spends one charge and `false` leaves no usable
    /// charge. The transaction remains owned by the caller and is neither
    /// committed nor rolled back here.
    pub fn consume_overgrowth_charge_in_transaction(
        transaction: &Transaction<'_>,
        discord_id: i64,
        guild_id: Option<i64>,
        now: i64,
    ) -> Result<bool, ManashopRepositoryError> {
        let row = transaction
            .query_row(
                "SELECT id, data FROM manashop_buffs
                 WHERE discord_id = ?1 AND guild_id = ?2 AND buff_type = 'overgrowth'
                   AND triggered = 0 AND expires_at > ?3
                 ORDER BY granted_at DESC, id DESC LIMIT 1",
                params![discord_id, normalize_guild_id(guild_id), now],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        let Some((buff_id, raw)) = row else {
            return Ok(false);
        };
        let mut data = BuffData::from_stored(raw.as_deref());
        let charges = data.charges_remaining.unwrap_or(0);
        if charges <= 0 {
            transaction.execute(
                "UPDATE manashop_buffs SET triggered = 1 WHERE id = ?1",
                params![buff_id],
            )?;
            return Ok(false);
        }
        data.charges_remaining = Some(charges - 1);
        transaction.execute(
            "UPDATE manashop_buffs SET data = ?1, triggered = ?2 WHERE id = ?3",
            params![data.to_json(), i64::from(charges == 1), buff_id],
        )?;
        Ok(true)
    }

    /// Settle due debt only for guilds present in the live gateway snapshot.
    ///
    /// This prevents a development bot using a production database copy from
    /// applying financial state transitions for guilds it is not connected to.
    pub fn settle_due_dark_bargains_for_guilds(
        &self,
        now: i64,
        guild_ids: &BTreeSet<i64>,
    ) -> Result<Vec<DarkBargainSettlement>, ManashopRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let debts = {
            let mut statement = transaction.prepare(
                "SELECT id, discord_id, guild_id, data FROM manashop_buffs
                 WHERE buff_type = 'dark_bargain' AND triggered = 0 AND expires_at <= ?1
                 ORDER BY expires_at ASC, id ASC",
            )?;
            statement
                .query_map(params![now], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        let mut settlements = Vec::new();
        for (buff_id, discord_id, guild_id, raw) in debts {
            if !guild_ids.contains(&guild_id) {
                continue;
            }
            let data = BuffData::try_from_stored(raw.as_deref())?;
            let amount_due = data.amount_due.unwrap_or(0).max(0);
            let default_penalty = data.default_penalty.unwrap_or(1_600).max(0);
            let penalty_games = data.default_penalty_games.unwrap_or(5).max(0);
            let balance = balances::player_balance(&transaction, discord_id, guild_id)?;
            let Some(balance) = balance else {
                settlements.push(DarkBargainSettlement {
                    discord_id,
                    guild_id,
                    status: DarkBargainStatus::MissingPlayer,
                    amount: 0,
                });
                continue;
            };
            let (status, amount) = if balance >= amount_due {
                (DarkBargainStatus::Paid, amount_due)
            } else {
                (DarkBargainStatus::Defaulted, default_penalty)
            };
            let balance_after = balance
                .checked_sub(amount)
                .ok_or(ManashopRepositoryError::DarkBargainBalanceOverflow)?;
            let reason = match status {
                DarkBargainStatus::Paid => "dark bargain paid",
                DarkBargainStatus::Defaulted => "dark bargain defaulted",
                DarkBargainStatus::MissingPlayer => "dark bargain missing player",
            };
            LedgerContext::new("manashop_buff", reason)
                .related("dark_bargain", buff_id)
                .metadata(format!("{{\"buff_id\":{buff_id}}}"))
                .set(&transaction)?;
            transaction.execute(
                "UPDATE players
                 SET jopacoin_balance = ?1,
                     updated_at = CURRENT_TIMESTAMP
                 WHERE discord_id = ?2 AND guild_id = ?3",
                params![balance_after, discord_id, guild_id],
            )?;
            if status == DarkBargainStatus::Defaulted && amount > amount_due {
                balances::credit_nonprofit(&transaction, guild_id, amount - amount_due)?;
            }
            ledger::clear(&transaction)?;
            transaction.execute(
                "UPDATE players SET lowest_balance_ever = jopacoin_balance
                 WHERE discord_id = ?1 AND guild_id = ?2
                   AND (lowest_balance_ever IS NULL OR jopacoin_balance < lowest_balance_ever)",
                params![discord_id, guild_id],
            )?;
            if status == DarkBargainStatus::Defaulted {
                transaction.execute(
                    "INSERT INTO bankruptcy_state (
                         discord_id, guild_id, last_bankruptcy_at,
                         penalty_games_remaining, bankruptcy_count, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, 1, CURRENT_TIMESTAMP)
                     ON CONFLICT(discord_id, guild_id) DO UPDATE SET
                         last_bankruptcy_at = excluded.last_bankruptcy_at,
                         penalty_games_remaining = COALESCE(bankruptcy_state.penalty_games_remaining, 0)
                             + excluded.penalty_games_remaining,
                         bankruptcy_count = COALESCE(bankruptcy_state.bankruptcy_count, 0) + 1,
                         updated_at = CURRENT_TIMESTAMP",
                    params![discord_id, guild_id, now, penalty_games],
                )?;
            }
            transaction.execute(
                "UPDATE manashop_buffs SET triggered = 1 WHERE id = ?1",
                params![buff_id],
            )?;
            settlements.push(DarkBargainSettlement {
                discord_id,
                guild_id,
                status,
                amount,
            });
        }
        transaction.commit()?;
        Ok(settlements)
    }

    pub fn slow_drip_today(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
        claim_date: &str,
    ) -> Result<SlowDripState, ManashopRepositoryError> {
        let connection = self.connection()?;
        Ok(connection
            .query_row(
                "SELECT claimed_today, last_claim_at FROM slow_drip_claims
                 WHERE discord_id = ?1 AND guild_id = ?2 AND claim_date = ?3",
                params![discord_id, normalize_guild_id(guild_id), claim_date],
                |row| {
                    Ok(SlowDripState {
                        claimed_today: row.get(0)?,
                        last_claim_at: row.get(1)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    /// Start or refresh today's Slow Drip anchor without consuming any of the
    /// daily gross cap. Python uses this when there is no usable prior anchor
    /// and when the cap is already exhausted, so a later Dig cannot backfill
    /// time that was deliberately observed as ineligible.
    pub fn stamp_slow_drip_seen(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
        claim_date: &str,
        now: i64,
    ) -> Result<(), ManashopRepositoryError> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO slow_drip_claims (
                 discord_id, guild_id, claim_date, claimed_today, last_claim_at
             ) VALUES (?1, ?2, ?3, 0, ?4)
             ON CONFLICT(discord_id, guild_id, claim_date) DO UPDATE SET
                 last_claim_at = excluded.last_claim_at",
            params![discord_id, normalize_guild_id(guild_id), claim_date, now],
        )?;
        transaction.commit()?;
        Ok(())
    }
}

/// A delivered purchase pays the reserve once. Until completion its price remains refundable.
fn complete_purchase_in(
    transaction: &Transaction<'_>,
    purchase_id: &str,
    previous_status: &str,
    now: i64,
    rebate: i64,
) -> rusqlite::Result<bool> {
    let completed = transaction
        .query_row(
            "UPDATE manashop_purchases SET status='completed',updated_at=?1
         WHERE purchase_id=?2 AND status=?3 RETURNING guild_id,discord_id,cost",
            params![now, purchase_id, previous_status],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((guild_id, buyer_id, cost)) = completed else {
        return Ok(false);
    };
    LedgerContext::new("manashop", "completed mana purchase")
        .actor(buyer_id)
        .related("purchase", purchase_id)
        .set(transaction)?;
    balances::credit_nonprofit(transaction, guild_id, cost - rebate)?;
    ledger::clear(transaction)?;
    Ok(true)
}

fn map_purchase(row: &rusqlite::Row<'_>) -> Result<PurchaseRecord, rusqlite::Error> {
    Ok(PurchaseRecord {
        purchase_id: row.get(0)?,
        discord_id: row.get(1)?,
        guild_id: row.get(2)?,
        item_id: row.get(3)?,
        used_date: row.get(4)?,
        cost: row.get(5)?,
        tap_mana: row.get::<_, i64>(6)? != 0,
        status: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

fn map_buff(row: &rusqlite::Row<'_>) -> Result<BuffRecord, rusqlite::Error> {
    let raw = row.get::<_, Option<String>>(8)?;
    Ok(BuffRecord {
        id: row.get(0)?,
        discord_id: row.get(1)?,
        guild_id: row.get(2)?,
        buff_type: row.get(3)?,
        target_id: row.get(4)?,
        granted_at: row.get(5)?,
        expires_at: row.get(6)?,
        triggered: row.get::<_, i64>(7)? != 0,
        data: BuffData::from_stored(raw.as_deref()),
    })
}

fn query_buffs<P>(
    connection: &Connection,
    sql: &str,
    parameters: P,
) -> Result<Vec<BuffRecord>, ManashopRepositoryError>
where
    P: rusqlite::Params,
{
    let mut statement = connection.prepare(sql)?;
    statement
        .query_map(parameters, map_buff)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(Into::into)
}

#[cfg(test)]
#[path = "manashop_rework/tests.rs"]
mod tests;
