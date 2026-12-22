//! Pure team-value and role-parity scoring policy.

/// Weight applied to the role-adjusted absolute difference between team values.
pub const ADJUSTED_VALUE_DIFF_WEIGHT: f64 = 5.7;

/// Weight applied to the summed lane-matchup deltas.
pub const ROLE_MATCHUP_DELTA_WEIGHT: f64 = 0.36;

/// Sum the five critical lane matchups from role-ordered effective values.
///
/// Values are ordered by position 1 through 5. Carry is compared against the
/// opposing offlaner in both directions, mid against mid, and position 4
/// against the opposing position 5 in both directions.
#[must_use]
pub fn role_matchup_delta_from_values(team1_values: &[f64], team2_values: &[f64]) -> f64 {
    (team1_values[0] - team2_values[2]).abs()
        + (team2_values[0] - team1_values[2]).abs()
        + (team1_values[1] - team2_values[1]).abs()
        + (team1_values[3] - team2_values[4]).abs()
        + (team2_values[3] - team1_values[4]).abs()
}

#[cfg(test)]
mod tests {
    use super::role_matchup_delta_from_values;

    #[test]
    fn test_role_matchup_delta_sums_the_five_cross_lane_differences() {
        let team1 = [2_000.0, 1_500.0, 1_200.0, 1_100.0, 1_000.0];
        let team2 = [1_000.0, 1_500.0, 1_900.0, 1_050.0, 950.0];
        // Carry 100 + enemy carry 200 + mid 0 + support 150 + enemy support 50.
        assert_eq!(role_matchup_delta_from_values(&team1, &team2), 500.0);
        assert_eq!(role_matchup_delta_from_values(&team2, &team1), 500.0);
        assert_eq!(role_matchup_delta_from_values(&team1, &team1), 1_800.0);
    }
}
