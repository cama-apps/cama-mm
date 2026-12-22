use std::collections::BTreeSet;
use std::sync::{Arc, Barrier};
use std::thread;

use rusqlite::{Connection, TransactionBehavior, params};
use tempfile::NamedTempFile;

use crate::test_support::{copy_migrated_database, open_test_database};

use super::*;

impl ManashopRepository {
    fn get_item_purchase(
        &self,
        purchase_id: &str,
    ) -> Result<Option<PurchaseRecord>, ManashopRepositoryError> {
        let connection = self.connection()?;
        connection
            .query_row(
                "SELECT purchase_id, discord_id, guild_id, item_id, used_date,
                        cost, tap_mana, status, created_at, updated_at
                 FROM manashop_purchases WHERE purchase_id = ?1",
                params![purchase_id],
                map_purchase,
            )
            .optional()
            .map_err(Into::into)
    }

    fn balance(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
    ) -> Result<Option<i64>, ManashopRepositoryError> {
        let connection = self.connection()?;
        connection
            .query_row(
                "SELECT COALESCE(jopacoin_balance, 0) FROM players
                 WHERE discord_id = ?1 AND guild_id = ?2",
                params![discord_id, Self::normalize_guild_id(guild_id)],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }
}

impl ManashopRepository {
    /// Test fixture: observe the daily mana tap.
    fn is_mana_consumed(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
    ) -> Result<bool, ManashopRepositoryError> {
        let connection = self.connection()?;
        Ok(connection
            .query_row(
                "SELECT consumed_today FROM player_mana
                 WHERE discord_id = ?1 AND guild_id = ?2",
                params![discord_id, Self::normalize_guild_id(guild_id)],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some_and(|value| value != 0))
    }

    /// Test fixture: observe the daily manashop claim.
    fn was_item_used_today(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
        item_id: &str,
        used_date: &str,
    ) -> Result<bool, ManashopRepositoryError> {
        let connection = self.connection()?;
        Ok(connection
            .query_row(
                "SELECT 1 FROM manashop_daily_uses
                 WHERE discord_id = ?1 AND guild_id = ?2
                   AND item_id = ?3 AND used_date = ?4",
                params![
                    discord_id,
                    Self::normalize_guild_id(guild_id),
                    item_id,
                    used_date
                ],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Test fixture: seed Slow Drip claims.
    fn add_slow_drip_claim(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
        claim_date: &str,
        amount: i64,
        now: i64,
    ) -> Result<(), ManashopRepositoryError> {
        if amount <= 0 {
            return Ok(());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO slow_drip_claims (
                 discord_id, guild_id, claim_date, claimed_today, last_claim_at
             ) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(discord_id, guild_id, claim_date) DO UPDATE SET
                 claimed_today = claimed_today + excluded.claimed_today,
                 last_claim_at = excluded.last_claim_at",
            params![
                discord_id,
                Self::normalize_guild_id(guild_id),
                claim_date,
                amount,
                now
            ],
        )?;
        transaction.commit()?;
        Ok(())
    }
}

const USER: i64 = 111;
const ALLY: i64 = 222;
const TARGET: i64 = 333;
const GUILD: i64 = 9_001;
const NOW: i64 = 2_000_000_000;
const TODAY: &str = "2026-05-09";

struct Fixture {
    file: NamedTempFile,
    repository: ManashopRepository,
}

impl Fixture {
    fn new() -> Self {
        let file = NamedTempFile::new().expect("temporary SQLite file");
        copy_migrated_database(file.path()).expect("copy the migrated schema");
        Self {
            repository: ManashopRepository::new(file.path()),
            file,
        }
    }

    fn connection(&self) -> Connection {
        open_test_database(self.file.path())
    }

    fn register(&self, discord_id: i64, guild_id: i64, balance: i64) {
        self.connection()
            .execute(
                "INSERT INTO players
                     (discord_id, guild_id, discord_username, jopacoin_balance)
                 VALUES (?1, ?2, 'player', ?3)",
                params![discord_id, guild_id, balance],
            )
            .expect("register fixture player");
    }
}

fn purchase<'a>(
    purchase_id: &'a str,
    item_id: &'a str,
    cost: i64,
    tap: bool,
) -> PurchaseRequest<'a> {
    PurchaseRequest {
        purchase_id,
        discord_id: USER,
        guild_id: Some(GUILD),
        item_id,
        used_date: TODAY,
        cost,
        tap_mana: tap,
        now: NOW,
    }
}

impl ManashopRepository {
    /// Claim one player's day through the live batch claim.
    pub(crate) fn claim_mana_atomic(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
        land: &str,
        assigned_date: &str,
    ) -> Result<bool, crate::mana_service_repository::ManaRepositoryError> {
        crate::mana_service_repository::ManaRepository::new(&self.path).claim_mana_atomic(
            discord_id,
            guild_id,
            land,
            assigned_date,
        )
    }
}

#[test]
fn test_protection_plains_claim_resets_guardian_capacity_only_for_plains() {
    let fixture = Fixture::new();
    assert!(
        fixture
            .repository
            .claim_mana_atomic(USER, Some(GUILD), "Plains", TODAY)
            .unwrap()
    );
    assert_eq!(
        fixture
            .connection()
            .query_row(
                "SELECT white_shield_remaining FROM player_mana
                 WHERE discord_id=?1 AND guild_id=?2",
                params![USER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        25
    );
    fixture
        .connection()
        .execute(
            "UPDATE player_mana SET white_shield_remaining=7
             WHERE discord_id=?1 AND guild_id=?2",
            params![USER, GUILD],
        )
        .unwrap();
    assert!(
        !fixture
            .repository
            .claim_mana_atomic(USER, Some(GUILD), "Plains", TODAY)
            .unwrap()
    );
    assert_eq!(
        fixture
            .connection()
            .query_row(
                "SELECT white_shield_remaining FROM player_mana
                 WHERE discord_id=?1 AND guild_id=?2",
                params![USER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        7
    );
    assert!(
        fixture
            .repository
            .claim_mana_atomic(USER, Some(GUILD), "Forest", "2026-05-10")
            .unwrap()
    );
    assert_eq!(
        fixture
            .connection()
            .query_row(
                "SELECT white_shield_remaining FROM player_mana
                 WHERE discord_id=?1 AND guild_id=?2",
                params![USER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
    assert!(
        fixture
            .repository
            .claim_mana_atomic(USER, Some(GUILD), "Plains", "2026-05-11")
            .unwrap()
    );
    assert_eq!(
        fixture
            .connection()
            .query_row(
                "SELECT white_shield_remaining FROM player_mana
                 WHERE discord_id=?1 AND guild_id=?2",
                params![USER, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        25
    );
}

#[test]
fn test_manashop_purchase_shortfall_does_not_claim_or_tap() {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 40);
    fixture
        .repository
        .claim_mana_atomic(USER, Some(GUILD), "Mountain", TODAY)
        .unwrap();
    let result = fixture
        .repository
        .try_purchase_item_atomic(purchase("short", "wildfire", 150, true))
        .unwrap();
    assert_eq!(
        result,
        PurchaseResult::rejected(PurchaseFailureReason::InsufficientBalance, 40)
    );
    assert!(
        !fixture
            .repository
            .was_item_used_today(USER, Some(GUILD), "wildfire", TODAY)
            .unwrap()
    );
    assert!(
        !fixture
            .repository
            .is_mana_consumed(USER, Some(GUILD))
            .unwrap()
    );
}

#[test]
fn purchase_completion_failure_rolls_back_effect_and_rebate_then_recovers_pending_debit() {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 200);
    fixture
        .repository
        .claim_mana_atomic(USER, Some(GUILD), "Mountain", TODAY)
        .unwrap();
    fixture
        .repository
        .try_purchase_item_atomic(purchase("interrupted", "wildfire", 150, true))
        .unwrap();
    fixture.connection().execute_batch(
        "CREATE TRIGGER reject_purchase_completion BEFORE UPDATE OF status ON manashop_purchases
         WHEN NEW.status='completed' BEGIN SELECT RAISE(ABORT,'completion interrupted'); END;"
    ).unwrap();
    let error = fixture
        .repository
        .settle_item_purchase_atomic("interrupted", NOW, 37, |effects| {
            effects.grant_buff(GrantBuffRequest {
                discord_id: USER,
                guild_id: Some(GUILD),
                buff_type: "counterspell",
                target_id: None,
                granted_at: NOW,
                expires_at: NOW + 86_400,
                data: None,
            })
        })
        .unwrap_err();
    assert!(error.to_string().contains("completion interrupted"));
    assert_eq!(
        fixture.repository.balance(USER, Some(GUILD)).unwrap(),
        Some(50)
    );
    assert_eq!(
        fixture
            .connection()
            .query_row("SELECT COUNT(*) FROM manashop_buffs", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        fixture
            .repository
            .get_item_purchase("interrupted")
            .unwrap()
            .unwrap()
            .status,
        "pending"
    );
    let restarted = ManashopRepository::new(fixture.file.path());
    let mut retry = purchase("retry", "wildfire", 150, true);
    retry.now = NOW + PENDING_PURCHASE_STALE_SECONDS + 1;
    assert!(restarted.try_purchase_item_atomic(retry).unwrap().success);
    assert_eq!(restarted.balance(USER, Some(GUILD)).unwrap(), Some(50));
    assert_eq!(
        restarted
            .get_item_purchase("interrupted")
            .unwrap()
            .unwrap()
            .status,
        "refunded"
    );
}

#[test]
fn completed_purchase_cannot_replay_or_refund_its_effect_and_rebate() {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 200);
    fixture
        .repository
        .claim_mana_atomic(USER, Some(GUILD), "Plains", TODAY)
        .unwrap();
    fixture
        .repository
        .try_purchase_item_atomic(purchase("settled", "sanctuary", 90, true))
        .unwrap();
    fixture
        .repository
        .settle_item_purchase_atomic("settled", NOW, 22, |effects| {
            effects.grant_buff(GrantBuffRequest {
                discord_id: USER,
                guild_id: Some(GUILD),
                buff_type: "sanctuary",
                target_id: Some(ALLY),
                granted_at: NOW,
                expires_at: NOW + 86_400,
                data: None,
            })
        })
        .unwrap();
    let restarted = ManashopRepository::new(fixture.file.path());
    assert!(
        !restarted
            .refund_item_purchase_atomic("settled", NOW + 1)
            .unwrap()
    );
    let replay: Result<(), _> =
        restarted.settle_item_purchase_atomic("settled", NOW + 1, 22, |_| {
            panic!("completed effects must not execute again")
        });
    assert!(replay.is_err());
    assert_eq!(restarted.balance(USER, Some(GUILD)).unwrap(), Some(132));
    assert_eq!(
        fixture
            .connection()
            .query_row(
                "SELECT COALESCE(SUM(total_collected), 0) FROM nonprofit_fund WHERE guild_id=?1",
                [GUILD],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        68
    );
    assert!(restarted.is_mana_consumed(USER, Some(GUILD)).unwrap());
    assert_eq!(
        fixture
            .connection()
            .query_row("SELECT COUNT(*) FROM manashop_buffs", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn abandoned_previous_day_purchase_refunds_without_untapping_completed_current_mana() {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 200);
    fixture
        .repository
        .claim_mana_atomic(USER, Some(GUILD), "Mountain", TODAY)
        .unwrap();
    fixture
        .repository
        .try_purchase_item_atomic(purchase("old-day", "wildfire", 150, true))
        .unwrap();
    fixture
        .repository
        .claim_mana_atomic(USER, Some(GUILD), "Island", "2026-05-10")
        .unwrap();
    let mut current = purchase("current-day", "counterspell", 40, true);
    current.used_date = "2026-05-10";
    current.now = NOW + 61;
    fixture
        .repository
        .try_purchase_item_atomic(current)
        .unwrap();
    fixture
        .repository
        .settle_item_purchase_atomic("current-day", NOW + 61, 0, |_| Ok(()))
        .unwrap();
    let restarted = ManashopRepository::new(fixture.file.path());
    assert_eq!(
        restarted.recover_stale_pending_purchases(NOW + 61).unwrap(),
        1
    );
    assert_eq!(restarted.balance(USER, Some(GUILD)).unwrap(), Some(160));
    assert!(restarted.is_mana_consumed(USER, Some(GUILD)).unwrap());
    assert_eq!(
        restarted
            .get_item_purchase("old-day")
            .unwrap()
            .unwrap()
            .status,
        "refunded"
    );
    assert_eq!(
        restarted
            .get_item_purchase("current-day")
            .unwrap()
            .unwrap()
            .status,
        "completed"
    );
    assert_eq!(
        restarted.recover_stale_pending_purchases(NOW + 62).unwrap(),
        0
    );
}

#[test]
fn test_manashop_purchase_rolls_back_claim_and_tap_on_debit_error() {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 200);
    fixture
        .repository
        .claim_mana_atomic(USER, Some(GUILD), "Mountain", TODAY)
        .unwrap();
    fixture
        .connection()
        .execute_batch(
            "CREATE TRIGGER fail_manashop_debit
         BEFORE UPDATE OF jopacoin_balance ON players
         BEGIN SELECT RAISE(ABORT, 'forced debit failure'); END;",
        )
        .unwrap();
    let error = fixture
        .repository
        .try_purchase_item_atomic(purchase("rollback", "wildfire", 150, true))
        .expect_err("trigger aborts debit");
    assert!(error.to_string().contains("forced debit failure"));
    assert_eq!(
        fixture.repository.balance(USER, Some(GUILD)).unwrap(),
        Some(200)
    );
    assert!(
        !fixture
            .repository
            .was_item_used_today(USER, Some(GUILD), "wildfire", TODAY)
            .unwrap()
    );
    assert!(
        !fixture
            .repository
            .is_mana_consumed(USER, Some(GUILD))
            .unwrap()
    );
}

#[test]
fn test_concurrent_manashop_purchases_cannot_overdraw_or_leak_claims() {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 100);
    fixture
        .repository
        .claim_mana_atomic(USER, Some(GUILD), "Mountain", TODAY)
        .unwrap();
    let repository = Arc::new(fixture.repository.clone());
    let barrier = Arc::new(Barrier::new(2));
    let handles = ["item_a", "item_b"].map(|item| {
        let repository = Arc::clone(&repository);
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            barrier.wait();
            repository
                .try_purchase_item_atomic(purchase(item, item, 75, false))
                .unwrap()
        })
    });
    let results = handles.map(|handle| handle.join().expect("purchase thread"));
    assert_eq!(results.iter().filter(|result| result.success).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter_map(|result| result.reason)
            .collect::<Vec<_>>(),
        vec![PurchaseFailureReason::InsufficientBalance]
    );
    assert_eq!(repository.balance(USER, Some(GUILD)).unwrap(), Some(25));
    let claimed = ["item_a", "item_b"]
        .into_iter()
        .filter(|item| {
            repository
                .was_item_used_today(USER, Some(GUILD), item, TODAY)
                .unwrap()
        })
        .count();
    assert_eq!(claimed, 1);
}

#[test]
fn test_manashop_refund_is_atomic_idempotent_and_restores_tap() {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 200);
    fixture
        .repository
        .claim_mana_atomic(USER, Some(GUILD), "Mountain", TODAY)
        .unwrap();
    let bought = fixture
        .repository
        .try_purchase_item_atomic(purchase("refund", "wildfire", 150, true))
        .unwrap();
    assert!(bought.success);
    assert_eq!(
        fixture
            .repository
            .get_item_purchase("refund")
            .unwrap()
            .unwrap()
            .status,
        "pending"
    );
    assert!(
        fixture
            .repository
            .refund_item_purchase_atomic("refund", NOW + 1)
            .unwrap()
    );
    assert!(
        !fixture
            .repository
            .refund_item_purchase_atomic("refund", NOW + 2)
            .unwrap()
    );
    assert_eq!(
        fixture
            .repository
            .get_item_purchase("refund")
            .unwrap()
            .unwrap()
            .status,
        "refunded"
    );
    assert_eq!(
        fixture.repository.balance(USER, Some(GUILD)).unwrap(),
        Some(200)
    );
    assert!(
        !fixture
            .repository
            .was_item_used_today(USER, Some(GUILD), "wildfire", TODAY)
            .unwrap()
    );
    assert!(
        !fixture
            .repository
            .is_mana_consumed(USER, Some(GUILD))
            .unwrap()
    );
}

#[test]
fn test_manashop_stale_refund_cannot_reverse_repurchase() {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 400);
    fixture
        .repository
        .claim_mana_atomic(USER, Some(GUILD), "Mountain", TODAY)
        .unwrap();
    fixture
        .repository
        .try_purchase_item_atomic(purchase("first", "wildfire", 150, true))
        .unwrap();
    assert!(
        fixture
            .repository
            .refund_item_purchase_atomic("first", NOW + 1)
            .unwrap()
    );
    let mut second = purchase("second", "wildfire", 150, true);
    second.now = NOW + 2;
    assert!(
        fixture
            .repository
            .try_purchase_item_atomic(second)
            .unwrap()
            .success
    );
    assert!(
        !fixture
            .repository
            .refund_item_purchase_atomic("first", NOW + 3)
            .unwrap()
    );
    assert_eq!(
        fixture.repository.balance(USER, Some(GUILD)).unwrap(),
        Some(250)
    );
    assert!(
        fixture
            .repository
            .was_item_used_today(USER, Some(GUILD), "wildfire", TODAY)
            .unwrap()
    );
    assert!(
        fixture
            .repository
            .is_mana_consumed(USER, Some(GUILD))
            .unwrap()
    );
}

#[test]
fn test_manashop_retry_recovers_purchase_abandoned_before_effects() {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 400);
    fixture
        .repository
        .claim_mana_atomic(USER, Some(GUILD), "Mountain", TODAY)
        .unwrap();
    fixture
        .repository
        .try_purchase_item_atomic(purchase("abandoned", "wildfire", 150, true))
        .unwrap();
    fixture
        .connection()
        .execute(
            "UPDATE manashop_purchases SET updated_at = 0 WHERE purchase_id = 'abandoned'",
            [],
        )
        .unwrap();
    let mut retry = purchase("retried", "wildfire", 150, true);
    retry.now = NOW + 100;
    let result = fixture.repository.try_purchase_item_atomic(retry).unwrap();
    assert!(result.success);
    assert_eq!(
        fixture
            .repository
            .get_item_purchase("abandoned")
            .unwrap()
            .unwrap()
            .status,
        "refunded"
    );
    assert_eq!(
        fixture.repository.balance(USER, Some(GUILD)).unwrap(),
        Some(250)
    );
    assert!(
        fixture
            .repository
            .is_mana_consumed(USER, Some(GUILD))
            .unwrap()
    );
}

fn overgrowth_fixture() -> Fixture {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 100);
    fixture
        .repository
        .grant_buff(GrantBuffRequest {
            discord_id: USER,
            guild_id: Some(GUILD),
            buff_type: "overgrowth",
            target_id: None,
            granted_at: NOW,
            expires_at: NOW + 3_600,
            data: Some(&BuffData {
                charges_remaining: Some(2),
                ..BuffData::default()
            }),
        })
        .expect("grant Overgrowth");
    fixture
}

#[test]
fn test_overgrowth_charge_consumption_commits_with_caller_transaction() {
    let fixture = overgrowth_fixture();
    let mut connection = fixture.connection();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin caller transaction");
    assert!(
        ManashopRepository::consume_overgrowth_charge_in_transaction(
            &transaction,
            USER,
            Some(GUILD),
            NOW,
        )
        .expect("consume Overgrowth charge in caller transaction")
    );
    transaction
        .execute(
            "UPDATE players SET jopacoin_balance=jopacoin_balance+1
             WHERE discord_id=?1 AND guild_id=?2",
            params![USER, GUILD],
        )
        .expect("write sibling Dig settlement in same transaction");
    transaction.commit().expect("commit caller transaction");

    let active = fixture
        .repository
        .active_for(USER, Some(GUILD), "overgrowth", NOW)
        .expect("read committed Overgrowth state");
    assert_eq!(active[0].data.charges_remaining, Some(1));
    assert_eq!(
        fixture.repository.balance(USER, Some(GUILD)).unwrap(),
        Some(101)
    );
}

#[test]
fn test_overgrowth_charge_consumption_rolls_back_with_caller_transaction() {
    let fixture = overgrowth_fixture();
    let mut connection = fixture.connection();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin caller transaction");
    assert!(
        ManashopRepository::consume_overgrowth_charge_in_transaction(
            &transaction,
            USER,
            Some(GUILD),
            NOW,
        )
        .expect("consume Overgrowth charge in caller transaction")
    );
    transaction.rollback().expect("rollback caller transaction");

    let active = fixture
        .repository
        .active_for(USER, Some(GUILD), "overgrowth", NOW)
        .expect("read rolled-back Overgrowth state");
    assert_eq!(active[0].data.charges_remaining, Some(2));
}

#[test]
fn test_slow_drip_get_today_defaults() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture
            .repository
            .slow_drip_today(USER, Some(GUILD), TODAY)
            .unwrap(),
        SlowDripState::default()
    );
}

#[test]
fn test_slow_drip_add_claim_accumulates() {
    let fixture = Fixture::new();
    fixture
        .repository
        .add_slow_drip_claim(USER, Some(GUILD), TODAY, 30, NOW)
        .unwrap();
    fixture
        .repository
        .add_slow_drip_claim(USER, Some(GUILD), TODAY, 50, NOW + 1)
        .unwrap();
    assert_eq!(
        fixture
            .repository
            .slow_drip_today(USER, Some(GUILD), TODAY)
            .unwrap(),
        SlowDripState {
            claimed_today: 80,
            last_claim_at: NOW + 1
        }
    );
}

#[test]
fn test_slow_drip_per_day_isolation() {
    let fixture = Fixture::new();
    fixture
        .repository
        .add_slow_drip_claim(USER, Some(GUILD), TODAY, 100, NOW)
        .unwrap();
    assert_eq!(
        fixture
            .repository
            .slow_drip_today(USER, Some(GUILD), TODAY)
            .unwrap()
            .claimed_today,
        100
    );
    assert_eq!(
        fixture
            .repository
            .slow_drip_today(USER, Some(GUILD), "2026-05-10")
            .unwrap()
            .claimed_today,
        0
    );
}

#[test]
fn test_slow_drip_stamp_seen_preserves_gross_cap_and_refreshes_anchor() {
    let fixture = Fixture::new();
    fixture
        .repository
        .stamp_slow_drip_seen(USER, Some(GUILD), TODAY, NOW)
        .expect("initial zero-amount stamp");
    assert_eq!(
        fixture
            .repository
            .slow_drip_today(USER, Some(GUILD), TODAY)
            .expect("stamped state"),
        SlowDripState {
            claimed_today: 0,
            last_claim_at: NOW,
        }
    );
    fixture
        .repository
        .add_slow_drip_claim(USER, Some(GUILD), TODAY, 30, NOW + 1)
        .expect("record gross claim");
    fixture
        .repository
        .stamp_slow_drip_seen(USER, Some(GUILD), TODAY, NOW + 2)
        .expect("refresh capped anchor");
    assert_eq!(
        fixture
            .repository
            .slow_drip_today(USER, Some(GUILD), TODAY)
            .expect("refreshed state"),
        SlowDripState {
            claimed_today: 30,
            last_claim_at: NOW + 2,
        }
    );
}

fn grant_uncapped_blood_pact(fixture: &Fixture) -> i64 {
    fixture
        .repository
        .grant_buff(GrantBuffRequest {
            discord_id: USER,
            guild_id: Some(GUILD),
            buff_type: "blood_pact",
            target_id: Some(TARGET),
            granted_at: NOW,
            expires_at: NOW + 86_400,
            data: Some(&BuffData {
                skimmed_total: Some(0),
                skim_rate: Some(0.25),
                cap: None,
                ..BuffData::default()
            }),
        })
        .expect("grant uncapped Blood Pact")
}

#[test]
fn test_blood_pact_extra_claim_in_transaction_treats_missing_cap_as_unlimited() {
    let fixture = Fixture::new();
    let buff_id = grant_uncapped_blood_pact(&fixture);

    let mut connection = open_test_database(fixture.file.path());
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin caller transaction");
    let granted = ManashopRepository::claim_blood_pact_extra_in(&transaction, buff_id, 40)
        .expect("claim scaled extra in caller transaction");
    transaction.commit().expect("commit caller transaction");

    assert_eq!(
        granted, 40,
        "an uncapped pact must grant the full scaled extra, not zero headroom"
    );
    let active = fixture
        .repository
        .active_for(USER, Some(GUILD), "blood_pact", NOW)
        .expect("read pact data");
    assert_eq!(active[0].data.skimmed_total, Some(40));
}

#[test]
fn blood_pact_targets_are_active_pacts_in_one_guild() {
    let fixture = Fixture::new();
    let pact = |guild_id, target_id| {
        fixture
            .repository
            .grant_buff(GrantBuffRequest {
                discord_id: USER,
                guild_id: Some(guild_id),
                buff_type: "blood_pact",
                target_id: Some(target_id),
                granted_at: NOW,
                expires_at: NOW + 86_400,
                data: None,
            })
            .expect("grant Blood Pact")
    };
    pact(GUILD, TARGET);
    pact(GUILD + 1, ALLY);
    let triggered = pact(GUILD, ALLY);
    fixture
        .connection()
        .execute(
            "UPDATE manashop_buffs SET triggered = 1 WHERE id = ?1",
            [triggered],
        )
        .expect("trigger one pact");

    let targets = [ALLY, TARGET, 999_999, TARGET];
    let lookup = |now| {
        fixture
            .repository
            .blood_pact_targets(&targets, GUILD, now)
            .expect("pact targets")
    };
    assert_eq!(lookup(NOW), BTreeSet::from([TARGET]));
    assert_eq!(lookup(NOW + 86_400), BTreeSet::new());
}

/// Book a bargain that fell due a second ago, then settle it.
fn settle_overdue_bargain(fixture: &Fixture, discord_id: i64) -> Vec<DarkBargainSettlement> {
    fixture
        .repository
        .grant_buff(GrantBuffRequest {
            discord_id,
            guild_id: Some(GUILD),
            buff_type: "dark_bargain",
            target_id: None,
            granted_at: NOW - 100,
            expires_at: NOW - 1,
            data: Some(&BuffData {
                amount_due: Some(700),
                default_penalty: Some(1_600),
                default_penalty_games: Some(5),
                ..BuffData::default()
            }),
        })
        .expect("grant Dark Bargain");
    settle_bargains(fixture, GUILD)
}

fn settle_bargains(fixture: &Fixture, live_guild: i64) -> Vec<DarkBargainSettlement> {
    fixture
        .repository
        .settle_due_dark_bargains_for_guilds(NOW, &BTreeSet::from([live_guild]))
        .expect("settle due Dark Bargains")
}

#[test]
fn an_affordable_dark_bargain_is_paid_once() {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 1_103);
    let settled = settle_overdue_bargain(&fixture, USER);
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].status, DarkBargainStatus::Paid);
    assert_eq!(settled[0].amount, 700);
    assert!(settle_bargains(&fixture, GUILD).is_empty());
    assert_eq!(
        fixture.repository.balance(USER, Some(GUILD)).unwrap(),
        Some(403)
    );
}

