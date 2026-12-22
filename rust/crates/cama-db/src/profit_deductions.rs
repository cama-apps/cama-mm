//! Shared bankruptcy, vanity, and low-priority withholding for profit payouts.
//!
//! Every generated-profit surface withholds the same three shares from the
//! same basis: the bankruptcy penalty scales with the games a player still has
//! to win, the vanity tax and low-priority tax each take a flat share, and the
//! combined withholding never exceeds the profit itself (later shares are
//! trimmed to what the earlier ones left). Repositories call
//! [`withhold_profit_deductions`] inside their own `BEGIN IMMEDIATE`
//! transaction after crediting the gross amount so each withheld share lands
//! as its own ledger row; [`compute_profit_deductions`] and
//! [`debit_profit_deductions`] remain available for callers that must split
//! the two steps.

use std::collections::{BTreeMap, BTreeSet};

use cama_domain::bankruptcy::BankruptcyPenaltyPolicy;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Highest vanity or low-priority share a deployment may configure.
const MAX_TAX_RATE: f64 = 0.5;

#[cfg(any(test, feature = "test-support"))]
static EMPTY_ROSTER: BTreeSet<i64> = BTreeSet::new();

/// Rates and rosters that decide what is withheld from one profit payout.
#[derive(Clone, Copy, Debug)]
pub struct ProfitDeductionPolicy<'a> {
    /// `None` skips the bankruptcy-state lookup entirely.
    pub bankruptcy: Option<BankruptcyPenaltyPolicy>,
    pub vanity_tax_rate: f64,
    pub vanity_taxable_ids: &'a BTreeSet<i64>,
    pub low_priority_tax_rate: f64,
    pub low_priority_taxable_ids: &'a BTreeSet<i64>,
}

#[cfg(any(test, feature = "test-support"))]
impl ProfitDeductionPolicy<'static> {
    /// A policy that withholds nothing.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            bankruptcy: None,
            vanity_tax_rate: 0.0,
            vanity_taxable_ids: &EMPTY_ROSTER,
            low_priority_tax_rate: 0.0,
            low_priority_taxable_ids: &EMPTY_ROSTER,
        }
    }
}

/// [`ProfitDeductionPolicy`] with owned rosters, for services that resolve
/// the rosters once and hold the policy across calls.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OwnedProfitDeductionPolicy {
    pub bankruptcy: Option<BankruptcyPenaltyPolicy>,
    pub vanity_tax_rate: f64,
    pub vanity_taxable_ids: BTreeSet<i64>,
    pub low_priority_tax_rate: f64,
    pub low_priority_taxable_ids: BTreeSet<i64>,
}

impl OwnedProfitDeductionPolicy {
    /// Borrow as the policy the settlement helpers take.
    #[must_use]
    pub const fn as_policy(&self) -> ProfitDeductionPolicy<'_> {
        ProfitDeductionPolicy {
            bankruptcy: self.bankruptcy,
            vanity_tax_rate: self.vanity_tax_rate,
            vanity_taxable_ids: &self.vanity_taxable_ids,
            low_priority_tax_rate: self.low_priority_tax_rate,
            low_priority_taxable_ids: &self.low_priority_taxable_ids,
        }
    }
}

/// The shares withheld from one profit payout.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ProfitDeductions {
    /// The profit basis every share was computed from.
    pub profit: i64,
    pub bankruptcy_penalty: i64,
    pub vanity_tax: i64,
    pub low_priority_tax: i64,
}

impl ProfitDeductions {
    /// Everything withheld together.
    #[must_use]
    pub const fn total(self) -> i64 {
        self.bankruptcy_penalty + self.vanity_tax + self.low_priority_tax
    }

    /// Profit left after every share is withheld.
    #[must_use]
    pub const fn net(self) -> i64 {
        self.profit - self.total()
    }

    /// JSON metadata for ledger rows.
    #[must_use]
    pub fn metadata(self) -> String {
        format!(
            "{{\"profit\":{},\"bankruptcy_penalty\":{},\"vanity_tax\":{},\"low_priority_tax\":{}}}",
            self.profit, self.bankruptcy_penalty, self.vanity_tax, self.low_priority_tax
        )
    }
}

