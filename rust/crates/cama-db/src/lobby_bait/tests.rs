use std::collections::BTreeSet;

use cama_domain::dota_lobby::LobbyKind;
use rusqlite::{Connection, params};
use tempfile::NamedTempFile;

use super::{
    BaitDuckOutcome, CreateLobbyBaitRequest, LobbyBaitRepository, LobbyBaitRepositoryError,
    LobbyBaitStatus,
};
use crate::test_support::{copy_migrated_database, open_test_database};

const GUILD: i64 = 42;
const OTHER_GUILD: i64 = 99;
const NOW: i64 = 1_786_100_000;

struct Fixture {
    database: NamedTempFile,
    repo: LobbyBaitRepository,
}

impl Fixture {
    fn new() -> Self {
        let database = NamedTempFile::new().expect("temporary lobby bait database");
        copy_migrated_database(database.path()).expect("copy migrated database");
        Self {
            repo: LobbyBaitRepository::new(database.path()),
            database,
        }
    }

    fn connection(&self) -> Connection {
        open_test_database(self.database.path())
    }

    fn add_player(&self, discord_id: i64, guild_id: i64, balance: i64) {
        self.connection()
            .execute(
                "INSERT INTO players (discord_id, guild_id, discord_username, jopacoin_balance)
                 VALUES (?1, ?2, ?3, ?4)",
                params![discord_id, guild_id, format!("Player{discord_id}"), balance],
            )
            .expect("insert player");
    }

    fn set_loan(&self, discord_id: i64, guild_id: i64, principal: i64, fee: i64) {
        self.connection()
            .execute(
                "INSERT OR REPLACE INTO loan_state (
                     discord_id, guild_id, outstanding_principal, outstanding_fee
                 ) VALUES (?1, ?2, ?3, ?4)",
                params![discord_id, guild_id, principal, fee],
            )
            .expect("insert loan");
    }

    fn balance(&self, discord_id: i64, guild_id: i64) -> i64 {
        self.connection()
            .query_row(
                "SELECT jopacoin_balance FROM players WHERE discord_id = ?1 AND guild_id = ?2",
                params![discord_id, guild_id],
                |row| row.get(0),
            )
            .expect("player balance")
    }

    fn ledger_reasons(&self, bait_id: i64) -> Vec<(i64, i64, String)> {
        let connection = self.connection();
        let mut statement = connection
            .prepare(
                "SELECT account_id, delta, reason
                 FROM economy_ledger_entries
                 WHERE source = 'lobby_bait' AND related_type = 'lobby_bait' AND related_id = ?1
                 ORDER BY rowid ASC",
            )
            .expect("prepare ledger query");
        statement
            .query_map([bait_id.to_string()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .expect("query ledger")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect ledger")
    }
}

fn base_request(poster_id: i64, bounty_amount: i64) -> CreateLobbyBaitRequest {
    CreateLobbyBaitRequest {
        guild_id: Some(GUILD),
        lobby_kind: LobbyKind::Open,
        lobby_message_id: Some(500),
        channel_id: 700,
        poster_id,
        target_id: None,
        bounty_amount,
        headline: "URGENT: FREE MMR".to_owned(),
        body: "Click immediately.".to_owned(),
        button_label: "Claim Free MMR".to_owned(),
        duck_label: None,
        embed_color: 0xe6_7e_22,
        max_active_bounties_per_poster: 1,
        max_active_bounties_per_lobby: 3,
        created_at: NOW,
    }
}

#[test]
fn bounty_escrows_claims_and_pays_out_on_shuffle_with_ledger_attribution() {
    let fixture = Fixture::new();
    fixture.add_player(1, GUILD, 200);
    fixture.add_player(2, GUILD, 50);
    fixture.add_player(3, GUILD, 50);

    let created = fixture
        .repo
        .create_bait(&base_request(1, 75))
        .expect("create bounty bait");
    assert_eq!(fixture.balance(1, GUILD), 125);
    assert_eq!(created.status, LobbyBaitStatus::Open);

    // Poster clicking their own bait cannot claim their own bounty.
    let self_click = fixture
        .repo
        .record_catch(created.bait_id, 1, &BTreeSet::from([1]), true, NOW + 5)
        .expect("poster catch");
    assert!(self_click.is_new_catch);
    assert!(!self_click.claimed_bounty);
    assert_eq!(self_click.bait.claimed_by, None);
    assert_eq!(self_click.bait.caught_count, 1);

    // An already-queued player who left and clicked cannot snipe the bounty.
    let snipe = fixture
        .repo
        .record_catch(created.bait_id, 3, &BTreeSet::from([1, 3]), false, NOW + 10)
        .expect("snipe catch blocked from claiming");
    assert!(snipe.is_new_catch);
    assert!(!snipe.claimed_bounty);
    assert_eq!(snipe.bait.claimed_by, None);
    assert_eq!(snipe.bait.caught_count, 2);

    // Another player clicking claims the bounty once; leaving and clicking again cannot retrigger or increment.
    let catch = fixture
        .repo
        .record_catch(
            created.bait_id,
            2,
            &BTreeSet::from([1, 2, 3]),
            true,
            NOW + 15,
        )
        .expect("player 2 catch");
    assert!(catch.is_new_catch);
    assert!(catch.claimed_bounty);
    assert_eq!(catch.bait.status, LobbyBaitStatus::Claimed);
    assert_eq!(catch.bait.claimed_by, Some(2));
    assert_eq!(catch.bait.caught_count, 3);
    assert_eq!(fixture.balance(2, GUILD), 50, "payout waits until shuffle");

    let repeat = fixture
        .repo
        .record_catch(
            created.bait_id,
            2,
            &BTreeSet::from([1, 2, 3]),
            true,
            NOW + 20,
        )
        .expect("repeat player 2 catch is a no-op");
    assert!(!repeat.is_new_catch);
    assert!(!repeat.claimed_bounty);
    assert_eq!(repeat.bait.caught_count, 3);

    let settled = fixture
        .repo
        .settle_for_shuffle(
            Some(GUILD),
            LobbyKind::Open,
            &BTreeSet::from([1, 2, 3]),
            NOW + 60,
        )
        .expect("settle on shuffle");
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].bait.status, LobbyBaitStatus::Paid);
    assert_eq!(settled[0].recipient_id, Some(2));
    assert_eq!(fixture.balance(1, GUILD), 125);
    assert_eq!(fixture.balance(2, GUILD), 125);

    assert_eq!(
        fixture.ledger_reasons(created.bait_id),
        vec![
            (1, -75, "bait bounty escrow".to_owned()),
            (2, 75, "bait bounty payout".to_owned()),
        ]
    );
}

