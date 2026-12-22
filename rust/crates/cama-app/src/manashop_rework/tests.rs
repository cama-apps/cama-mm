use std::cell::Cell;

use cama_db::manashop_rework_repository::{BuffRecord, ManashopRepository, PurchaseRequest};
use rusqlite::{Connection, params};

use crate::test_support::{FastTestDatabase, fast_migrated_database, open_test_database};

use super::*;

const USER: i64 = 111;
const ALLY: i64 = 222;
const TARGET: i64 = 333;
const GUILD: i64 = 9_001;
const NOW: i64 = 2_000_000_000;

struct Fixture {
    database: FastTestDatabase,
    repository: ManashopRepository,
    purchases: Cell<i64>,
}

impl Fixture {
    fn new() -> Self {
        let database = fast_migrated_database();
        let fixture = Self {
            repository: ManashopRepository::new(database.path()),
            database,
            purchases: Cell::new(0),
        };
        fixture
            .connection()
            .execute(
                "INSERT INTO players (discord_id, guild_id, discord_username, jopacoin_balance)
                 VALUES (?1, ?2, 'player', 100)",
                params![USER, GUILD],
            )
            .expect("register the buyer");
        fixture
    }

    fn connection(&self) -> Connection {
        open_test_database(self.database.path())
    }

    /// Runs one grant the way the shop does: inside a purchase by [`USER`].
    fn grant(
        &self,
        effect: impl FnOnce(BuffService<'_>) -> Result<i64, ManashopRepositoryError>,
    ) -> Result<i64, ManashopRepositoryError> {
        self.purchases.set(self.purchases.get() + 1);
        let purchase_id = format!("purchase-{}", self.purchases.get());
        let purchase = self.repository.try_purchase_item_atomic(PurchaseRequest {
            purchase_id: &purchase_id,
            discord_id: USER,
            guild_id: Some(GUILD),
            item_id: &purchase_id,
            used_date: "2033-05-18",
            cost: 0,
            tap_mana: false,
            now: NOW,
        })?;
        assert!(purchase.success, "{purchase:?}");
        self.repository
            .settle_item_purchase_atomic(&purchase_id, NOW, 0, |effects| {
                effect(BuffService::new(effects, NOW))
            })
    }

    fn active(&self, discord_id: i64, buff_type: BuffType) -> Vec<BuffRecord> {
        self.repository
            .active_for(discord_id, Some(GUILD), buff_type.as_str(), NOW)
            .expect("active buffs")
    }
}

#[test]
fn test_buff_service_grant_and_active_for() {
    let fixture = Fixture::new();
    fixture
        .grant(|service| service.grant_counterspell(USER, GUILD))
        .unwrap();
    let active = fixture.active(USER, BuffType::Counterspell);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].buff_type, "counterspell");
    assert!(active[0].expires_at > NOW);
}

#[test]
fn test_reprieve_grants_rolling_partial_protection_pool() {
    let fixture = Fixture::new();
    fixture
        .grant(|service| service.grant_reprieve(USER, GUILD))
        .unwrap();
    let data = &fixture.active(USER, BuffType::Reprieve)[0].data;
    assert_eq!(data.capacity, Some(25));
    assert_eq!(data.capacity_remaining, Some(25));
    assert_eq!(data.rate, Some(0.5));
    assert_eq!(data.shared, Some(false));
    assert_eq!(data.rolling_retroactive, Some(true));
}

#[test]
fn test_aegis_grants_full_75_jc_protection_pool() {
    let fixture = Fixture::new();
    fixture
        .grant(|service| service.grant_aegis(USER, GUILD))
        .unwrap();
    let data = &fixture.active(USER, BuffType::Aegis)[0].data;
    assert_eq!(data.capacity, Some(75));
    assert_eq!(data.capacity_remaining, Some(75));
    assert_eq!(data.rate, Some(1.0));
    assert_eq!(data.shared, Some(false));
    assert_eq!(data.rolling_retroactive, Some(false));
}