/// Ledger attribution for the withholding rows.
#[derive(Clone, Copy, Debug)]
pub struct DeductionLedgerContext<'a> {
    /// Ledger source of the bankruptcy row, e.g. `duel`. The tax rows use
    /// their fixed `vanity_tax` / `low_priority_tax` sources.
    pub source: &'a str,
    pub related_type: Option<&'a str>,
    pub related_id: Option<i64>,
    /// Reason prefix; the bankruptcy row reads `"<reason> bankruptcy penalty"`.
    pub reason: &'a str,
}

fn clamped_rate(rate: f64, maximum: f64) -> f64 {
    if rate.is_nan() {
        0.0
    } else {
        rate.clamp(0.0, maximum)
    }
}

fn truncated(amount: i64, rate: f64) -> i64 {
    (amount as f64 * rate) as i64
}

/// Read the outstanding penalty games for one player, `0` without a row.
pub fn penalty_games_remaining(
    connection: &Connection,
    guild_id: i64,
    discord_id: i64,
) -> rusqlite::Result<i64> {
    Ok(connection
        .query_row(
            "SELECT COALESCE(penalty_games_remaining,0) FROM bankruptcy_state
             WHERE discord_id=?1 AND guild_id=?2",
            params![discord_id, guild_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0))
}

/// Compute every share withheld from `profit` without touching balances.
///
/// A non-positive profit withholds nothing. The bankruptcy share scales with
/// the player's outstanding penalty games; the vanity and low-priority shares
/// read the same profit basis. Each later share is trimmed to what the earlier
/// ones left, so the three together never exceed the profit.
pub fn compute_profit_deductions(
    connection: &Connection,
    guild_id: i64,
    discord_id: i64,
    profit: i64,
    policy: &ProfitDeductionPolicy<'_>,
) -> rusqlite::Result<ProfitDeductions> {
    if profit <= 0 {
        return Ok(split_profit_deductions(profit, 0.0, 0.0, 0.0));
    }
    Ok(resolve_profit_deduction_rates(connection, guild_id, discord_id, policy)?.split(profit))
}

/// The withholding rates one player's profit is split by, resolved from live
/// state once so a later re-settlement can reuse them for a different profit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfitDeductionRates {
    /// The bankruptcy share's withheld rate for the player's penalty games.
    pub bankruptcy: f64,
    /// Zero when the player is not on the vanity roster.
    pub vanity_tax: f64,
    /// Zero when the player is not on the low-priority roster.
    pub low_priority_tax: f64,
}

impl ProfitDeductionRates {
    /// Split `profit` by these rates; see [`split_profit_deductions`].
    #[must_use]
    pub fn split(self, profit: i64) -> ProfitDeductions {
        split_profit_deductions(
            profit,
            self.bankruptcy,
            self.vanity_tax,
            self.low_priority_tax,
        )
    }
}

/// Resolve the rates [`compute_profit_deductions`] would split a profit by:
/// the bankruptcy share from the player's outstanding penalty games, and each
/// roster's tax rate when the player is on it.
pub fn resolve_profit_deduction_rates(
    connection: &Connection,
    guild_id: i64,
    discord_id: i64,
    policy: &ProfitDeductionPolicy<'_>,
) -> rusqlite::Result<ProfitDeductionRates> {
    let bankruptcy = match policy.bankruptcy {
        Some(bankruptcy) => {
            bankruptcy.withheld_rate(penalty_games_remaining(connection, guild_id, discord_id)?)
        }
        None => 0.0,
    };
    let rate_for = |roster: &BTreeSet<i64>, rate: f64| {
        if roster.contains(&discord_id) {
            rate
        } else {
            0.0
        }
    };
    Ok(ProfitDeductionRates {
        bankruptcy,
        vanity_tax: rate_for(policy.vanity_taxable_ids, policy.vanity_tax_rate),
        low_priority_tax: rate_for(
            policy.low_priority_taxable_ids,
            policy.low_priority_tax_rate,
        ),
    })
}

/// Split `profit` by already-resolved rates: the bankruptcy share's withheld
/// rate and the player's vanity and low-priority rates (zero when untaxed).
///
/// Callers that freeze a player's rates ahead of settlement use this directly;
/// [`compute_profit_deductions`] resolves the rates from live state first.
/// Each later share is trimmed to what the earlier ones left.
#[must_use]
pub fn split_profit_deductions(
    profit: i64,
    bankruptcy_rate: f64,
    vanity_tax_rate: f64,
    low_priority_tax_rate: f64,
) -> ProfitDeductions {
    if profit <= 0 {
        return ProfitDeductions {
            profit: profit.max(0),
            ..ProfitDeductions::default()
        };
    }
    trim_profit_deductions(
        profit,
        truncated(profit, clamped_rate(bankruptcy_rate, 1.0)),
        truncated(profit, clamped_rate(vanity_tax_rate, MAX_TAX_RATE)),
        truncated(profit, clamped_rate(low_priority_tax_rate, MAX_TAX_RATE)),
    )
}