#[test]
fn bounty_reclaims_if_claimer_leaves_and_refunds_if_unclaimed_or_reset() {
    let fixture = Fixture::new();
    fixture.add_player(1, GUILD, 300);
    fixture.add_player(2, GUILD, 10);
    fixture.add_player(3, GUILD, 10);
    fixture.add_player(4, GUILD, 10);

    let bait = fixture
        .repo
        .create_bait(&base_request(1, 50))
        .expect("create bounty");
    let first = fixture
        .repo
        .record_catch(bait.bait_id, 2, &BTreeSet::from([1, 2]), true, NOW + 10)
        .expect("player 2 claims");
    assert!(first.is_new_catch);
    assert!(first.claimed_bounty);

    // While player 2 is still in the lobby, player 3 cannot steal the claim.
    let blocked = fixture
        .repo
        .record_catch(bait.bait_id, 3, &BTreeSet::from([1, 2, 3]), true, NOW + 15)
        .expect("player 3 catches without stealing");
    assert!(blocked.is_new_catch);
    assert!(!blocked.claimed_bounty);
    assert_eq!(blocked.already_claimed_by, Some(2));
    assert_eq!(blocked.bait.claimed_by, Some(2));

    // Once player 2 leaves the lobby, a fresh clicker (player 4) can reclaim it,
    // while repeat clickers (player 3) cannot retrigger.
    let repeat_blocked = fixture
        .repo
        .record_catch(bait.bait_id, 3, &BTreeSet::from([1, 3]), true, NOW + 20)
        .expect("repeat player 3 cannot retrigger");
    assert!(!repeat_blocked.is_new_catch);
    assert!(!repeat_blocked.claimed_bounty);

    let reclaimed = fixture
        .repo
        .record_catch(bait.bait_id, 4, &BTreeSet::from([1, 4]), true, NOW + 25)
        .expect("player 4 reclaims after player 2 left");
    assert!(reclaimed.is_new_catch);
    assert!(reclaimed.claimed_bounty);
    assert_eq!(reclaimed.bait.claimed_by, Some(4));

    // If player 4 also left before shuffle, shuffle refunds poster.
    let settled = fixture
        .repo
        .settle_for_shuffle(Some(GUILD), LobbyKind::Open, &BTreeSet::from([1]), NOW + 90)
        .expect("refund on shuffle when claimer left");
    assert_eq!(settled[0].bait.status, LobbyBaitStatus::Refunded);
    assert_eq!(settled[0].recipient_id, Some(1));
    assert_eq!(fixture.balance(1, GUILD), 300);
    assert_eq!(fixture.balance(4, GUILD), 10);

    // Reset without shuffle also refunds claimed bounties.
    let second = fixture
        .repo
        .create_bait(&base_request(1, 40))
        .expect("create second bounty");
    fixture
        .repo
        .record_catch(second.bait_id, 2, &BTreeSet::from([1, 2]), true, NOW + 100)
        .expect("claim second");
    let refunded = fixture
        .repo
        .refund_for_reset(Some(GUILD), LobbyKind::Open, NOW + 120)
        .expect("refund on reset");
    assert_eq!(refunded.len(), 1);
    assert_eq!(refunded[0].bait.status, LobbyBaitStatus::Refunded);
    assert_eq!(fixture.balance(1, GUILD), 300);
}