#[test]
fn blood_pact_skims_a_quarter_from_its_target() {
    let fixture = Fixture::new();
    fixture
        .grant(|service| service.grant_blood_pact(USER, GUILD, TARGET))
        .unwrap();
    let pact = &fixture.active(USER, BuffType::BloodPact)[0];
    assert_eq!(pact.target_id, Some(TARGET));
    assert_eq!(pact.data.skim_rate, Some(0.25));
    assert_eq!(pact.data.skimmed_total, Some(0));
    assert_eq!(pact.data.cap, None);
}

#[test]
fn test_overgrowth_regrant_refreshes_not_extends() {
    let fixture = Fixture::new();
    let first = fixture
        .grant(|service| service.grant_overgrowth(USER, GUILD))
        .unwrap();
    let second = fixture
        .grant(|service| service.grant_overgrowth(USER, GUILD))
        .unwrap();
    let active = fixture.active(USER, BuffType::Overgrowth);
    assert_eq!(active.len(), 1);
    assert_ne!(first, second);
    assert_eq!(active[0].id, second);
}

#[test]
fn test_overgrowth_regrant_collapses_pre_existing_duplicates() {
    let fixture = Fixture::new();
    let duplicate = || {
        fixture.grant(|service| service.grant(USER, GUILD, BuffType::Overgrowth, 12, None, None))
    };
    let leaked_a = duplicate().unwrap();
    let leaked_b = duplicate().unwrap();
    assert_eq!(fixture.active(USER, BuffType::Overgrowth).len(), 2);
    let new_id = fixture
        .grant(|service| service.grant_overgrowth(USER, GUILD))
        .unwrap();
    let active = fixture.active(USER, BuffType::Overgrowth);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, new_id);
    assert!(![leaked_a, leaked_b].contains(&new_id));
}

#[test]
fn test_sanctuary_records_both_caster_and_ally() {
    let fixture = Fixture::new();
    fixture
        .grant(|service| service.grant_sanctuary(USER, GUILD, ALLY))
        .unwrap();
    let active = fixture.active(USER, BuffType::Sanctuary);
    let row = &active[0];
    assert_eq!(row.target_id, Some(ALLY));
    assert_eq!(row.data.capacity, Some(150));
    assert_eq!(row.data.capacity_remaining, Some(150));
    assert_eq!(row.data.rate, Some(1.0));
    assert_eq!(row.data.shared, Some(true));
    assert_eq!(row.data.rolling_retroactive, Some(false));
    assert_eq!(row.data.caster_id, Some(USER));
    assert_eq!(row.data.ally_id, Some(ALLY));
    assert_eq!(row.data.protected_user_ids, vec![USER, ALLY]);
}

#[test]
fn dark_bargain_debt_and_principal_commit_together() {
    // The default penalty is charged off the debt buff alone, so a debt that
    // outlives a failed credit bills the player for money they never got.
    let fixture = Fixture::new();
    let error = fixture.grant(|service| service.grant_dark_bargain(ALLY, GUILD, 700, 800));
    assert!(error.is_err(), "an unregistered player can't be paid");
    assert!(
        fixture.active(ALLY, BuffType::DarkBargain).is_empty(),
        "no debt is left behind when the principal could not be paid"
    );

    fixture
        .grant(|service| service.grant_dark_bargain(USER, GUILD, 700, 800))
        .unwrap();
    assert_eq!(fixture.active(USER, BuffType::DarkBargain).len(), 1);
    let balance: i64 = fixture
        .connection()
        .query_row(
            "SELECT jopacoin_balance FROM players WHERE discord_id=?1 AND guild_id=?2",
            params![USER, GUILD],
            |row| row.get(0),
        )
        .expect("player balance");
    assert_eq!(balance, 900, "the principal is credited with the debt");
}

#[test]
fn test_overgrowth_grants_ten_dig_charges_to_the_buyer_only() {
    let fixture = Fixture::new();
    fixture
        .grant(|service| service.grant_overgrowth(USER, GUILD))
        .unwrap();
    assert_eq!(
        fixture.active(USER, BuffType::Overgrowth)[0]
            .data
            .charges_remaining,
        Some(10)
    );
    assert!(fixture.active(ALLY, BuffType::Overgrowth).is_empty());
}