/// Chain already-computed shares of `profit` in withholding order: each share
/// is clamped to zero and trimmed to what the earlier ones left, so together
/// they never exceed the profit.
#[must_use]
pub fn trim_profit_deductions(
    profit: i64,
    bankruptcy_penalty: i64,
    vanity_tax: i64,
    low_priority_tax: i64,
) -> ProfitDeductions {
    let profit = profit.max(0);
    let bankruptcy_penalty = bankruptcy_penalty.clamp(0, profit);
    let vanity_tax = vanity_tax.clamp(0, profit - bankruptcy_penalty);
    let low_priority_tax = low_priority_tax.clamp(0, profit - bankruptcy_penalty - vanity_tax);
    ProfitDeductions {
        profit,
        bankruptcy_penalty,
        vanity_tax,
        low_priority_tax,
    }
}

/// Debit each non-zero share as its own attributed balance movement.
///
/// Returns `false` when the player row is missing so callers can fail their
/// transaction the same way their credit path does.
pub fn debit_profit_deductions(
    connection: &Connection,
    guild_id: i64,
    discord_id: i64,
    deductions: ProfitDeductions,
    ledger: &DeductionLedgerContext<'_>,
) -> rusqlite::Result<bool> {
    let metadata = deductions.metadata();
    let bankruptcy_reason = format!("{} bankruptcy penalty", ledger.reason);
    let rows = [
        (
            deductions.bankruptcy_penalty,
            ledger.source,
            bankruptcy_reason.as_str(),
        ),
        (
            deductions.vanity_tax,
            "vanity_tax",
            "vanity tax on JC profit",
        ),
        (
            deductions.low_priority_tax,
            "low_priority_tax",
            "low priority tax on JC profit",
        ),
    ];
    for (amount, source, reason) in rows {
        if amount <= 0 {
            continue;
        }
        connection.execute("DELETE FROM economy_ledger_context", [])?;
        connection.execute(
            "INSERT INTO economy_ledger_context (
                 id,source,actor_id,related_type,related_id,reason,metadata
             ) VALUES (1,?1,?2,?3,?4,?5,?6)",
            params![
                source,
                discord_id,
                ledger.related_type,
                ledger.related_id.map(|value| value.to_string()),
                reason,
                metadata,
            ],
        )?;
        let changed = connection.execute(
            "UPDATE players
             SET jopacoin_balance=COALESCE(jopacoin_balance,0)-?1,
                 updated_at=CURRENT_TIMESTAMP
             WHERE discord_id=?2 AND guild_id=?3",
            params![amount, discord_id, guild_id],
        );
        let collected = changed.and_then(|count| {
            if count == 1 {
                crate::credit_nonprofit(connection, guild_id, amount)?;
            }
            Ok(count)
        });
        let cleared = connection.execute("DELETE FROM economy_ledger_context", []);
        let changed = collected?;
        cleared?;
        if changed != 1 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Compute and debit every share in one step.
///
/// Skips the balance writes entirely when nothing is withheld. Returns `None`
/// when the player row is missing so callers can fail their transaction the
/// same way their credit path does.
pub fn withhold_profit_deductions(
    connection: &Connection,
    guild_id: i64,
    discord_id: i64,
    profit: i64,
    policy: &ProfitDeductionPolicy<'_>,
    ledger: &DeductionLedgerContext<'_>,
) -> rusqlite::Result<Option<ProfitDeductions>> {
    let deductions = compute_profit_deductions(connection, guild_id, discord_id, profit, policy)?;
    if deductions.total() > 0
        && !debit_profit_deductions(connection, guild_id, discord_id, deductions, ledger)?
    {
        return Ok(None);
    }
    Ok(Some(deductions))
}

/// `app_kv` key holding the rates a match's bet settlement froze per bettor.
#[must_use]
pub fn bet_settlement_rates_key(match_id: i64) -> String {
    format!("bet-settlement-rates:{match_id}")
}

/// Freeze every bettor's withholding rates beside a match's bet settlement.
///
/// A winner-flip correction re-splits the corrected profits by these rates,
/// so the withholding matches what the original settlement would have taken
/// rather than penalty games and rosters at correction time. The first
/// settlement wins, which keeps a retried or re-corrected settlement on the
/// original rates.
pub fn record_bet_settlement_rates(
    connection: &Connection,
    guild_id: i64,
    match_id: i64,
    rates: &BTreeMap<i64, ProfitDeductionRates>,
) -> rusqlite::Result<()> {
    let encoded = serde_json::to_string(
        &rates
            .iter()
            .map(|(discord_id, rates)| (discord_id.to_string(), *rates))
            .collect::<BTreeMap<_, _>>(),
    )
    .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    connection.execute(
        "INSERT INTO app_kv(guild_id,key,value) VALUES (?1,?2,?3)
         ON CONFLICT(guild_id,key) DO NOTHING",
        params![guild_id, bet_settlement_rates_key(match_id), encoded],
    )?;
    Ok(())
}

/// Read the rates [`record_bet_settlement_rates`] froze for one match, or
/// `None` for a settlement that predates them.
pub fn bet_settlement_rates(
    connection: &Connection,
    guild_id: i64,
    match_id: i64,
) -> rusqlite::Result<Option<BTreeMap<i64, ProfitDeductionRates>>> {
    let Some(raw) = connection
        .query_row(
            "SELECT value FROM app_kv WHERE guild_id=?1 AND key=?2",
            params![guild_id, bet_settlement_rates_key(match_id)],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let decoded =
        serde_json::from_str::<BTreeMap<String, ProfitDeductionRates>>(&raw).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
    decoded
        .into_iter()
        .map(|(discord_id, rates)| {
            discord_id
                .parse::<i64>()
                .map(|discord_id| (discord_id, rates))
                .map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })
        })
        .collect::<rusqlite::Result<_>>()
        .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_chains_shares_and_never_exceeds_the_profit() {
        assert_eq!(
            trim_profit_deductions(100, 30, 50, 50),
            ProfitDeductions {
                profit: 100,
                bankruptcy_penalty: 30,
                vanity_tax: 50,
                low_priority_tax: 20,
            }
        );
        assert_eq!(trim_profit_deductions(40, 60, 10, -5).total(), 40);
        assert_eq!(
            trim_profit_deductions(-5, 1, 1, 1),
            ProfitDeductions::default()
        );
    }

    const GUILD: i64 = 77;
    const PLAYER: i64 = 4_001;

    fn database() -> Connection {
        let connection = Connection::open_in_memory().expect("in-memory database");
        connection
            .execute_batch(
                "CREATE TABLE nonprofit_fund (guild_id INTEGER PRIMARY KEY,total_collected INTEGER,updated_at TIMESTAMP);
                 CREATE TABLE players (
                     discord_id INTEGER NOT NULL,
                     guild_id INTEGER NOT NULL,
                     jopacoin_balance INTEGER,
                     updated_at TEXT,
                     PRIMARY KEY (discord_id, guild_id)
                 );
                 CREATE TABLE bankruptcy_state (
                     discord_id INTEGER NOT NULL,
                     guild_id INTEGER NOT NULL,
                     last_bankruptcy_at INTEGER,
                     penalty_games_remaining INTEGER,
                     bankruptcy_count INTEGER,
                     updated_at TEXT,
                     PRIMARY KEY (discord_id, guild_id)
                 );
                 CREATE TABLE economy_ledger_context (
                     id INTEGER PRIMARY KEY CHECK (id = 1),
                     source TEXT,
                     actor_id INTEGER,
                     related_type TEXT,
                     related_id TEXT,
                     reason TEXT,
                     metadata TEXT
                 );
                 CREATE TABLE ledger_log (
                     source TEXT,
                     reason TEXT,
                     delta INTEGER
                 );
                 CREATE TRIGGER log_balance AFTER UPDATE OF jopacoin_balance ON players
                 BEGIN
                     INSERT INTO ledger_log(source,reason,delta)
                     SELECT source,reason,NEW.jopacoin_balance-OLD.jopacoin_balance
                       FROM economy_ledger_context WHERE id=1;
                 END;
                 INSERT INTO players(discord_id,guild_id,jopacoin_balance)
                 VALUES (4001,77,1000);",
            )
            .expect("schema");
        connection
    }

    fn penalty(connection: &Connection, remaining: i64) {
        connection
            .execute(
                "INSERT INTO bankruptcy_state(discord_id,guild_id,penalty_games_remaining,
                     bankruptcy_count) VALUES (?1,?2,?3,1)",
                params![PLAYER, GUILD, remaining],
            )
            .expect("penalty row");
    }

    fn policy<'a>(
        vanity: &'a BTreeSet<i64>,
        low_priority: &'a BTreeSet<i64>,
    ) -> ProfitDeductionPolicy<'a> {
        ProfitDeductionPolicy {
            bankruptcy: Some(BankruptcyPenaltyPolicy {
                rate_per_game: 0.05,
            }),
            vanity_tax_rate: 0.10,
            vanity_taxable_ids: vanity,
            low_priority_tax_rate: 0.25,
            low_priority_taxable_ids: low_priority,
        }
    }

    #[test]
    fn bankruptcy_share_scales_with_games_remaining() {
        let connection = database();
        penalty(&connection, 1);
        let empty = BTreeSet::new();
        // 5% per outstanding game: 1 game withholds 6 of 120, 3 games 18,
        // 6 games 36, and 20 games cap at the whole profit.
        let deductions =
            compute_profit_deductions(&connection, GUILD, PLAYER, 120, &policy(&empty, &empty))
                .expect("compute");
        assert_eq!(deductions.bankruptcy_penalty, 6);
        assert_eq!(deductions.net(), 114);

        for (remaining, expected) in [(3, 18), (6, 36), (20, 120)] {
            connection
                .execute(
                    "UPDATE bankruptcy_state SET penalty_games_remaining=?1",
                    [remaining],
                )
                .expect("extend");
            let deductions =
                compute_profit_deductions(&connection, GUILD, PLAYER, 120, &policy(&empty, &empty))
                    .expect("compute extended");
            assert_eq!(deductions.bankruptcy_penalty, expected, "{remaining} games");
        }
    }

    #[test]
    fn taxes_read_the_same_basis_and_never_exceed_the_profit() {
        let connection = database();
        // 20 games at 5% each withhold the whole profit.
        penalty(&connection, 20);
        let roster = BTreeSet::from([PLAYER]);
        let deductions =
            compute_profit_deductions(&connection, GUILD, PLAYER, 100, &policy(&roster, &roster))
                .expect("compute");
        assert_eq!(
            deductions,
            ProfitDeductions {
                profit: 100,
                bankruptcy_penalty: 100,
                vanity_tax: 0,
                low_priority_tax: 0,
            }
        );
        assert_eq!(deductions.total(), 100);
        assert_eq!(deductions.net(), 0);

        // A partial penalty (19 games, 95%) leaves room for part of the
        // vanity share only.
        connection
            .execute("UPDATE bankruptcy_state SET penalty_games_remaining=19", [])
            .expect("shrink penalty");
        let deductions =
            compute_profit_deductions(&connection, GUILD, PLAYER, 100, &policy(&roster, &roster))
                .expect("compute partial");
        assert_eq!(
            deductions,
            ProfitDeductions {
                profit: 100,
                bankruptcy_penalty: 95,
                vanity_tax: 5,
                low_priority_tax: 0,
            }
        );
    }

    #[test]
    fn withhold_combines_compute_and_debit_and_skips_zero_debits() {
        let connection = database();
        let roster = BTreeSet::from([PLAYER, PLAYER + 1]);
        let ledger = DeductionLedgerContext {
            source: "duel",
            related_type: None,
            related_id: None,
            reason: "duel winnings",
        };
        let untaxed = withhold_profit_deductions(
            &connection,
            GUILD,
            PLAYER,
            100,
            &ProfitDeductionPolicy::none(),
            &ledger,
        )
        .expect("withhold nothing");
        assert_eq!(
            untaxed,
            Some(ProfitDeductions {
                profit: 100,
                ..ProfitDeductions::default()
            })
        );
        let rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM ledger_log", [], |row| row.get(0))
            .expect("row count");
        assert_eq!(rows, 0);

        // Five games at 5% each withhold 25 of the 100 JC profit.
        penalty(&connection, 5);
        let taxed = withhold_profit_deductions(
            &connection,
            GUILD,
            PLAYER,
            100,
            &policy(&roster, &BTreeSet::new()),
            &ledger,
        )
        .expect("withhold");
        assert_eq!(
            taxed,
            Some(ProfitDeductions {
                profit: 100,
                bankruptcy_penalty: 25,
                vanity_tax: 10,
                low_priority_tax: 0,
            })
        );
        let balance: i64 = connection
            .query_row("SELECT jopacoin_balance FROM players", [], |row| row.get(0))
            .expect("balance");
        assert_eq!(balance, 1000 - 35);

        let missing = withhold_profit_deductions(
            &connection,
            GUILD,
            PLAYER + 1,
            100,
            &policy(&roster, &BTreeSet::new()),
            &ledger,
        )
        .expect("withhold missing");
        assert_eq!(missing, None);
    }

    #[test]
    fn untaxed_player_and_non_positive_profit_withhold_nothing() {
        let connection = database();
        let empty = BTreeSet::new();
        let none =
            compute_profit_deductions(&connection, GUILD, PLAYER, 100, &policy(&empty, &empty))
                .expect("compute");
        assert_eq!(
            none,
            ProfitDeductions {
                profit: 100,
                ..ProfitDeductions::default()
            }
        );
        let zero =
            compute_profit_deductions(&connection, GUILD, PLAYER, -5, &policy(&empty, &empty))
                .expect("compute negative");
        assert_eq!(zero, ProfitDeductions::default());
        let skipped = compute_profit_deductions(
            &connection,
            GUILD,
            PLAYER,
            100,
            &ProfitDeductionPolicy::none(),
        )
        .expect("compute none");
        assert_eq!(skipped.total(), 0);
    }

    #[test]
    fn debit_writes_one_attributed_row_per_share() {
        let connection = database();
        // Five games at 5% each withhold 25 of the 100 JC profit.
        penalty(&connection, 5);
        let roster = BTreeSet::from([PLAYER]);
        let deductions =
            compute_profit_deductions(&connection, GUILD, PLAYER, 100, &policy(&roster, &roster))
                .expect("compute");
        assert_eq!(
            deductions,
            ProfitDeductions {
                profit: 100,
                bankruptcy_penalty: 25,
                vanity_tax: 10,
                low_priority_tax: 25
            }
        );
        let applied = debit_profit_deductions(
            &connection,
            GUILD,
            PLAYER,
            deductions,
            &DeductionLedgerContext {
                source: "duel",
                related_type: Some("duel"),
                related_id: Some(9),
                reason: "duel winnings",
            },
        )
        .expect("debit");
        assert!(applied);
        let balance: i64 = connection
            .query_row("SELECT jopacoin_balance FROM players", [], |row| row.get(0))
            .expect("balance");
        assert_eq!(balance, 1000 - 60);
        assert_eq!(
            connection
                .query_row(
                    "SELECT COALESCE(SUM(total_collected),0) FROM nonprofit_fund WHERE guild_id=?1",
                    [GUILD],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            60
        );
        let mut statement = connection
            .prepare("SELECT source,reason,delta FROM ledger_log ORDER BY rowid")
            .expect("prepare");
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows");
        assert_eq!(
            rows,
            vec![
                (
                    "duel".to_owned(),
                    "duel winnings bankruptcy penalty".to_owned(),
                    -25
                ),
                (
                    "vanity_tax".to_owned(),
                    "vanity tax on JC profit".to_owned(),
                    -10
                ),
                (
                    "low_priority_tax".to_owned(),
                    "low priority tax on JC profit".to_owned(),
                    -25
                ),
            ]
        );
        let leftover: i64 = connection
            .query_row("SELECT COUNT(*) FROM economy_ledger_context", [], |row| {
                row.get(0)
            })
            .expect("context count");
        assert_eq!(leftover, 0);
    }

    #[test]
    fn debit_reports_a_missing_player() {
        let connection = database();
        let applied = debit_profit_deductions(
            &connection,
            GUILD,
            PLAYER + 1,
            ProfitDeductions {
                profit: 10,
                bankruptcy_penalty: 1,
                ..ProfitDeductions::default()
            },
            &DeductionLedgerContext {
                source: "duel",
                related_type: None,
                related_id: None,
                reason: "duel winnings",
            },
        )
        .expect("debit");
        assert!(!applied);
    }
}