#[test]
fn bounty_enforces_balance_loan_and_active_caps() {
    let fixture = Fixture::new();
    fixture.add_player(1, GUILD, 100);
    fixture.add_player(2, GUILD, 500);
    fixture.add_player(3, GUILD, 500);
    fixture.add_player(4, GUILD, 500);

    // Insufficient balance.
    assert!(matches!(
        fixture.repo.create_bait(&base_request(1, 150)),
        Err(LobbyBaitRepositoryError::InsufficientBalance {
            required: 150,
            available: 100
        })
    ));

    // Outstanding loan blocks bounty posting.
    fixture.set_loan(1, GUILD, 50, 10);
    assert!(matches!(
        fixture.repo.create_bait(&base_request(1, 25)),
        Err(LobbyBaitRepositoryError::OutstandingLoan {
            outstanding_total: 60
        })
    ));

    // Per-poster cap (1).
    fixture
        .repo
        .create_bait(&base_request(2, 20))
        .expect("poster 2 first bounty");
    assert!(matches!(
        fixture.repo.create_bait(&base_request(2, 20)),
        Err(LobbyBaitRepositoryError::PosterBountyCapReached { limit: 1 })
    ));

    // Per-lobby cap (3 total across posters).
    fixture
        .repo
        .create_bait(&base_request(3, 20))
        .expect("poster 3 bounty");
    fixture
        .repo
        .create_bait(&base_request(4, 20))
        .expect("poster 4 bounty");
    fixture.add_player(5, GUILD, 500);
    assert!(matches!(
        fixture.repo.create_bait(&base_request(5, 20)),
        Err(LobbyBaitRepositoryError::LobbyBountyCapReached { limit: 3 })
    ));
}

#[test]
fn targeted_bounty_and_duck_are_restricted_to_target_and_isolated_by_guild() {
    let fixture = Fixture::new();
    fixture.add_player(1, GUILD, 200);
    fixture.add_player(2, GUILD, 20);
    fixture.add_player(3, GUILD, 20);
    fixture.add_player(1, OTHER_GUILD, 200);

    let mut req = base_request(1, 60);
    req.target_id = Some(2);
    req.duck_label = Some("I'm Scared".to_owned());
    let bait = fixture
        .repo
        .create_bait(&req)
        .expect("create targeted bounty");

    // Non-target cannot duck or claim the targeted bounty.
    assert_eq!(
        fixture
            .repo
            .record_duck(bait.bait_id, 3, NOW + 10)
            .expect("non-target duck"),
        BaitDuckOutcome::NotTarget
    );
    let bystander = fixture
        .repo
        .record_catch(bait.bait_id, 3, &BTreeSet::from([1, 3]), true, NOW + 12)
        .expect("bystander catch");
    assert!(bystander.is_new_catch);
    assert!(!bystander.claimed_bounty);
    assert_eq!(bystander.bait.claimed_by, None);

    // Target can duck once.
    assert!(matches!(
        fixture
            .repo
            .record_duck(bait.bait_id, 2, NOW + 15)
            .expect("target duck"),
        BaitDuckOutcome::Ducked(_)
    ));
    assert_eq!(
        fixture
            .repo
            .record_duck(bait.bait_id, 2, NOW + 20)
            .expect("repeat duck"),
        BaitDuckOutcome::AlreadyDucked
    );

    // Target can still cave and claim the bounty.
    let claimed = fixture
        .repo
        .record_catch(bait.bait_id, 2, &BTreeSet::from([1, 2, 3]), true, NOW + 25)
        .expect("target claim");
    assert!(claimed.is_new_catch);
    assert!(claimed.claimed_bounty);
    assert_eq!(claimed.bait.claimed_by, Some(2));

    // Orphan refund in another guild does not touch GUILD.
    let other_settled = fixture
        .repo
        .refund_orphaned_for_guild(Some(OTHER_GUILD), &BTreeSet::new(), NOW + 30)
        .expect("other guild orphan sweep");
    assert!(other_settled.is_empty());
    assert_eq!(
        fixture.repo.get_bait(bait.bait_id).unwrap().unwrap().status,
        LobbyBaitStatus::Claimed
    );

    // Cancel unsent refunds cleanly.
    let mut unsent_req = base_request(1, 30);
    unsent_req.lobby_kind = LobbyKind::LowSkill;
    let unsent = fixture.repo.create_bait(&unsent_req).expect("unsent bait");
    assert_eq!(fixture.balance(1, GUILD), 110);
    fixture
        .repo
        .cancel_unsent_bait(unsent.bait_id, NOW + 35)
        .expect("cancel unsent");
    assert_eq!(fixture.balance(1, GUILD), 140);
}