#[test]
fn an_unaffordable_dark_bargain_adds_the_default_penalty() {
    let fixture = Fixture::new();
    fixture.register(USER, GUILD, 303);
    let settled = settle_overdue_bargain(&fixture, USER);
    assert_eq!(settled[0].status, DarkBargainStatus::Defaulted);
    assert_eq!(settled[0].amount, 1_600);
    assert_eq!(
        fixture.repository.balance(USER, Some(GUILD)).unwrap(),
        Some(-1_297)
    );
    let penalty_games: i64 = fixture
        .connection()
        .query_row(
            "SELECT penalty_games_remaining FROM bankruptcy_state
             WHERE discord_id = ?1 AND guild_id = ?2",
            params![USER, GUILD],
            |row| row.get(0),
        )
        .expect("bankruptcy state");
    assert_eq!(penalty_games, 5);
}

#[test]
fn a_dark_bargain_stays_due_while_its_player_or_guild_is_missing() {
    let fixture = Fixture::new();
    let settled = settle_overdue_bargain(&fixture, USER);
    assert_eq!(settled[0].status, DarkBargainStatus::MissingPlayer);
    assert_eq!(settled[0].amount, 0);

    fixture.register(USER, GUILD, 700);
    assert!(settle_bargains(&fixture, GUILD + 1).is_empty());
    assert_eq!(
        settle_bargains(&fixture, GUILD)[0].status,
        DarkBargainStatus::Paid
    );
}
