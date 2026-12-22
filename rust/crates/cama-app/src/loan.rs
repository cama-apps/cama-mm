//! Loan issuance and the repayment step of match recording.

use std::collections::HashSet;

use cama_db::loan_repository::{LoanExecution, LoanRepository, LoanRepositoryError};

/// The limits that apply to one loan, after any mana modifiers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoanTerms {
    pub cooldown_seconds: i64,
    pub max_amount: i64,
    pub fee_rate: f64,
}

/// Issue a loan. The fee is a share of the amount, rounded toward zero.
pub fn issue_loan(
    loans: &LoanRepository,
    discord_id: i64,
    guild_id: Option<i64>,
    amount: i64,
    terms: LoanTerms,
    now: i64,
) -> Result<LoanExecution, LoanRepositoryError> {
    let fee = amount as f64 * terms.fee_rate;
    if !fee.is_finite() || fee < i64::MIN as f64 || fee > i64::MAX as f64 {
        return Err(LoanRepositoryError::AmountOverflow);
    }
    loans.execute_loan_atomic_at(
        discord_id,
        guild_id,
        amount,
        fee.trunc() as i64,
        terms.cooldown_seconds,
        terms.max_amount,
        now,
    )
}

/// Repay each participant's outstanding loan once, in participant order.
/// Loans issued after the match was recorded wait for the next one. Storage
/// errors surface so recording recovery can resume a partial batch.
pub fn repay_match_loans(
    loans: &LoanRepository,
    participant_ids: &[i64],
    guild_id: Option<i64>,
    match_id: i64,
) -> Result<(), LoanRepositoryError> {
    let borrower_ids = loans.get_outstanding_borrower_ids(participant_ids, guild_id)?;
    let mut attempted_ids = HashSet::new();
    for player_id in participant_ids.iter().copied() {
        if !borrower_ids.contains(&player_id) || !attempted_ids.insert(player_id) {
            continue;
        }
        match loans.execute_repayment_for_match_atomic(player_id, guild_id, match_id) {
            Ok(_) | Err(LoanRepositoryError::NoOutstandingLoan) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "loan/tests.rs"]
mod tests;
