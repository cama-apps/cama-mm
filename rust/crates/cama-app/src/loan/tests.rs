use super::*;
use crate::test_support::{FastTestDatabase, fast_migrated_database};

const GUILD: Option<i64> = Some(77);
const NOW: i64 = 1_700_000_000;
const MATCH: i64 = 100;

fn terms() -> LoanTerms {
    LoanTerms {
        cooldown_seconds: 259_200,
        max_amount: 100,
        fee_rate: 0.20,
    }
}

struct Fixture {
    database: FastTestDatabase,
    loans: LoanRepository,
}

impl Fixture {
    fn new(players: &[i64]) -> Self {
        let database = fast_migrated_database();
        let loans = LoanRepository::new(database.path());
        let connection = cama_db::open_runtime_connection(database.path()).unwrap();
        for player in players {
            connection
                .execute(
                    "INSERT INTO players (discord_id, guild_id, discord_username, jopacoin_balance)
                     VALUES (?1, ?2, 'player', 50)",
                    (player, GUILD),
                )
                .unwrap();
        }
        Self { database, loans }
    }

    fn record_match(&self) {
        cama_db::open_runtime_connection(self.database.path())
            .unwrap()
            .execute(
                "INSERT INTO matches (match_id, guild_id, team1_players, team2_players)
                 VALUES (?1, ?2, '[]', '[]')",
                (MATCH, GUILD),
            )
            .unwrap();
    }

    fn borrow(&self, player: i64, amount: i64) -> LoanExecution {
        issue_loan(&self.loans, player, GUILD, amount, terms(), NOW).unwrap()
    }

    fn balance(&self, player: i64) -> i64 {
        self.loans
            .get_player_balance(player, GUILD)
            .unwrap()
            .unwrap()
    }
}

#[test]
fn fee_is_a_share_of_the_amount_rounded_toward_zero() {
    let fixture = Fixture::new(&[1]);
    let loan = fixture.borrow(1, 34);
    assert_eq!((loan.fee, loan.total_owed), (6, 40));
}

#[test]
fn unrepresentable_fee_is_refused() {
    let fixture = Fixture::new(&[1]);
    for fee_rate in [f64::NAN, f64::INFINITY, 1e300] {
        let terms = LoanTerms {
            fee_rate,
            ..terms()
        };
        assert!(matches!(
            issue_loan(&fixture.loans, 1, GUILD, 10, terms, NOW),
            Err(LoanRepositoryError::AmountOverflow)
        ));
    }
    assert_eq!(fixture.balance(1), 50);
}

#[test]
fn match_repayment_settles_each_borrower_once() {
    let fixture = Fixture::new(&[1, 2, 3, 4]);
    fixture.borrow(2, 40);
    fixture.borrow(4, 25);
    repay_match_loans(&fixture.loans, &[1, 2, 2, 3, 99], GUILD, MATCH).unwrap();
    assert_eq!(
        [1, 2, 3, 4].map(|player| fixture.balance(player)),
        [50, 42, 50, 75]
    );
    assert_eq!(fixture.loans.get_nonprofit_fund(GUILD).unwrap(), 8);
}

#[test]
fn loan_issued_after_the_match_waits_for_the_next_one() {
    let fixture = Fixture::new(&[1, 2]);
    fixture.borrow(2, 40);
    fixture.record_match();
    fixture.borrow(1, 40);
    repay_match_loans(&fixture.loans, &[1, 2], GUILD, MATCH).unwrap();
    assert_eq!([1, 2].map(|player| fixture.balance(player)), [90, 42]);
    repay_match_loans(&fixture.loans, &[1, 2], GUILD, MATCH + 1).unwrap();
    assert_eq!(fixture.balance(1), 42);
}
