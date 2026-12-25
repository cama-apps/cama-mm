//! Five-player teams and deterministic role assignment.

use std::error::Error;
use std::fmt::{self, Display, Formatter};

use crate::player::Player;

/// The five Dota positions in the canonical permutation order.
pub const ROLES: [&str; 5] = ["1", "2", "3", "4", "5"];

/// Apply the canonical percentage and flat reductions to an off-role value.
///
/// Python's team model clamps the effective value at zero after both
/// reductions.  Keeping this as a pure helper makes the rule available to
/// the shuffler's optimized role metrics as well as the materialized team
/// API.
#[must_use]
pub fn calculate_off_role_value(base_value: f64, multiplier: f64, flat_value_penalty: f64) -> f64 {
    (base_value * multiplier - flat_value_penalty).max(0.0)
}

/// Apply off-role penalties without clamping negative values up to zero.
///
/// Used in jopacoin mode where player values are signed balances: clamping a
/// debtor (`base_value < 0`) up to `0.0` would make them look stronger off-role,
/// and multiplying below zero by a multiplier `< 1.0` would shrink their debt.
#[must_use]
pub fn calculate_signed_off_role_value(
    base_value: f64,
    multiplier: f64,
    flat_value_penalty: f64,
) -> f64 {
    crate::player::apply_role_factor(base_value, multiplier) - flat_value_penalty
}

/// Errors raised while constructing or scoring a team.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TeamError {
    /// Teams must always contain exactly five players.
    IncorrectPlayerCount { actual: usize },
}

impl Display for TeamError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::IncorrectPlayerCount { .. } => {
                formatter.write_str("Team must have exactly 5 players")
            }
        }
    }
}

impl Error for TeamError {}

/// Compute every role permutation that minimizes the number of off-role players.
///
/// `player_roles_key` represents missing preferences as empty vectors. Results
/// use the same lexicographic permutation order as Python's
/// `itertools.permutations`, making the first optimal assignment deterministic.
#[must_use]
pub fn compute_optimal_role_assignments(player_roles_key: &[Vec<String>]) -> Vec<Vec<String>> {
    fn visit_permutations(
        depth: usize,
        used: &mut [bool; 5],
        current: &mut Vec<&'static str>,
        player_roles_key: &[Vec<String>],
        minimum_off_roles: &mut usize,
        optimal_assignments: &mut Vec<Vec<String>>,
    ) {
        if depth == ROLES.len() {
            let off_role_count = player_roles_key
                .iter()
                .zip(current.iter())
                .filter(|(preferred_roles, assigned_role)| {
                    preferred_roles.is_empty()
                        || !preferred_roles
                            .iter()
                            .any(|preferred_role| preferred_role == **assigned_role)
                })
                .count();
            let assignment: Vec<String> = current
                .iter()
                .map(|assigned_role| (*assigned_role).to_owned())
                .collect();

            match off_role_count.cmp(minimum_off_roles) {
                std::cmp::Ordering::Less => {
                    *minimum_off_roles = off_role_count;
                    optimal_assignments.clear();
                    optimal_assignments.push(assignment);
                }
                std::cmp::Ordering::Equal => optimal_assignments.push(assignment),
                std::cmp::Ordering::Greater => {}
            }
            return;
        }

        for (index, role) in ROLES.iter().enumerate() {
            if used[index] {
                continue;
            }
            used[index] = true;
            current.push(role);
            visit_permutations(
                depth + 1,
                used,
                current,
                player_roles_key,
                minimum_off_roles,
                optimal_assignments,
            );
            current.pop();
            used[index] = false;
        }
    }

    let mut optimal_assignments = Vec::new();
    let mut minimum_off_roles = usize::MAX;
    visit_permutations(
        0,
        &mut [false; 5],
        &mut Vec::with_capacity(5),
        player_roles_key,
        &mut minimum_off_roles,
        &mut optimal_assignments,
    );

    if optimal_assignments.is_empty() {
        vec![ROLES.iter().map(|role| (*role).to_owned()).collect()]
    } else {
        optimal_assignments
    }
}

/// A team of exactly five players and, optionally, explicit role assignments.
///
/// When `role_assignments` is `Some`, callers must supply five entries aligned
/// by index with `players`; `Team::new` validates only the player count.
/// In jopacoin mode, player values are signed balances and off-role penalties
/// use [`calculate_signed_off_role_value`] so indebted players are never
/// clamped upward to zero.
#[derive(Clone, Debug, PartialEq)]
pub struct Team {
    pub players: Vec<Player>,
    pub role_assignments: Option<Vec<String>>,
}

impl Team {
    pub const TEAM_SIZE: usize = 5;

    /// Build a team, defensively owning both input vectors.
    ///
    /// An empty assignment vector has the same meaning as Python's false-y
    /// empty list and is normalized to a missing assignment.
    pub fn new(
        players: Vec<Player>,
        role_assignments: Option<Vec<String>>,
    ) -> Result<Self, TeamError> {
        if players.len() != Self::TEAM_SIZE {
            return Err(TeamError::IncorrectPlayerCount {
                actual: players.len(),
            });
        }

        Ok(Self {
            players,
            role_assignments: role_assignments.filter(|roles| !roles.is_empty()),
        })
    }

    /// Populate missing role assignments with the deterministic first optimum.
    pub fn ensure_role_assignments(&mut self) -> &[String] {
        if self.role_assignments.as_ref().is_none_or(Vec::is_empty) {
            self.role_assignments = Some(self.assign_roles_optimally());
        }

        self.role_assignments
            .as_deref()
            .expect("role assignments were populated above")
    }

    /// Return every assignment tied for the minimum off-role count.
    #[must_use]
    pub fn get_all_optimal_role_assignments(&self) -> Vec<Vec<String>> {
        let player_roles_key: Vec<Vec<String>> = self
            .players
            .iter()
            .map(|player| player.preferred_roles.clone().unwrap_or_default())
            .collect();
        compute_optimal_role_assignments(&player_roles_key)
    }

    fn assign_roles_optimally(&self) -> Vec<String> {
        self.get_all_optimal_role_assignments()
            .into_iter()
            .next()
            .unwrap_or_else(|| ROLES.iter().map(|role| (*role).to_owned()).collect())
    }
}

impl Display for Team {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let player_names = self
            .players
            .iter()
            .map(|player| player.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        write!(formatter, "Team: {player_names}")
    }
}

#[cfg(test)]
mod tests {
    use super::{ROLES, Team, TeamError};
    use crate::player::Player;

    /// Role-neutral by construction: an even record in every role yields a
    /// role factor of exactly 1.0, keeping these fixtures focused on the
    /// balance formula instead of the role-performance multiplier.
    fn neutral_role_records()
    -> std::collections::BTreeMap<String, crate::role_performance::RoleRecord> {
        ROLES
            .iter()
            .map(|role| {
                (
                    (*role).to_owned(),
                    crate::role_performance::RoleRecord::new(5, 5),
                )
            })
            .collect()
    }

    fn player(name: &str, mmr: i64, preferred_roles: &[&str]) -> Player {
        Player {
            role_records: neutral_role_records(),
            mmr: Some(mmr),
            preferred_roles: Some(
                preferred_roles
                    .iter()
                    .map(|role| (*role).to_owned())
                    .collect(),
            ),
            ..Player::new(name)
        }
    }

    fn role_strings() -> Vec<String> {
        ROLES.iter().map(|role| (*role).to_owned()).collect()
    }

    #[test]
    fn test_team_creation() {
        let players = (0..5)
            .map(|index| player(&format!("Player{index}"), 1_500, &[]))
            .collect();
        let team = Team::new(players, None).expect("five players form a team");
        assert_eq!(team.players.len(), 5);
    }

    #[test]
    fn test_team_creation_wrong_size() {
        let players = (0..4)
            .map(|index| player(&format!("Player{index}"), 1_500, &[]))
            .collect();
        assert_eq!(
            Team::new(players, None),
            Err(TeamError::IncorrectPlayerCount { actual: 4 })
        );
    }

    #[test]
    fn test_ensure_role_assignments_populates_and_is_idempotent() {
        let players = vec![
            player("P1", 2_000, &["1"]),
            player("P2", 1_800, &["2"]),
            player("P3", 1_600, &["3"]),
            player("P4", 1_400, &["4"]),
            player("P5", 1_200, &["5"]),
        ];
        let mut team = Team::new(players, None).expect("five players form a team");

        assert_eq!(team.ensure_role_assignments(), role_strings());
        team.role_assignments = Some(["5", "4", "3", "2", "1"].map(str::to_owned).to_vec());
        assert_eq!(team.ensure_role_assignments(), ["5", "4", "3", "2", "1"]);
    }

    #[test]
    fn test_role_assignment_optimal() {
        let players = vec![
            player("P1", 2_000, &["1", "2"]),
            player("P2", 1_800, &["2", "3"]),
            player("P3", 1_600, &["3"]),
            player("P4", 1_400, &["4", "5"]),
            player("P5", 1_200, &["5"]),
        ];
        let mut team = Team::new(players, None).expect("five players form a team");
        assert_eq!(team.ensure_role_assignments(), role_strings());

        let every_role = ROLES.as_slice();
        let ambiguous_players = (0..5)
            .map(|index| player(&format!("P{index}"), 1_500, every_role))
            .collect();
        let ambiguous_team = Team::new(ambiguous_players, None).expect("five players form a team");
        let all_optima = ambiguous_team.get_all_optimal_role_assignments();
        assert_eq!(all_optima.len(), 120);
        assert_eq!(all_optima.first(), Some(&role_strings()));
        assert_eq!(
            all_optima.last(),
            Some(&["5", "4", "3", "2", "1"].map(str::to_owned).to_vec())
        );
    }
}
