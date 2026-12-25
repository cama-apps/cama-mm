//! Deterministic, side-effect-free team and pool balancing.
//!
//! This is a faithful Rust implementation of the Python `BalancedShuffler`
//! scoring contract.  It deliberately owns no persistence, Discord, or random
//! system state: callers supply player snapshots, constraints, wait metadata,
//! and (when sampling is required) a seed.  Request-local caches are discarded
//! after every public shuffle call.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::sync::{Arc, Mutex, OnceLock};

use crate::player::{OPENSKILL_DISPLAY_SCALE, Player};
use crate::team::{
    ROLES, Team, TeamError, calculate_off_role_value, calculate_signed_off_role_value,
    compute_optimal_role_assignments,
};
use crate::team_balancing::{
    ADJUSTED_VALUE_DIFF_WEIGHT, ROLE_MATCHUP_DELTA_WEIGHT, role_matchup_delta_from_values,
};

/// Low-priority shoppers contribute half-strength penalties as actors.
pub const LOW_PRIORITY_EFFECTIVENESS: f64 = 0.5;
/// Avoids aimed at a low-priority player are twice as effective.
pub const LOW_PRIORITY_AVOID_TARGET_EFFECTIVENESS: f64 = 2.0;
/// Match goodness penalty for every selected low-priority player.
pub const LOW_PRIORITY_GOODNESS_PENALTY: f64 = 990.0;
/// Goodness bonus for grouping low-priority players on one team.
pub const LOW_PRIORITY_TEAM_GROUPING_BONUS: f64 = 100.0;

const MIN_PRESELECTION_POOL_SIZE: usize = 15;

/// Canonical five-position role assignment.
pub type RoleAssignment = [String; 5];

/// Directed request that two players should not be put on the same team.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SoftAvoid {
    pub avoider_discord_id: i64,
    pub avoided_discord_id: i64,
}

/// Directed request that two players should remain on the same team.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PackageDeal {
    pub buyer_discord_id: i64,
    pub partner_discord_id: i64,
}

/// Failures returned by public shuffle operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShufflerError {
    IncorrectPlayerCount { expected: usize, actual: usize },
    TooFewPoolPlayers { minimum: usize, actual: usize },
    NoMatchupEvaluated,
    Team(TeamError),
}

impl Display for ShufflerError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::IncorrectPlayerCount { expected, actual } => {
                write!(formatter, "need exactly {expected} players, got {actual}")
            }
            Self::TooFewPoolPlayers { minimum, actual } => {
                write!(formatter, "need at least {minimum} players, got {actual}")
            }
            Self::NoMatchupEvaluated => formatter.write_str("shuffler produced no matchup"),
            Self::Team(error) => Display::fmt(error, formatter),
        }
    }
}

impl Error for ShufflerError {}

impl From<TeamError> for ShufflerError {
    fn from(value: TeamError) -> Self {
        Self::Team(value)
    }
}

/// Injectable immutable role-assignment cache.
///
/// Production uses a process-wide cache.  Tests can inject a recording or
/// empty provider without changing the optimizer itself.
pub trait RoleAssignmentProvider: Send + Sync {
    fn get(&self, player_roles_key: &[Vec<String>]) -> Arc<Vec<RoleAssignment>>;
}

#[derive(Default)]
struct GlobalRoleAssignmentProvider;

type RoleKey = Vec<Vec<String>>;

/// Most distinct teams' role solutions the process keeps at once.
const ROLE_ASSIGNMENT_CACHE_CAPACITY: usize = 4_096;

/// Bounded cache of optimal role assignments.
///
/// A team's optimum does not depend on its player order or on the order and
/// repetition of each player's preferences, so entries are keyed on the
/// sorted, de-duplicated preference sets and mapped back to the caller's
/// order. When the cache is full it is cleared; entries are pure functions of
/// their key, so eviction never changes a result.
struct RoleAssignmentCache {
    capacity: usize,
    entries: Mutex<HashMap<RoleKey, Arc<Vec<RoleAssignment>>>>,
}

impl RoleAssignmentCache {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, player_roles_key: &[Vec<String>]) -> Arc<Vec<RoleAssignment>> {
        let mut canonical_preferences: Vec<Vec<String>> = player_roles_key
            .iter()
            .map(|preferences| {
                let mut preferences = preferences.clone();
                preferences.sort();
                preferences.dedup();
                preferences
            })
            .collect();
        // Remapping is only defined for a full team; anything else is keyed
        // in the caller's order.
        let mut order: Vec<usize> = (0..canonical_preferences.len()).collect();
        if canonical_preferences.len() == ROLES.len() {
            order.sort_by(|left, right| {
                canonical_preferences[*left].cmp(&canonical_preferences[*right])
            });
            canonical_preferences = order
                .iter()
                .map(|index| std::mem::take(&mut canonical_preferences[*index]))
                .collect();
        }

        let solved = {
            let mut entries = self
                .entries
                .lock()
                .expect("role-assignment cache mutex was poisoned");
            if let Some(solved) = entries.get(&canonical_preferences) {
                Arc::clone(solved)
            } else {
                let solved: Arc<Vec<RoleAssignment>> = Arc::new(
                    compute_optimal_role_assignments(&canonical_preferences)
                        .into_iter()
                        .filter_map(|assignment| assignment.try_into().ok())
                        .collect(),
                );
                if entries.len() >= self.capacity {
                    entries.clear();
                }
                entries.insert(canonical_preferences, Arc::clone(&solved));
                solved
            }
        };
        if order
            .iter()
            .enumerate()
            .all(|(position, index)| position == *index)
        {
            return solved;
        }

        // Back in the caller's order, listed in the same role-lexicographic
        // order the direct permutation search emits.
        let role_rank = |role: &String| ROLES.iter().position(|known| known == role);
        let mut remapped: Vec<RoleAssignment> = solved
            .iter()
            .map(|assignment| {
                let mut original: RoleAssignment = Default::default();
                for (position, role) in assignment.iter().enumerate() {
                    original[order[position]] = role.clone();
                }
                original
            })
            .collect();
        remapped.sort_by_cached_key(|assignment| assignment.each_ref().map(role_rank));
        Arc::new(remapped)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries
            .lock()
            .expect("role-assignment cache mutex was poisoned")
            .len()
    }
}

fn global_role_cache() -> &'static RoleAssignmentCache {
    static CACHE: OnceLock<RoleAssignmentCache> = OnceLock::new();
    CACHE.get_or_init(|| RoleAssignmentCache::with_capacity(ROLE_ASSIGNMENT_CACHE_CAPACITY))
}

impl RoleAssignmentProvider for GlobalRoleAssignmentProvider {
    fn get(&self, player_roles_key: &[Vec<String>]) -> Arc<Vec<RoleAssignment>> {
        global_role_cache().get(player_roles_key)
    }
}

/// Search-work counters that let unit tests pin the optimizations.
#[cfg(test)]
#[derive(Clone, Debug, Default)]
struct ShufflerDiagnostics {
    rd_priority_calls: usize,
    fixed_splits_evaluated: usize,
    pool_matchups_evaluated: usize,
    pool_signatures_built: usize,
    pool_matchups_materialized: usize,
    role_metrics_built: usize,
    player_value_reads: usize,
    team_summaries_built: usize,
    unconstrained_score_calls: usize,
    constrained_score_calls: usize,
    constraint_penalty_calls: usize,
    branch_matchups_evaluated: usize,
    fixed_team1_keys: Vec<Vec<usize>>,
    team_summary_keys: Vec<Vec<usize>>,
}

/// Count search work in unit tests; expands to nothing in other builds.
macro_rules! count {
    ($shuffler:ident.$counter:ident) => {
        #[cfg(test)]
        {
            $shuffler.record(|diagnostics| diagnostics.$counter += 1);
        }
    };
}

/// Avoid/deal/low-priority constraints for one shuffle.
#[derive(Clone, Copy, Debug, Default)]
pub struct ShuffleConstraints<'a> {
    pub avoids: Option<&'a [SoftAvoid]>,
    pub deals: Option<&'a [PackageDeal]>,
    pub low_priority_ids: Option<&'a HashSet<i64>>,
}

/// Pool-wide inputs whose values do not belong in the shuffler configuration.
#[derive(Clone, Copy, Debug)]
pub struct PoolOptions<'a> {
    /// Keyed by Discord ID; players without an ID have no exclusion history.
    pub exclusion_counts: Option<&'a HashMap<i64, f64>>,
    /// Discord IDs of the previous match's participants.
    pub recent_match_ids: Option<&'a HashSet<i64>>,
    pub constraints: ShuffleConstraints<'a>,
    pub lobby_wait_minutes: Option<&'a HashMap<i64, i64>>,
    /// Deterministic seed used only when a pool is too large to enumerate.
    pub sampling_seed: u64,
}

impl Default for PoolOptions<'_> {
    fn default() -> Self {
        Self {
            exclusion_counts: None,
            recent_match_ids: None,
            constraints: ShuffleConstraints::default(),
            lobby_wait_minutes: None,
            sampling_seed: 0xCA4A_5A11,
        }
    }
}

/// Search controls retained for differential and pruning tests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BranchSearchOptions {
    pub use_split_role_bound: bool,
    /// Replaces the greedy numeric upper bound while retaining its valid teams.
    pub initial_upper_bound: Option<f64>,
}

impl Default for BranchSearchOptions {
    fn default() -> Self {
        Self {
            use_split_role_bound: true,
            initial_upper_bound: None,
        }
    }
}

/// Canonical, order-independent pool result signature.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PoolSignature(pub Vec<String>, pub Vec<String>, pub Vec<String>);

/// One materialized split inside a pool selection.
#[derive(Clone, Debug, PartialEq)]
pub struct PoolMatchup {
    pub team1: Team,
    pub team2: Team,
    pub total_score: f64,
    pub value_diff: f64,
    pub total_off_roles: usize,
    pub team1_value: f64,
    pub team2_value: f64,
}

/// A successful pool shuffle.
#[derive(Clone, Debug, PartialEq)]
pub struct PoolResult {
    pub team1: Team,
    pub team2: Team,
    pub excluded: Vec<Player>,
    /// The objective the optimizer minimized for this exact selection and
    /// split (the goodness score; lower is better).
    pub score: f64,
    /// Each team's role-adjusted value as the optimizer compared it.
    pub team1_value: f64,
    pub team2_value: f64,
}

/// A greedy upper-bound result used by the 14-player search.
#[derive(Clone, Debug, PartialEq)]
pub struct GreedyResult {
    pub team1: Team,
    pub team2: Team,
    pub excluded: Vec<Player>,
    pub score: f64,
}

/// Balanced team-selection and role-assignment policy.
pub struct BalancedShuffler {
    pub use_glicko: bool,
    pub use_openskill: bool,
    pub use_jopacoin: bool,
    pub off_role_multiplier: f64,
    pub off_role_flat_value_penalty: f64,
    pub off_role_flat_penalty: f64,
    pub role_matchup_delta_weight: f64,
    pub exclusion_penalty_weight: f64,
    pub rd_priority_weight: f64,
    pub recent_match_penalty_weight: f64,
    pub soft_avoid_penalty: f64,
    pub package_deal_penalty: f64,
    pub package_deal_split_penalty: f64,
    pub rating_spread_multiplier: f64,
    role_assignment_provider: Arc<dyn RoleAssignmentProvider>,
    #[cfg(test)]
    diagnostics: Mutex<ShufflerDiagnostics>,
    /// Uniformly selects among equally-scored ten-player matchups, mirroring
    /// Python's `random.choice(best_matchups)`. Injectable so tests stay
    /// deterministic; the default draws real entropy.
    tie_breaker: Arc<dyn Fn(usize) -> usize + Send + Sync>,
}

impl Default for BalancedShuffler {
    fn default() -> Self {
        Self {
            use_glicko: true,
            use_openskill: false,
            use_jopacoin: false,
            off_role_multiplier: 0.98,
            off_role_flat_value_penalty: 65.0,
            off_role_flat_penalty: 890.0,
            role_matchup_delta_weight: ROLE_MATCHUP_DELTA_WEIGHT,
            exclusion_penalty_weight: 72.0,
            rd_priority_weight: 0.22,
            recent_match_penalty_weight: 370.0,
            soft_avoid_penalty: 180.0,
            package_deal_penalty: 120.0,
            package_deal_split_penalty: 120.0,
            rating_spread_multiplier: 0.22,
            role_assignment_provider: Arc::new(GlobalRoleAssignmentProvider),
            #[cfg(test)]
            diagnostics: Mutex::default(),
            tie_breaker: Arc::new(|count| {
                if count <= 1 {
                    0
                } else {
                    fastrand::usize(..count)
                }
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct RoleAssignmentMetrics {
    role_assignments: Arc<RoleAssignment>,
    team_value: f64,
    off_role_count: usize,
    role_values: [f64; 5],
}

#[derive(Clone, Debug)]
struct TeamRoleMetricsSummary {
    metrics: Arc<Vec<RoleAssignmentMetrics>>,
    min_team_value: f64,
    max_team_value: f64,
    min_off_role_count: usize,
    team_values_are_finite: bool,
}

/// One scored team's identity: its five players' addresses, in order.
type TeamKey = [usize; 5];

#[derive(Default)]
struct ScoringContext {
    player_values: HashMap<usize, f64>,
    team_metrics: HashMap<(TeamKey, usize), Arc<Vec<RoleAssignmentMetrics>>>,
    team_summaries: HashMap<(TeamKey, usize), TeamRoleMetricsSummary>,
}

struct ScoredRoles {
    score: f64,
    pair: Option<[RoleAssignmentMetrics; 2]>,
}

struct ScoredTeams {
    team1: Team,
    team2: Team,
    score: f64,
    team1_metrics: RoleAssignmentMetrics,
    team2_metrics: RoleAssignmentMetrics,
}

#[derive(Clone, Copy)]
struct RoleScorePolicy {
    rd_priority: Option<f64>,
    value_diff_weight: f64,
}

struct RosterPenalties {
    combo: f64,
    recent: f64,
    grouping_lower_bound: f64,
}

struct PoolSelection<'a> {
    selected_indices: Vec<usize>,
    selected_players: Vec<&'a Player>,
    excluded_players: Vec<&'a Player>,
    excluded_names: Vec<String>,
    recent_penalty: f64,
    combo_penalty: f64,
    rd_priority: f64,
    preselection_score: f64,
}

impl BalancedShuffler {
    #[cfg(test)]
    fn record(&self, update: impl FnOnce(&mut ShufflerDiagnostics)) {
        update(&mut self.diagnostics.lock().expect("diagnostics mutex"));
    }

    fn cached_role_assignments(&self, players: &[&Player]) -> Arc<Vec<RoleAssignment>> {
        let key: Vec<Vec<String>> = players
            .iter()
            .map(|player| player.preferred_roles.clone().unwrap_or_default())
            .collect();
        self.role_assignment_provider.get(&key)
    }

    /// `(max - min) * rating_spread_multiplier`, or zero for fewer than two values.
    #[must_use]
    pub fn calculate_rating_spread_penalty(&self, player_values: &[f64]) -> f64 {
        if player_values.len() < 2 {
            return 0.0;
        }
        let minimum = player_values.iter().copied().fold(f64::INFINITY, f64::min);
        let maximum = player_values
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        (maximum - minimum) * self.rating_spread_multiplier
    }

    /// Thirty-two percent of the selected players' total active rating.
    #[must_use]
    pub fn calculate_lobby_rating_bonus(player_values: &[f64]) -> f64 {
        player_values.iter().sum::<f64>() * 0.32
    }

    /// Bonus of 1.4 points per whole minute waited by selected players with Discord IDs.
    #[must_use]
    pub fn calculate_lobby_wait_bonus(
        players: &[&Player],
        lobby_wait_minutes: Option<&HashMap<i64, i64>>,
    ) -> f64 {
        let Some(wait_minutes) = lobby_wait_minutes else {
            return 0.0;
        };
        players
            .iter()
            .filter_map(|player| player.discord_id)
            .map(|discord_id| wait_minutes.get(&discord_id).copied().unwrap_or_default())
            .sum::<i64>() as f64
            * 1.4
    }

    /// Active rating system uncertainty bonus.
    #[must_use]
    pub fn calculate_rd_priority(&self, players: &[&Player]) -> f64 {
        count!(self.rd_priority_calls);
        if self.rd_priority_weight <= 0.0 {
            return 0.0;
        }
        let total = if self.use_openskill {
            players
                .iter()
                .map(|player| player.os_sigma.unwrap_or_default() * OPENSKILL_DISPLAY_SCALE)
                .sum::<f64>()
        } else {
            players
                .iter()
                .map(|player| player.glicko_rd.unwrap_or_default())
                .sum::<f64>()
        };
        total * self.rd_priority_weight
    }

    /// Add directed avoid penalties for pairs placed together.
    #[must_use]
    pub fn calculate_soft_avoid_penalty(
        &self,
        team1_ids: &HashSet<i64>,
        team2_ids: &HashSet<i64>,
        avoids: Option<&[SoftAvoid]>,
        low_priority_ids: Option<&HashSet<i64>>,
    ) -> f64 {
        count!(self.constraint_penalty_calls);
        avoids.map_or(0.0, |items| {
            items
                .iter()
                .filter_map(|avoid| {
                    let together = (team1_ids.contains(&avoid.avoider_discord_id)
                        && team1_ids.contains(&avoid.avoided_discord_id))
                        || (team2_ids.contains(&avoid.avoider_discord_id)
                            && team2_ids.contains(&avoid.avoided_discord_id));
                    if !together {
                        return None;
                    }
                    let mut effectiveness = if low_priority_ids
                        .is_some_and(|ids| ids.contains(&avoid.avoider_discord_id))
                    {
                        LOW_PRIORITY_EFFECTIVENESS
                    } else {
                        1.0
                    };
                    if low_priority_ids.is_some_and(|ids| ids.contains(&avoid.avoided_discord_id)) {
                        effectiveness *= LOW_PRIORITY_AVOID_TARGET_EFFECTIVENESS;
                    }
                    Some(self.soft_avoid_penalty * effectiveness)
                })
                .sum()
        })
    }

    /// Add directed package-deal penalties for pairs placed apart.
    #[must_use]
    pub fn calculate_package_deal_penalty(
        &self,
        team1_ids: &HashSet<i64>,
        team2_ids: &HashSet<i64>,
        deals: Option<&[PackageDeal]>,
        low_priority_ids: Option<&HashSet<i64>>,
    ) -> f64 {
        count!(self.constraint_penalty_calls);
        deals.map_or(0.0, |items| {
            items
                .iter()
                .filter_map(|deal| {
                    let opposite = (team1_ids.contains(&deal.buyer_discord_id)
                        && team2_ids.contains(&deal.partner_discord_id))
                        || (team2_ids.contains(&deal.buyer_discord_id)
                            && team1_ids.contains(&deal.partner_discord_id));
                    if !opposite {
                        return None;
                    }
                    let effectiveness = if low_priority_ids
                        .is_some_and(|ids| ids.contains(&deal.buyer_discord_id))
                    {
                        LOW_PRIORITY_EFFECTIVENESS
                    } else {
                        1.0
                    };
                    Some(self.package_deal_penalty * effectiveness)
                })
                .sum()
        })
    }

    /// Penalize package-deal pairs split between selected and excluded players.
    #[must_use]
    pub fn calculate_package_deal_split_penalty(
        &self,
        selected_ids: &HashSet<i64>,
        excluded_ids: &HashSet<i64>,
        deals: Option<&[PackageDeal]>,
        low_priority_ids: Option<&HashSet<i64>>,
    ) -> f64 {
        deals.map_or(0.0, |items| {
            items
                .iter()
                .filter_map(|deal| {
                    let split = (selected_ids.contains(&deal.buyer_discord_id)
                        && excluded_ids.contains(&deal.partner_discord_id))
                        || (excluded_ids.contains(&deal.buyer_discord_id)
                            && selected_ids.contains(&deal.partner_discord_id));
                    if !split {
                        return None;
                    }
                    let effectiveness = if low_priority_ids
                        .is_some_and(|ids| ids.contains(&deal.buyer_discord_id))
                    {
                        LOW_PRIORITY_EFFECTIVENESS
                    } else {
                        1.0
                    };
                    Some(self.package_deal_split_penalty * effectiveness)
                })
                .sum()
        })
    }

    /// Penalize each selected low-priority Discord ID by
    /// [`LOW_PRIORITY_GOODNESS_PENALTY`].
    #[must_use]
    pub fn calculate_low_priority_penalty(
        selected_ids: &HashSet<i64>,
        low_priority_ids: Option<&HashSet<i64>>,
    ) -> f64 {
        low_priority_ids.map_or(0.0, |ids| {
            selected_ids.intersection(ids).count() as f64 * LOW_PRIORITY_GOODNESS_PENALTY
        })
    }

    /// Reward placing active low-priority players together, applying the
    /// grouping adjustment once per matchup rather than once per player.
    #[must_use]
    pub fn calculate_low_priority_team_adjustment(
        team1_ids: &HashSet<i64>,
        team2_ids: &HashSet<i64>,
        low_priority_ids: Option<&HashSet<i64>>,
    ) -> f64 {
        let Some(low_priority_ids) = low_priority_ids else {
            return 0.0;
        };
        Self::low_priority_team_adjustment_from_counts(
            team1_ids.intersection(low_priority_ids).count(),
            team2_ids.intersection(low_priority_ids).count(),
        )
    }

    #[must_use]
    fn low_priority_team_adjustment_from_counts(team1_count: usize, team2_count: usize) -> f64 {
        let largest_group = team1_count.max(team2_count);
        -(largest_group.saturating_sub(1) as f64) * LOW_PRIORITY_TEAM_GROUPING_BONUS
    }

    #[must_use]
    fn low_priority_team_adjustment_lower_bound(
        selected_ids: &HashSet<i64>,
        low_priority_ids: Option<&HashSet<i64>>,
    ) -> f64 {
        let Some(low_priority_ids) = low_priority_ids else {
            return 0.0;
        };
        let largest_possible_group =
            Team::TEAM_SIZE.min(selected_ids.intersection(low_priority_ids).count());
        Self::low_priority_team_adjustment_from_counts(largest_possible_group, 0)
    }

    fn player_value(&self, player: &Player, context: &mut ScoringContext) -> f64 {
        let key = player_key(player);
        if let Some(value) = context.player_values.get(&key) {
            return *value;
        }
        count!(self.player_value_reads);
        let value = player.get_value(self.use_glicko, self.use_openskill, self.use_jopacoin);
        context.player_values.insert(key, value);
        value
    }

    fn role_assignment_metrics(
        &self,
        players: &[&Player],
        roles: &RoleAssignment,
        values: &[f64],
    ) -> RoleAssignmentMetrics {
        count!(self.role_metrics_built);
        let mut team_value = 0.0;
        let mut off_role_count = 0;
        let mut role_values = [0.0; 5];
        for ((player, assigned_role), base_value) in
            players.iter().zip(roles).zip(values.iter().copied())
        {
            let on_role = player
                .preferred_roles
                .as_ref()
                .is_some_and(|preferred| preferred.contains(assigned_role));
            // Unclamped: jopacoin balances go negative and must stay ordered.
            let base_value =
                crate::player::apply_role_factor(base_value, player.role_factor_for(assigned_role));
            let effective_value = if on_role {
                base_value
            } else {
                off_role_count += 1;
                if self.use_jopacoin {
                    calculate_signed_off_role_value(
                        base_value,
                        self.off_role_multiplier,
                        self.off_role_flat_value_penalty,
                    )
                } else {
                    calculate_off_role_value(
                        base_value,
                        self.off_role_multiplier,
                        self.off_role_flat_value_penalty,
                    )
                }
            };
            team_value += effective_value;
            if let Ok(index) = assigned_role.parse::<usize>()
                && (1..=5).contains(&index)
            {
                role_values[index - 1] = effective_value;
            }
        }
        RoleAssignmentMetrics {
            role_assignments: Arc::new(roles.clone()),
            team_value,
            off_role_count,
            role_values,
        }
    }

    fn team_role_metrics(
        &self,
        players: &[&Player],
        max_assignments: usize,
        context: &mut ScoringContext,
    ) -> Arc<Vec<RoleAssignmentMetrics>> {
        let key = team_key(players);
        if let Some(key) = key
            && let Some(metrics) = context.team_metrics.get(&(key, max_assignments))
        {
            return Arc::clone(metrics);
        }

        let assignments = self.cached_role_assignments(players);
        let values: Vec<f64> = players
            .iter()
            .map(|player| self.player_value(player, context))
            .collect();
        let metrics = Arc::new(
            assignments
                .iter()
                .take(max_assignments)
                .map(|roles| self.role_assignment_metrics(players, roles, &values))
                .collect::<Vec<_>>(),
        );
        if let Some(key) = key {
            context
                .team_metrics
                .insert((key, max_assignments), Arc::clone(&metrics));
        }
        metrics
    }

    fn team_role_metrics_summary(
        &self,
        players: &[&Player],
        max_assignments: usize,
        context: &mut ScoringContext,
    ) -> TeamRoleMetricsSummary {
        let key = team_key(players);
        if let Some(key) = key
            && let Some(summary) = context.team_summaries.get(&(key, max_assignments))
        {
            return summary.clone();
        }

        count!(self.team_summaries_built);
        #[cfg(test)]
        self.record(|diagnostics| diagnostics.team_summary_keys.push(player_keys(players)));
        let metrics = self.team_role_metrics(players, max_assignments, context);
        let finite =
            !metrics.is_empty() && metrics.iter().all(|metric| metric.team_value.is_finite());
        let summary = if finite {
            TeamRoleMetricsSummary {
                min_team_value: metrics
                    .iter()
                    .map(|metric| metric.team_value)
                    .fold(f64::INFINITY, f64::min),
                max_team_value: metrics
                    .iter()
                    .map(|metric| metric.team_value)
                    .fold(f64::NEG_INFINITY, f64::max),
                min_off_role_count: metrics
                    .iter()
                    .map(|metric| metric.off_role_count)
                    .min()
                    .unwrap_or_default(),
                metrics,
                team_values_are_finite: true,
            }
        } else {
            TeamRoleMetricsSummary {
                metrics,
                min_team_value: 0.0,
                max_team_value: 0.0,
                min_off_role_count: 0,
                team_values_are_finite: false,
            }
        };
        if let Some(key) = key {
            context
                .team_summaries
                .insert((key, max_assignments), summary.clone());
        }
        summary
    }

    /// Both teams' role-adjusted values under their assigned roles.
    fn team_values(&self, team1: &Team, team2: &Team, context: &mut ScoringContext) -> (f64, f64) {
        let value = |team: &Team, context: &mut ScoringContext| {
            let players = team.players.iter().collect::<Vec<_>>();
            self.assigned_metrics(&players, &team_role_array(team), context)
                .team_value
        };
        (value(team1, context), value(team2, context))
    }

    fn assigned_metrics(
        &self,
        players: &[&Player],
        roles: &RoleAssignment,
        context: &mut ScoringContext,
    ) -> RoleAssignmentMetrics {
        let values: Vec<f64> = players
            .iter()
            .map(|player| self.player_value(player, context))
            .collect();
        self.role_assignment_metrics(players, roles, &values)
    }

    fn score_unconstrained_metrics(
        &self,
        team1_metrics: &[RoleAssignmentMetrics],
        team2_metrics: &[RoleAssignmentMetrics],
        rd_priority: f64,
        value_diff_weight: f64,
    ) -> ScoredRoles {
        count!(self.unconstrained_score_calls);
        self.best_role_pair(
            team1_metrics,
            team2_metrics,
            rd_priority,
            value_diff_weight,
            |score| score,
        )
    }

    fn best_role_pair(
        &self,
        team1_metrics: &[RoleAssignmentMetrics],
        team2_metrics: &[RoleAssignmentMetrics],
        rd_priority: f64,
        value_diff_weight: f64,
        adjust: impl Fn(f64) -> f64,
    ) -> ScoredRoles {
        let mut best_pair = None;
        let mut best_score = f64::INFINITY;
        for metric1 in team1_metrics {
            for metric2 in team2_metrics {
                let value_diff = (metric1.team_value - metric2.team_value).abs();
                let off_role_penalty = (metric1.off_role_count + metric2.off_role_count) as f64
                    * self.off_role_flat_penalty;
                let matchup =
                    role_matchup_delta_from_values(&metric1.role_values, &metric2.role_values);
                let score = adjust(
                    value_diff * value_diff_weight
                        + off_role_penalty
                        + matchup * self.role_matchup_delta_weight
                        - rd_priority,
                );
                if score < best_score {
                    best_score = score;
                    best_pair = Some((metric1, metric2));
                }
            }
        }
        ScoredRoles {
            score: best_score,
            pair: best_pair.map(|(first, second)| [first.clone(), second.clone()]),
        }
    }

    fn score_role_refs(
        &self,
        team1_players: &[&Player],
        team2_players: &[&Player],
        max_assignments: usize,
        constraints: ShuffleConstraints<'_>,
        context: &mut ScoringContext,
        policy: RoleScorePolicy,
    ) -> ScoredRoles {
        let rd_priority = policy.rd_priority.unwrap_or_else(|| {
            let mut selected = team1_players.to_vec();
            selected.extend_from_slice(team2_players);
            self.calculate_rd_priority(&selected)
        });
        let team1_metrics = self.team_role_metrics(team1_players, max_assignments, context);
        let team2_metrics = self.team_role_metrics(team2_players, max_assignments, context);
        let constrained = constraints.avoids.is_some_and(|items| !items.is_empty())
            || constraints.deals.is_some_and(|items| !items.is_empty());
        let (team1_ids, team2_ids) = if constrained
            || constraints
                .low_priority_ids
                .is_some_and(|ids| !ids.is_empty())
        {
            (discord_ids(team1_players), discord_ids(team2_players))
        } else {
            (HashSet::new(), HashSet::new())
        };
        let low_priority_team_adjustment = Self::calculate_low_priority_team_adjustment(
            &team1_ids,
            &team2_ids,
            constraints.low_priority_ids,
        );
        if !constrained {
            let mut best = self.score_unconstrained_metrics(
                &team1_metrics,
                &team2_metrics,
                rd_priority,
                policy.value_diff_weight,
            );
            best.score += low_priority_team_adjustment;
            return best;
        }

        count!(self.constrained_score_calls);
        let avoid_penalty = self.calculate_soft_avoid_penalty(
            &team1_ids,
            &team2_ids,
            constraints.avoids,
            constraints.low_priority_ids,
        );
        let deal_penalty = self.calculate_package_deal_penalty(
            &team1_ids,
            &team2_ids,
            constraints.deals,
            constraints.low_priority_ids,
        );
        count!(self.constraint_penalty_calls);

        self.best_role_pair(
            &team1_metrics,
            &team2_metrics,
            rd_priority,
            policy.value_diff_weight,
            |score| score + avoid_penalty + deal_penalty + low_priority_team_adjustment,
        )
    }

    fn optimize_refs(
        &self,
        team1_players: &[&Player],
        team2_players: &[&Player],
        max_assignments: usize,
        constraints: ShuffleConstraints<'_>,
        context: &mut ScoringContext,
        rd_priority: Option<f64>,
    ) -> Result<ScoredTeams, ShufflerError> {
        let best = self.score_role_refs(
            team1_players,
            team2_players,
            max_assignments,
            constraints,
            context,
            RoleScorePolicy {
                rd_priority,
                value_diff_weight: ADJUSTED_VALUE_DIFF_WEIGHT,
            },
        );
        self.materialize_scored_roles(team1_players, team2_players, best, context)
    }

    fn materialize_scored_roles(
        &self,
        team1_players: &[&Player],
        team2_players: &[&Player],
        best: ScoredRoles,
        context: &mut ScoringContext,
    ) -> Result<ScoredTeams, ShufflerError> {
        let mut materialize = |players: &[&Player], metric: Option<RoleAssignmentMetrics>| {
            let roles = metric.as_ref().map(|m| role_strings(&m.role_assignments));
            let mut team = Team::new(players.iter().map(|p| (*p).clone()).collect(), roles)?;
            let metric = metric.unwrap_or_else(|| {
                team.ensure_role_assignments();
                self.assigned_metrics(players, &team_role_array(&team), context)
            });
            Ok::<_, TeamError>((team, metric))
        };
        let (first, second) = best.pair.map(|[a, b]| (a, b)).unzip();
        let (team1, team1_metrics) = materialize(team1_players, first)?;
        let (team2, team2_metrics) = materialize(team2_players, second)?;
        Ok(ScoredTeams {
            team1,
            team2,
            score: best.score,
            team1_metrics,
            team2_metrics,
        })
    }

    fn shuffle_with_constraints_scored(
        &self,
        players: &[Player],
        constraints: ShuffleConstraints<'_>,
    ) -> Result<ScoredTeams, ShufflerError> {
        if players.len() != 10 {
            return Err(ShufflerError::IncorrectPlayerCount {
                expected: 10,
                actual: players.len(),
            });
        }
        if players.iter().any(|player| {
            player
                .get_value(self.use_glicko, self.use_openskill, self.use_jopacoin)
                .is_nan()
        }) {
            return Err(ShufflerError::NoMatchupEvaluated);
        }
        let refs: Vec<&Player> = players.iter().collect();
        let splits = unique_team_splits();
        let mut context = ScoringContext::default();
        let rd_priority = self.calculate_rd_priority(&refs);
        // Python collects every matchup tied at the best score and picks one
        // with `random.choice`, so equally-balanced pools do not produce the
        // same teams on every shuffle. Mirror that instead of keeping the
        // first minimal split.
        let mut best_matchups = Vec::new();
        let mut best_score = f64::INFINITY;
        for &(team1_indices, team2_indices) in splits {
            let team1_refs = pick_refs(&refs, &team1_indices);
            let team2_refs = pick_refs(&refs, &team2_indices);
            count!(self.fixed_splits_evaluated);
            #[cfg(test)]
            self.record(|diagnostics| diagnostics.fixed_team1_keys.push(player_keys(&team1_refs)));
            let scored = self.score_role_refs(
                &team1_refs,
                &team2_refs,
                20,
                constraints,
                &mut context,
                RoleScorePolicy {
                    rd_priority: Some(rd_priority),
                    value_diff_weight: ADJUSTED_VALUE_DIFF_WEIGHT,
                },
            );
            if scored.score < best_score {
                best_score = scored.score;
                best_matchups.clear();
            }
            if scored.score == best_score {
                best_matchups.push((team1_indices, team2_indices, scored));
            }
        }
        if best_matchups.is_empty() {
            return Err(ShufflerError::NoMatchupEvaluated);
        }
        let chosen = (self.tie_breaker)(best_matchups.len()).min(best_matchups.len() - 1);
        let (first, second, best) = best_matchups.swap_remove(chosen);
        self.materialize_scored_roles(
            &pick_refs(&refs, &first),
            &pick_refs(&refs, &second),
            best,
            &mut context,
        )
    }

    fn greedy_refs(
        &self,
        players: &[&Player],
        options: PoolOptions<'_>,
        context: &mut ScoringContext,
    ) -> Result<GreedyResult, ShufflerError> {
        let exclusion_counts = options.exclusion_counts;
        let recent_ids = options.recent_match_ids;
        let mut sorted = players.to_vec();
        sorted.sort_by(|left, right| {
            self.player_value(right, context)
                .total_cmp(&self.player_value(left, context))
        });

        let excluded_count = players.len().saturating_sub(10);
        let (selected, excluded) = if excluded_count > 0 {
            let mut order = sorted.clone();
            order.sort_by(|left, right| {
                let effective = |player: &&Player| {
                    let base = exclusion_count(exclusion_counts, player);
                    if is_recent(recent_ids, player) && self.exclusion_penalty_weight != 0.0 {
                        base - self.recent_match_penalty_weight / self.exclusion_penalty_weight
                    } else {
                        base
                    }
                };
                effective(left).total_cmp(&effective(right)).then_with(|| {
                    self.player_value(left, context)
                        .total_cmp(&self.player_value(right, context))
                })
            });
            let excluded = order[..excluded_count].to_vec();
            let excluded_keys: HashSet<usize> =
                excluded.iter().map(|player| player_key(player)).collect();
            let selected = sorted
                .into_iter()
                .filter(|player| !excluded_keys.contains(&player_key(player)))
                .collect();
            (selected, excluded)
        } else {
            (sorted, Vec::new())
        };

        let mut team1 = Vec::with_capacity(5);
        let mut team2 = Vec::with_capacity(5);
        for (index, player) in selected.iter().copied().enumerate() {
            let round = index / 2;
            let goes_team1 = if round % 2 == 0 {
                index % 2 == 0
            } else {
                index % 2 == 1
            };
            if goes_team1 {
                team1.push(player);
            } else {
                team2.push(player);
            }
        }
        let rd_priority = self.calculate_rd_priority(&selected);
        let scored = self.optimize_refs(
            &team1,
            &team2,
            3,
            options.constraints,
            context,
            Some(rd_priority),
        )?;

        let values: Vec<f64> = selected
            .iter()
            .map(|player| self.player_value(player, context))
            .collect();
        let penalties = self.roster_penalties(&selected, &excluded, &values, options);
        let score = scored.score + penalties.recent + penalties.combo;
        Ok(GreedyResult {
            team1: scored.team1,
            team2: scored.team2,
            excluded: excluded.into_iter().cloned().collect(),
            score,
        })
    }

    /// Shuffle a pool.  Pools of 14 use branch-and-bound; larger pools use a
    /// deterministic bounded sample and 24-roster preselection.
    pub fn shuffle_from_pool(
        &self,
        players: &[Player],
        options: PoolOptions<'_>,
    ) -> Result<PoolResult, ShufflerError> {
        if players.len() < 10 {
            return Err(ShufflerError::TooFewPoolPlayers {
                minimum: 10,
                actual: players.len(),
            });
        }
        if players.len() == 10 {
            let scored = self.shuffle_with_constraints_scored(players, options.constraints)?;
            // The split search leaves out the selection-level terms, which are
            // constant for a fixed ten; add them so every pool size reports the
            // same objective.
            let refs: Vec<&Player> = players.iter().collect();
            let selection = self.build_pool_selection(
                &refs,
                (0..10).collect(),
                options,
                &mut ScoringContext::default(),
            );
            return Ok(PoolResult {
                score: scored.score + selection.combo_penalty + selection.recent_penalty,
                team1_value: scored.team1_metrics.team_value,
                team2_value: scored.team2_metrics.team_value,
                team1: scored.team1,
                team2: scored.team2,
                excluded: Vec::new(),
            });
        }
        if players.len() == 14 {
            return self.shuffle_branch_bound(players, options, BranchSearchOptions::default());
        }

        let refs: Vec<&Player> = players.iter().collect();
        let mut context = ScoringContext::default();
        let selected_sources = if players.len() >= 15 || binomial(players.len(), 10) > 2_500 {
            sample_combinations(players.len(), 10, 2_500, options.sampling_seed)
        } else {
            combinations(players.len(), 10)
        };

        let mut selections = Vec::with_capacity(selected_sources.len());
        for selected_indices in selected_sources {
            selections.push(self.build_pool_selection(
                &refs,
                selected_indices,
                options,
                &mut context,
            ));
        }
        if players.len() >= MIN_PRESELECTION_POOL_SIZE {
            selections.sort_by(|left, right| {
                left.preselection_score
                    .total_cmp(&right.preselection_score)
                    .then_with(|| left.selected_indices.cmp(&right.selected_indices))
            });
            selections.truncate(24);
        }

        let mut best_matchup: Option<PoolMatchup> = None;
        let mut best_excluded: Vec<Player> = Vec::new();
        let mut best_signature: Option<PoolSignature> = None;
        for selection in selections {
            for &(team1_indices, team2_indices) in unique_team_splits() {
                let team1_refs = pick_refs(&selection.selected_players, &team1_indices);
                let team2_refs = pick_refs(&selection.selected_players, &team2_indices);
                count!(self.pool_matchups_evaluated);
                // Score from cached metrics first; only a split that beats the
                // current best is materialized into owned teams, as in the
                // branch-and-bound search.
                let mut materialized = None;
                let current_prefix = if let Some(prefix) = self.pool_split_prefix(
                    &team1_refs,
                    &team2_refs,
                    selection.combo_penalty,
                    selection.recent_penalty,
                    selection.rd_priority,
                    3,
                    options.constraints,
                    &mut context,
                ) {
                    prefix
                } else {
                    let matchup = self.materialize_pool_matchup(
                        &team1_refs,
                        &team2_refs,
                        &selection,
                        options.constraints,
                        &mut context,
                    )?;
                    let prefix = (
                        matchup.total_score,
                        matchup.value_diff,
                        matchup.total_off_roles,
                    );
                    materialized = Some(matchup);
                    prefix
                };
                let best_prefix = best_matchup
                    .as_ref()
                    .map_or((f64::INFINITY, f64::INFINITY, usize::MAX), |best| {
                        (best.total_score, best.value_diff, best.total_off_roles)
                    });
                if numeric_prefix_cmp(current_prefix, best_prefix) == Ordering::Greater {
                    continue;
                }
                count!(self.pool_signatures_built);
                let signature =
                    pool_signature_refs(&team1_refs, &team2_refs, &selection.excluded_names);
                if !pool_candidate_is_better(
                    current_prefix,
                    &signature,
                    best_prefix,
                    best_signature.as_ref(),
                ) {
                    continue;
                }
                let matchup = match materialized {
                    Some(matchup) => matchup,
                    None => self.materialize_pool_matchup(
                        &team1_refs,
                        &team2_refs,
                        &selection,
                        options.constraints,
                        &mut context,
                    )?,
                };
                best_signature = Some(signature);
                best_excluded = selection
                    .excluded_players
                    .iter()
                    .map(|player| (*player).clone())
                    .collect();
                best_matchup = Some(matchup);
            }
        }

        let best = best_matchup.ok_or(ShufflerError::NoMatchupEvaluated)?;
        Ok(PoolResult {
            team1: best.team1,
            team2: best.team2,
            excluded: best_excluded,
            score: best.total_score,
            team1_value: best.team1_value,
            team2_value: best.team2_value,
        })
    }

    // The greedy upper bound, exhaustive search, and sampled search must charge
    // the same roster terms or the bound can prune a better match.
    fn roster_penalties(
        &self,
        selected: &[&Player],
        excluded: &[&Player],
        values: &[f64],
        options: PoolOptions<'_>,
    ) -> RosterPenalties {
        let exclusion = roster_exclusion_penalty(
            excluded.iter().copied(),
            options.exclusion_counts,
            self.exclusion_penalty_weight,
        );
        let recent = roster_recent_penalty(
            selected.iter().copied(),
            options.recent_match_ids,
            self.recent_match_penalty_weight,
        );
        let selected_ids = discord_ids(selected);
        let low_priority = options.constraints.low_priority_ids;
        let split = self.calculate_package_deal_split_penalty(
            &selected_ids,
            &discord_ids(excluded),
            options.constraints.deals,
            low_priority,
        );
        let combo = exclusion
            + split
            + Self::calculate_low_priority_penalty(&selected_ids, low_priority)
            + self.calculate_rating_spread_penalty(values)
            - Self::calculate_lobby_rating_bonus(values)
            - Self::calculate_lobby_wait_bonus(selected, options.lobby_wait_minutes);
        RosterPenalties {
            combo,
            recent,
            grouping_lower_bound: Self::low_priority_team_adjustment_lower_bound(
                &selected_ids,
                low_priority,
            ),
        }
    }

    fn build_pool_selection<'a>(
        &self,
        players: &[&'a Player],
        selected_indices: Vec<usize>,
        options: PoolOptions<'_>,
        context: &mut ScoringContext,
    ) -> PoolSelection<'a> {
        let selected_set: HashSet<usize> = selected_indices.iter().copied().collect();
        let selected_players: Vec<&Player> = selected_indices
            .iter()
            .map(|index| players[*index])
            .collect();
        let excluded_players: Vec<&Player> = players
            .iter()
            .enumerate()
            .filter(|(index, _)| !selected_set.contains(index))
            .map(|(_, player)| *player)
            .collect();
        let excluded_names: Vec<String> = excluded_players
            .iter()
            .map(|player| player.name.clone())
            .collect();
        let values: Vec<f64> = selected_players
            .iter()
            .map(|player| self.player_value(player, context))
            .collect();
        let penalties =
            self.roster_penalties(&selected_players, &excluded_players, &values, options);
        let rd_priority = self.calculate_rd_priority(&selected_players);
        // Only sampled pools sort by this estimate. Exhaustive pools score
        // each split directly, so scanning the splits here would repeat work.
        let preselection_score = if players.len() >= MIN_PRESELECTION_POOL_SIZE {
            let total_value: f64 = values.iter().sum();
            let split_value_diff = if values.iter().all(|value| value.is_finite()) {
                unique_team_splits()
                    .iter()
                    .map(|(team1, _)| {
                        let team1_value: f64 = team1.iter().map(|index| values[*index]).sum();
                        (total_value - 2.0 * team1_value).abs()
                    })
                    .fold(f64::INFINITY, f64::min)
            } else {
                0.0
            };
            penalties.combo + penalties.recent - rd_priority
                + split_value_diff * ADJUSTED_VALUE_DIFF_WEIGHT
                + penalties.grouping_lower_bound
        } else {
            0.0
        };
        PoolSelection {
            selected_indices,
            selected_players,
            excluded_players,
            excluded_names,
            recent_penalty: penalties.recent,
            combo_penalty: penalties.combo,
            rd_priority,
            preselection_score,
        }
    }

    /// The `(total_score, value_diff, total_off_roles)` ordering prefix that
    /// [`Self::evaluate_pool_matchup_refs`] would report for this split,
    /// computed from cached metrics without building teams. `None` when no
    /// role pair scored, which only materialization can resolve.
    #[allow(clippy::too_many_arguments)]
    fn pool_split_prefix(
        &self,
        team1_players: &[&Player],
        team2_players: &[&Player],
        combo_penalty: f64,
        recent_penalty: f64,
        rd_priority: f64,
        max_assignments: usize,
        constraints: ShuffleConstraints<'_>,
        context: &mut ScoringContext,
    ) -> Option<(f64, f64, usize)> {
        let best = self.score_role_refs(
            team1_players,
            team2_players,
            max_assignments,
            constraints,
            context,
            RoleScorePolicy {
                rd_priority: Some(rd_priority),
                value_diff_weight: ADJUSTED_VALUE_DIFF_WEIGHT,
            },
        );
        let [first, second] = best.pair?;
        Some((
            best.score + combo_penalty + recent_penalty,
            (first.team_value - second.team_value).abs(),
            first.off_role_count + second.off_role_count,
        ))
    }

    fn materialize_pool_matchup(
        &self,
        team1_players: &[&Player],
        team2_players: &[&Player],
        selection: &PoolSelection<'_>,
        constraints: ShuffleConstraints<'_>,
        context: &mut ScoringContext,
    ) -> Result<PoolMatchup, ShufflerError> {
        count!(self.pool_matchups_materialized);
        self.evaluate_pool_matchup_refs(
            team1_players,
            team2_players,
            selection.combo_penalty,
            selection.recent_penalty,
            selection.rd_priority,
            3,
            constraints,
            context,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_pool_matchup_refs(
        &self,
        team1_players: &[&Player],
        team2_players: &[&Player],
        combo_penalty: f64,
        recent_penalty: f64,
        rd_priority: f64,
        max_assignments: usize,
        constraints: ShuffleConstraints<'_>,
        context: &mut ScoringContext,
    ) -> Result<PoolMatchup, ShufflerError> {
        let scored = self.optimize_refs(
            team1_players,
            team2_players,
            max_assignments,
            constraints,
            context,
            Some(rd_priority),
        )?;
        let value_diff = (scored.team1_metrics.team_value - scored.team2_metrics.team_value).abs();
        let total_off_roles =
            scored.team1_metrics.off_role_count + scored.team2_metrics.off_role_count;
        Ok(PoolMatchup {
            team1: scored.team1,
            team2: scored.team2,
            total_score: scored.score + combo_penalty + recent_penalty,
            value_diff,
            total_off_roles,
            team1_value: scored.team1_metrics.team_value,
            team2_value: scored.team2_metrics.team_value,
        })
    }

    /// Fourteen-player branch-and-bound search with an admissible split bound.
    pub fn shuffle_branch_bound(
        &self,
        players: &[Player],
        options: PoolOptions<'_>,
        search: BranchSearchOptions,
    ) -> Result<PoolResult, ShufflerError> {
        if players.len() != 14 {
            return Err(ShufflerError::IncorrectPlayerCount {
                expected: 14,
                actual: players.len(),
            });
        }
        let refs: Vec<&Player> = players.iter().collect();
        let mut context = ScoringContext::default();
        let greedy = self.greedy_refs(&refs, options, &mut context)?;
        let mut best_score = search.initial_upper_bound.unwrap_or(greedy.score);
        let (team1_value, team2_value) =
            self.team_values(&greedy.team1, &greedy.team2, &mut context);
        let mut best_result = PoolResult {
            team1: greedy.team1,
            team2: greedy.team2,
            excluded: greedy.excluded,
            score: greedy.score,
            team1_value,
            team2_value,
        };

        let values: Vec<f64> = refs
            .iter()
            .map(|player| self.player_value(player, &mut context))
            .collect();
        let avoids_nonempty = options
            .constraints
            .avoids
            .is_some_and(|items| !items.is_empty());
        let deals_nonempty = options
            .constraints
            .deals
            .is_some_and(|items| !items.is_empty());
        let low_priority_nonempty = options
            .constraints
            .low_priority_ids
            .is_some_and(|ids| !ids.is_empty());
        let base_terms_nonnegative = self.off_role_flat_penalty.is_finite()
            && self.off_role_flat_penalty >= 0.0
            && self.role_matchup_delta_weight.is_finite()
            && self.role_matchup_delta_weight >= 0.0
            && (!avoids_nonempty
                || (self.soft_avoid_penalty.is_finite() && self.soft_avoid_penalty >= 0.0))
            && (!deals_nonempty
                || (self.package_deal_penalty.is_finite() && self.package_deal_penalty >= 0.0));
        let recent_nonnegative =
            self.recent_match_penalty_weight.is_finite() && self.recent_match_penalty_weight >= 0.0;
        let use_split_bound = search.use_split_role_bound && base_terms_nonnegative;
        let constrained = avoids_nonempty || deals_nonempty;

        let mut seen_non_zero_ids = HashSet::new();
        let has_duplicate_discord_ids = refs.iter().any(|player| {
            player
                .discord_id
                .filter(|id| *id != 0)
                .is_some_and(|id| !seen_non_zero_ids.insert(id))
        });
        let low_priority_player_mask = refs
            .iter()
            .enumerate()
            .filter(|(_, player)| {
                low_priority_nonempty
                    && player.discord_id.filter(|id| *id != 0).is_some_and(|id| {
                        options
                            .constraints
                            .low_priority_ids
                            .is_some_and(|ids| ids.contains(&id))
                    })
            })
            .fold(0_usize, |mask, (index, _)| mask | (1_usize << index));

        for selected_indices in combinations(14, 10) {
            let selected = pick_refs_vec(&refs, &selected_indices);
            let selected_set: HashSet<usize> = selected_indices.iter().copied().collect();
            let selected_mask = selected_indices
                .iter()
                .fold(0_usize, |mask, index| mask | (1_usize << index));
            let excluded: Vec<&Player> = refs
                .iter()
                .enumerate()
                .filter(|(index, _)| !selected_set.contains(index))
                .map(|(_, player)| *player)
                .collect();
            let selected_values: Vec<f64> = selected_indices
                .iter()
                .map(|index| values[*index])
                .collect();
            let penalties = self.roster_penalties(&selected, &excluded, &selected_values, options);
            let combo_penalty = penalties.combo;
            let rd_priority = self.calculate_rd_priority(&selected);
            let combo_lower_bound = combo_penalty - rd_priority + penalties.grouping_lower_bound;
            if base_terms_nonnegative && recent_nonnegative && combo_lower_bound >= best_score {
                continue;
            }
            let recent_penalty = penalties.recent;
            let lower_bound = recent_penalty + combo_lower_bound;
            if base_terms_nonnegative && lower_bound >= best_score {
                continue;
            }

            for &(team1_indices, team2_indices) in unique_team_splits() {
                let team1_refs = pick_refs(&selected, &team1_indices);
                let team2_refs = pick_refs(&selected, &team2_indices);
                let team1_mask = team1_indices.iter().fold(0_usize, |mask, index| {
                    mask | (1_usize << selected_indices[*index])
                });
                let team2_mask = selected_mask ^ team1_mask;
                let low_priority_team_adjustment = if has_duplicate_discord_ids {
                    Self::calculate_low_priority_team_adjustment(
                        &discord_ids(&team1_refs),
                        &discord_ids(&team2_refs),
                        options.constraints.low_priority_ids,
                    )
                } else {
                    Self::low_priority_team_adjustment_from_counts(
                        (team1_mask & low_priority_player_mask).count_ones() as usize,
                        (team2_mask & low_priority_player_mask).count_ones() as usize,
                    )
                };
                let best = if use_split_bound && constrained {
                    let summary1 = self.team_role_metrics_summary(&team1_refs, 3, &mut context);
                    let summary2 = self.team_role_metrics_summary(&team2_refs, 3, &mut context);
                    if summary1.team_values_are_finite && summary2.team_values_are_finite {
                        // Avoid and deal penalties are fixed for a split, so
                        // adding them exactly keeps the bound admissible. It
                        // is summed in the same order as `score_role_refs`,
                        // with the non-negative matchup term left out, so
                        // rounding can never lift it above the split's score.
                        let team1_ids = discord_ids(&team1_refs);
                        let team2_ids = discord_ids(&team2_refs);
                        let min_value_diff = 0.0_f64
                            .max(summary1.min_team_value - summary2.max_team_value)
                            .max(summary2.min_team_value - summary1.max_team_value);
                        let min_off_role_penalty =
                            (summary1.min_off_role_count + summary2.min_off_role_count) as f64
                                * self.off_role_flat_penalty;
                        let split_lower_bound = min_value_diff * ADJUSTED_VALUE_DIFF_WEIGHT
                            + min_off_role_penalty
                            - rd_priority
                            + self.calculate_soft_avoid_penalty(
                                &team1_ids,
                                &team2_ids,
                                options.constraints.avoids,
                                options.constraints.low_priority_ids,
                            )
                            + self.calculate_package_deal_penalty(
                                &team1_ids,
                                &team2_ids,
                                options.constraints.deals,
                                options.constraints.low_priority_ids,
                            )
                            + Self::calculate_low_priority_team_adjustment(
                                &team1_ids,
                                &team2_ids,
                                options.constraints.low_priority_ids,
                            )
                            + recent_penalty
                            + combo_penalty;
                        if split_lower_bound.is_finite() && split_lower_bound >= best_score {
                            continue;
                        }
                    }
                    self.score_role_refs(
                        &team1_refs,
                        &team2_refs,
                        3,
                        options.constraints,
                        &mut context,
                        RoleScorePolicy {
                            rd_priority: Some(rd_priority),
                            value_diff_weight: ADJUSTED_VALUE_DIFF_WEIGHT,
                        },
                    )
                } else if use_split_bound {
                    let summary1 = self.team_role_metrics_summary(&team1_refs, 3, &mut context);
                    let summary2 = self.team_role_metrics_summary(&team2_refs, 3, &mut context);
                    if summary1.team_values_are_finite && summary2.team_values_are_finite {
                        let min_value_diff = 0.0_f64
                            .max(summary1.min_team_value - summary2.max_team_value)
                            .max(summary2.min_team_value - summary1.max_team_value);
                        let min_off_role_penalty =
                            (summary1.min_off_role_count + summary2.min_off_role_count) as f64
                                * self.off_role_flat_penalty;
                        let split_lower_bound = min_value_diff * ADJUSTED_VALUE_DIFF_WEIGHT
                            + min_off_role_penalty
                            - rd_priority
                            + low_priority_team_adjustment
                            + recent_penalty
                            + combo_penalty;
                        if split_lower_bound.is_finite() && split_lower_bound >= best_score {
                            continue;
                        }
                    }
                    let mut best = self.score_unconstrained_metrics(
                        &summary1.metrics,
                        &summary2.metrics,
                        rd_priority,
                        ADJUSTED_VALUE_DIFF_WEIGHT,
                    );
                    best.score += low_priority_team_adjustment;
                    best
                } else {
                    self.score_role_refs(
                        &team1_refs,
                        &team2_refs,
                        3,
                        options.constraints,
                        &mut context,
                        RoleScorePolicy {
                            rd_priority: Some(rd_priority),
                            value_diff_weight: ADJUSTED_VALUE_DIFF_WEIGHT,
                        },
                    )
                };
                count!(self.branch_matchups_evaluated);
                let total_score = best.score + recent_penalty + combo_penalty;
                // Intentionally keep the first-seen assignment on exact ties;
                // empty assignments arrive as `score = f64::INFINITY, pair = None`.
                if total_score >= best_score {
                    continue;
                }
                let Some([first, second]) = best.pair else {
                    continue;
                };
                best_score = total_score;
                best_result = PoolResult {
                    team1: Team::new(
                        team1_refs.iter().map(|player| (*player).clone()).collect(),
                        Some(role_strings(&first.role_assignments)),
                    )?,
                    team2: Team::new(
                        team2_refs.iter().map(|player| (*player).clone()).collect(),
                        Some(role_strings(&second.role_assignments)),
                    )?,
                    excluded: excluded.iter().map(|player| (*player).clone()).collect(),
                    score: total_score,
                    team1_value: first.team_value,
                    team2_value: second.team_value,
                };
            }
        }
        Ok(best_result)
    }
}

fn player_key(player: &Player) -> usize {
    std::ptr::from_ref(player).addr()
}

#[cfg(test)]
fn player_keys(players: &[&Player]) -> Vec<usize> {
    players.iter().map(|player| player_key(player)).collect()
}

/// The cache identity of a five-player team. Any other slice is scored
/// without caching.
fn team_key(players: &[&Player]) -> Option<TeamKey> {
    <[&Player; 5]>::try_from(players)
        .ok()
        .map(|team| team.map(player_key))
}

fn discord_ids(players: &[&Player]) -> HashSet<i64> {
    players
        .iter()
        .filter_map(|player| player.discord_id.filter(|discord_id| *discord_id != 0))
        .collect()
}

fn exclusion_count(exclusion_counts: Option<&HashMap<i64, f64>>, player: &Player) -> f64 {
    player
        .discord_id
        .and_then(|discord_id| exclusion_counts?.get(&discord_id).copied())
        .unwrap_or_default()
}

fn is_recent(recent_match_ids: Option<&HashSet<i64>>, player: &Player) -> bool {
    player
        .discord_id
        .is_some_and(|discord_id| recent_match_ids.is_some_and(|ids| ids.contains(&discord_id)))
}

fn role_strings(roles: &RoleAssignment) -> Vec<String> {
    roles.to_vec()
}

fn default_role_assignment() -> RoleAssignment {
    ROLES.map(str::to_owned)
}

fn team_role_array(team: &Team) -> RoleAssignment {
    team.role_assignments
        .as_ref()
        .and_then(|roles| roles.clone().try_into().ok())
        .unwrap_or_else(default_role_assignment)
}

fn pick_refs<'a>(players: &[&'a Player], indices: &[usize; 5]) -> [&'a Player; 5] {
    indices.map(|index| players[index])
}

fn pick_refs_vec<'a>(players: &[&'a Player], indices: &[usize]) -> Vec<&'a Player> {
    indices.iter().map(|index| players[*index]).collect()
}

fn unique_team_splits() -> &'static [([usize; 5], [usize; 5])] {
    static SPLITS: OnceLock<Vec<([usize; 5], [usize; 5])>> = OnceLock::new();
    SPLITS.get_or_init(|| {
        combinations_from(1, 10, 4)
            .into_iter()
            .map(|others| {
                let team1 = [0, others[0], others[1], others[2], others[3]];
                let team1_set: HashSet<usize> = team1.into_iter().collect();
                let team2: [usize; 5] = (0..10)
                    .filter(|index| !team1_set.contains(index))
                    .collect::<Vec<_>>()
                    .try_into()
                    .expect("a five-player complement");
                (team1, team2)
            })
            .collect()
    })
}

fn roster_exclusion_penalty<'a, I>(
    players: I,
    exclusion_counts: Option<&HashMap<i64, f64>>,
    weight: f64,
) -> f64
where
    I: IntoIterator<Item = &'a Player>,
{
    players
        .into_iter()
        .map(|player| exclusion_count(exclusion_counts, player))
        .sum::<f64>()
        * weight
}

fn roster_recent_penalty<'a, I>(
    players: I,
    recent_match_ids: Option<&HashSet<i64>>,
    weight: f64,
) -> f64
where
    I: IntoIterator<Item = &'a Player>,
{
    if recent_match_ids.is_none() {
        return 0.0;
    }
    players
        .into_iter()
        .filter(|player| is_recent(recent_match_ids, player))
        .count() as f64
        * weight
}

fn combinations(n: usize, k: usize) -> Vec<Vec<usize>> {
    combinations_from(0, n, k)
}

fn combinations_from(start: usize, end: usize, k: usize) -> Vec<Vec<usize>> {
    fn visit(
        next: usize,
        end: usize,
        remaining: usize,
        current: &mut Vec<usize>,
        output: &mut Vec<Vec<usize>>,
    ) {
        if remaining == 0 {
            output.push(current.clone());
            return;
        }
        if end.saturating_sub(next) < remaining {
            return;
        }
        for value in next..=end - remaining {
            current.push(value);
            visit(value + 1, end, remaining - 1, current, output);
            current.pop();
        }
    }
    let mut output = Vec::new();
    visit(start, end, k, &mut Vec::with_capacity(k), &mut output);
    output
}

fn binomial(n: usize, k: usize) -> usize {
    let k = k.min(n.saturating_sub(k));
    let mut value = 1_u128;
    for index in 1..=k {
        let Some(product) = value.checked_mul((n + 1 - index) as u128) else {
            return usize::MAX;
        };
        value = product / index as u128;
    }
    usize::try_from(value).unwrap_or(usize::MAX)
}

#[derive(Clone, Copy)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    fn index(&mut self, upper: usize) -> usize {
        (self.next() % upper as u64) as usize
    }
}

fn sample_combinations(n: usize, k: usize, maximum: usize, seed: u64) -> Vec<Vec<usize>> {
    let mut random = SplitMix64(seed);
    let mut seen: HashSet<Vec<usize>> = HashSet::new();
    let mut attempts = maximum.saturating_mul(25);
    while seen.len() < maximum && attempts > 0 {
        attempts -= 1;
        let mut values: Vec<usize> = (0..n).collect();
        for index in 0..k {
            let chosen = index + random.index(n - index);
            values.swap(index, chosen);
        }
        let mut sample = values[..k].to_vec();
        sample.sort_unstable();
        seen.insert(sample);
    }
    let mut samples: Vec<Vec<usize>> = seen.into_iter().collect();
    samples.sort();
    samples
}

fn pool_signature_refs(
    team1: &[&Player],
    team2: &[&Player],
    excluded_names: &[String],
) -> PoolSignature {
    let mut names1: Vec<String> = team1.iter().map(|player| player.name.clone()).collect();
    let mut names2: Vec<String> = team2.iter().map(|player| player.name.clone()).collect();
    let mut excluded = excluded_names.to_vec();
    names1.sort();
    names2.sort();
    excluded.sort();
    if names2 < names1 {
        std::mem::swap(&mut names1, &mut names2);
    }
    PoolSignature(names1, names2, excluded)
}

fn numeric_prefix_cmp(left: (f64, f64, usize), right: (f64, f64, usize)) -> Ordering {
    if left.0 < right.0 {
        Ordering::Less
    } else if left.0 > right.0 {
        Ordering::Greater
    } else if left.1 < right.1 {
        Ordering::Less
    } else if left.1 > right.1 {
        Ordering::Greater
    } else {
        left.2.cmp(&right.2)
    }
}

fn pool_candidate_is_better(
    candidate: (f64, f64, usize),
    candidate_signature: &PoolSignature,
    best: (f64, f64, usize),
    best_signature: Option<&PoolSignature>,
) -> bool {
    match numeric_prefix_cmp(candidate, best) {
        Ordering::Less => true,
        Ordering::Greater => false,
        Ordering::Equal => best_signature.is_none_or(|current| candidate_signature < current),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::apply_role_factor;

    impl BalancedShuffler {
        fn diagnostics(&self) -> ShufflerDiagnostics {
            self.diagnostics.lock().expect("diagnostics mutex").clone()
        }

        fn reset_diagnostics(&self) {
            self.record(|diagnostics| *diagnostics = ShufflerDiagnostics::default());
        }

        /// Replace the process-wide role cache with an injected provider.
        fn with_role_assignment_provider(
            mut self,
            provider: Arc<dyn RoleAssignmentProvider>,
        ) -> Self {
            self.role_assignment_provider = provider;
            self
        }

        /// Replace the tied-matchup selector. Tests inject `|_| 0` to pin the
        /// pre-randomization first-split behavior.
        fn with_tie_breaker(
            mut self,
            tie_breaker: Arc<dyn Fn(usize) -> usize + Send + Sync>,
        ) -> Self {
            self.tie_breaker = tie_breaker;
            self
        }

        /// Shuffle exactly ten players using all 126 unordered splits.
        fn shuffle(&self, players: &[Player]) -> Result<(Team, Team), ShufflerError> {
            self.shuffle_with_constraints(players, ShuffleConstraints::default())
        }

        /// Shuffle ten players with avoid/deal/low-priority constraints.
        fn shuffle_with_constraints(
            &self,
            players: &[Player],
            constraints: ShuffleConstraints<'_>,
        ) -> Result<(Team, Team), ShufflerError> {
            self.shuffle_with_constraints_scored(players, constraints)
                .map(|scored| (scored.team1, scored.team2))
        }

        /// Greedy snake-draft upper bound used by branch-and-bound.
        fn greedy_shuffle(
            &self,
            players: &[Player],
            options: PoolOptions<'_>,
        ) -> Result<GreedyResult, ShufflerError> {
            if players.len() < 10 {
                return Err(ShufflerError::TooFewPoolPlayers {
                    minimum: 10,
                    actual: players.len(),
                });
            }
            let refs: Vec<&Player> = players.iter().collect();
            self.greedy_refs(&refs, options, &mut ScoringContext::default())
        }

        /// Score a fixed five-versus-five matchup without constructing teams.
        fn score_role_assignments_for_matchup(
            &self,
            team1_players: &[Player],
            team2_players: &[Player],
            max_assignments: usize,
            constraints: ShuffleConstraints<'_>,
        ) -> Result<(Option<RoleAssignment>, Option<RoleAssignment>, f64), ShufflerError> {
            let refs1: Vec<&Player> = team1_players.iter().collect();
            let refs2: Vec<&Player> = team2_players.iter().collect();
            let best = self.score_role_refs(
                &refs1,
                &refs2,
                max_assignments,
                constraints,
                &mut ScoringContext::default(),
                RoleScorePolicy {
                    rd_priority: None,
                    value_diff_weight: ADJUSTED_VALUE_DIFF_WEIGHT,
                },
            );
            let (first, second) = best
                .pair
                .map(|[first, second]| {
                    (
                        (*first.role_assignments).clone(),
                        (*second.role_assignments).clone(),
                    )
                })
                .unzip();
            Ok((first, second, best.score))
        }

        /// Materialize the best roles for a fixed matchup.
        fn optimize_role_assignments_for_matchup(
            &self,
            team1_players: &[Player],
            team2_players: &[Player],
            max_assignments: usize,
            constraints: ShuffleConstraints<'_>,
        ) -> Result<(Team, Team, f64), ShufflerError> {
            let refs1: Vec<&Player> = team1_players.iter().collect();
            let refs2: Vec<&Player> = team2_players.iter().collect();
            let scored = self.optimize_refs(
                &refs1,
                &refs2,
                max_assignments,
                constraints,
                &mut ScoringContext::default(),
                None,
            )?;
            Ok((scored.team1, scored.team2, scored.score))
        }

        /// Fully score and materialize one pool split.
        #[allow(clippy::too_many_arguments)]
        fn evaluate_pool_matchup(
            &self,
            team1_players: &[Player],
            team2_players: &[Player],
            combo_penalty: f64,
            recent_penalty: f64,
            rd_priority: f64,
            max_assignments: usize,
            constraints: ShuffleConstraints<'_>,
        ) -> Result<PoolMatchup, ShufflerError> {
            let refs1: Vec<&Player> = team1_players.iter().collect();
            let refs2: Vec<&Player> = team2_players.iter().collect();
            self.evaluate_pool_matchup_refs(
                &refs1,
                &refs2,
                combo_penalty,
                recent_penalty,
                rd_priority,
                max_assignments,
                constraints,
                &mut ScoringContext::default(),
            )
        }
    }

    /// Each player with their assigned role and whether they prefer it.
    fn assigned(team: &Team) -> impl Iterator<Item = (&Player, &String, bool)> {
        let roles = team.role_assignments.as_ref().expect("roles assigned");
        team.players.iter().zip(roles).map(|(player, role)| {
            let preferred = player.preferred_roles.as_deref().unwrap_or_default();
            (player, role, preferred.contains(role))
        })
    }

    fn off_role_count(team: &Team) -> usize {
        assigned(team).filter(|(_, _, on_role)| !on_role).count()
    }

    /// A team's value worked out player by player, without the search caches.
    fn team_value(shuffler: &BalancedShuffler, team: &Team) -> f64 {
        assigned(team)
            .map(|(player, role, on_role)| {
                let base = player.get_value(
                    shuffler.use_glicko,
                    shuffler.use_openskill,
                    shuffler.use_jopacoin,
                );
                let value = apply_role_factor(base, player.role_factor_for(role));
                if on_role {
                    value
                } else if shuffler.use_jopacoin {
                    calculate_signed_off_role_value(
                        value,
                        shuffler.off_role_multiplier,
                        shuffler.off_role_flat_value_penalty,
                    )
                } else {
                    calculate_off_role_value(
                        value,
                        shuffler.off_role_multiplier,
                        shuffler.off_role_flat_value_penalty,
                    )
                }
            })
            .sum()
    }

    fn approx(left: f64, right: f64) {
        assert!(
            (left - right).abs() <= 1e-9_f64.max(right.abs() * 1e-12),
            "{left} != {right}"
        );
    }

    fn role_list(roles: &[&str]) -> Option<Vec<String>> {
        Some(roles.iter().map(|role| (*role).to_owned()).collect())
    }

    /// Role-neutral by construction: an even record in every role yields a
    /// role factor of exactly 1.0, keeping these fixtures focused on the
    /// balance formula instead of the role-performance multiplier.
    fn neutral_role_records()
    -> std::collections::BTreeMap<String, crate::role_performance::RoleRecord> {
        crate::team::ROLES
            .iter()
            .map(|role| {
                (
                    (*role).to_owned(),
                    crate::role_performance::RoleRecord::new(5, 5),
                )
            })
            .collect()
    }

    fn player(name: impl Into<String>, value: i64, roles: &[&str]) -> Player {
        Player {
            role_records: neutral_role_records(),
            mmr: Some(value),
            preferred_roles: role_list(roles),
            ..Player::new(name)
        }
    }

    fn full_flex_player(name: impl Into<String>, value: i64, discord_id: i64) -> Player {
        Player {
            discord_id: Some(discord_id),
            ..player(name, value, &["1", "2", "3", "4", "5"])
        }
    }

    fn id(player: &Player) -> i64 {
        player.discord_id.expect("fixture has a Discord ID")
    }

    /// Give fixtures distinct Discord IDs so ID-keyed pool inputs apply.
    fn with_discord_ids(players: Vec<Player>) -> Vec<Player> {
        players
            .into_iter()
            .zip(1..)
            .map(|(player, discord_id)| Player {
                discord_id: Some(discord_id),
                ..player
            })
            .collect()
    }

    fn excluded_ids(players: &[Player]) -> HashSet<i64> {
        players.iter().map(id).collect()
    }

    fn no_rating_constraints() -> ShuffleConstraints<'static> {
        ShuffleConstraints::default()
    }

    fn configured_mmr_shuffler() -> BalancedShuffler {
        BalancedShuffler {
            use_glicko: false,
            ..BalancedShuffler::default()
        }
    }

    fn selected_ids(result: &PoolResult) -> HashSet<i64> {
        result
            .team1
            .players
            .iter()
            .chain(&result.team2.players)
            .filter_map(|player| player.discord_id)
            .collect()
    }

    fn names(players: &[Player]) -> HashSet<String> {
        players.iter().map(|player| player.name.clone()).collect()
    }

    fn team_names(team: &Team) -> Vec<String> {
        team.players
            .iter()
            .map(|player| player.name.clone())
            .collect()
    }

    #[derive(Default)]
    struct RecordingProvider {
        calls: Mutex<Vec<Vec<Vec<String>>>>,
        value: Arc<Vec<RoleAssignment>>,
    }

    impl RoleAssignmentProvider for RecordingProvider {
        fn get(&self, player_roles_key: &[Vec<String>]) -> Arc<Vec<RoleAssignment>> {
            self.calls
                .lock()
                .expect("recording provider mutex")
                .push(player_roles_key.to_vec());
            Arc::clone(&self.value)
        }
    }

    #[test]
    fn test_low_priority_penalty_is_990_per_selected_player() {
        let selected = HashSet::from([100, 101, 102]);
        let low_priority = HashSet::from([100, 101, 999]);
        assert_eq!(
            BalancedShuffler::calculate_low_priority_penalty(&selected, Some(&low_priority)),
            1_980.0
        );
    }

    #[test]
    fn test_optimized_role_metrics_apply_default_off_role_value_adjustment() {
        let player = player("Core", 3_000, &["1"]);
        let shuffler = BalancedShuffler {
            use_glicko: false,
            ..BalancedShuffler::default()
        };
        let roles = ["2", "1", "3", "4", "5"].map(str::to_owned);
        let metrics = shuffler.role_assignment_metrics(&[&player], &roles, &[3_000.0]);

        assert_eq!(metrics.team_value, 2_875.0);
        assert_eq!(metrics.role_values, [0.0, 2_875.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn test_one_role_climber_is_balanced_at_their_rating() {
        // Regression: a top-rated mid who climbed there on a 70% win rate was
        // valued 4% above their rating in every game, so the other team was
        // always handed more rating to offset wins the rating already held.
        // Their record in the only role they play must leave the search
        // exactly where a role-neutral record leaves it.
        use crate::role_performance::RoleRecord;
        let climber = || {
            let mut climber = player("Climber", 3_075, &["2"]);
            climber.role_records = [("2".to_owned(), RoleRecord::new(57, 24))].into();
            climber
        };
        let shuffler = BalancedShuffler {
            use_glicko: false,
            ..BalancedShuffler::default()
        };

        let assignment = ["2", "1", "3", "4", "5"].map(str::to_owned);
        let metrics = shuffler.role_assignment_metrics(&[&climber()], &assignment, &[3_075.0]);
        assert_eq!(metrics.team_value, 3_075.0);
        assert_eq!(metrics.role_values, [0.0, 3_075.0, 0.0, 0.0, 0.0]);

        let matchup = |mid: Player| {
            let team1 = vec![
                player("Carry1", 1_400, &["1"]),
                mid,
                player("Off1", 1_500, &["3"]),
                player("Soft1", 1_300, &["4"]),
                player("Hard1", 1_200, &["5"]),
            ];
            let team2 = vec![
                player("Carry2", 1_900, &["1"]),
                player("Mid2", 2_100, &["2"]),
                player("Off2", 1_700, &["3"]),
                player("Soft2", 1_400, &["4"]),
                player("Hard2", 1_375, &["5"]),
            ];
            shuffler
                .score_role_assignments_for_matchup(&team1, &team2, 20, no_rating_constraints())
                .expect("five players per side")
        };
        assert_eq!(
            matchup(climber()),
            matchup(player("Climber", 3_075, &["2"]))
        );
    }

    #[test]
    fn test_default_off_role_goodness_adds_890_per_player() {
        let team1_players = (0..5)
            .map(|index| {
                player(
                    format!("OnRole{index}"),
                    1_000,
                    &[["1", "2", "3", "4", "5"][index]],
                )
            })
            .collect::<Vec<_>>();
        let team2_players = ["2", "1", "3", "4", "5"]
            .into_iter()
            .enumerate()
            .map(|(index, role)| player(format!("Team2-{index}"), 1_000, &[role]))
            .collect::<Vec<_>>();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_multiplier: 1.0,
            off_role_flat_value_penalty: 0.0,
            role_matchup_delta_weight: 0.0,
            ..BalancedShuffler::default()
        };
        let assignment = ["1", "2", "3", "4", "5"].map(str::to_owned);
        let team1_metrics = shuffler.role_assignment_metrics(
            &team1_players.iter().collect::<Vec<_>>(),
            &assignment,
            &[1_000.0; 5],
        );
        let team2_metrics = shuffler.role_assignment_metrics(
            &team2_players.iter().collect::<Vec<_>>(),
            &assignment,
            &[1_000.0; 5],
        );
        let best = shuffler.score_unconstrained_metrics(
            &[team1_metrics],
            &[team2_metrics],
            0.0,
            super::ADJUSTED_VALUE_DIFF_WEIGHT,
        );

        assert_eq!(best.score, 1_780.0);
    }

    #[test]
    fn test_low_priority_team_adjustment_singletons_are_not_discounted() {
        let team1 = HashSet::from([100]);
        let team2 = HashSet::from([200]);
        let low_priority = HashSet::from([100, 200]);
        assert_eq!(
            BalancedShuffler::calculate_low_priority_team_adjustment(
                &team1,
                &team2,
                Some(&low_priority),
            ),
            0.0
        );
    }

    #[test]
    fn test_low_priority_team_adjustment_two_in_one_team_is_minus_100() {
        let team1 = HashSet::from([100, 101]);
        let team2 = HashSet::new();
        let low_priority = HashSet::from([100, 101]);
        assert_eq!(
            BalancedShuffler::calculate_low_priority_team_adjustment(
                &team1,
                &team2,
                Some(&low_priority),
            ),
            -100.0
        );
    }

    #[test]
    fn test_low_priority_team_adjustment_two_each_team_is_minus_100() {
        let team1 = HashSet::from([100, 101]);
        let team2 = HashSet::from([200, 201]);
        let low_priority = HashSet::from([100, 101, 200, 201]);
        assert_eq!(
            BalancedShuffler::calculate_low_priority_team_adjustment(
                &team1,
                &team2,
                Some(&low_priority),
            ),
            -100.0
        );
    }

    #[test]
    fn test_low_priority_team_adjustment_three_vs_two_is_minus_200() {
        let team1 = HashSet::from([100, 101, 102]);
        let team2 = HashSet::from([200, 201]);
        let low_priority = HashSet::from([100, 101, 102, 200, 201]);
        assert_eq!(
            BalancedShuffler::calculate_low_priority_team_adjustment(
                &team1,
                &team2,
                Some(&low_priority),
            ),
            -200.0
        );
    }

    #[test]
    fn test_low_priority_team_adjustment_four_vs_one_is_minus_300() {
        let team1 = HashSet::from([100, 101, 102, 103]);
        let team2 = HashSet::from([200]);
        let low_priority = HashSet::from([100, 101, 102, 103, 200]);
        assert_eq!(
            BalancedShuffler::calculate_low_priority_team_adjustment(
                &team1,
                &team2,
                Some(&low_priority),
            ),
            -300.0
        );
    }

    #[test]
    fn test_low_priority_team_adjustment_five_in_one_team_is_minus_400() {
        let team1 = HashSet::from([100, 101, 102, 103, 104]);
        let team2 = HashSet::new();
        let low_priority = HashSet::from([100, 101, 102, 103, 104]);
        assert_eq!(
            BalancedShuffler::calculate_low_priority_team_adjustment(
                &team1,
                &team2,
                Some(&low_priority),
            ),
            -400.0
        );
    }

    #[test]
    fn test_matchup_score_subtracts_low_priority_team_adjustment_once() {
        let team1 = (0..5)
            .map(|index| {
                player(
                    format!("Team1-{index}"),
                    1_000,
                    &[["1", "2", "3", "4", "5"][index]],
                )
            })
            .enumerate()
            .map(|(index, mut player)| {
                player.discord_id = Some(100 + index as i64);
                player
            })
            .collect::<Vec<_>>();
        let team2 = (0..5)
            .map(|index| {
                player(
                    format!("Team2-{index}"),
                    1_000,
                    &[["1", "2", "3", "4", "5"][index]],
                )
            })
            .enumerate()
            .map(|(index, mut player)| {
                player.discord_id = Some(200 + index as i64);
                player
            })
            .collect::<Vec<_>>();
        let low_priority = HashSet::from([100, 101, 200, 201]);
        let shuffler = BalancedShuffler {
            use_glicko: false,
            rd_priority_weight: 0.0,
            ..BalancedShuffler::default()
        };

        let (_, _, score) = shuffler
            .score_role_assignments_for_matchup(
                &team1,
                &team2,
                20,
                ShuffleConstraints {
                    low_priority_ids: Some(&low_priority),
                    ..ShuffleConstraints::default()
                },
            )
            .expect("matchup scores");
        assert_eq!(score, -100.0);
    }

    #[test]
    fn test_fixed_ten_search_does_not_stop_before_low_priority_grouping_bonus() {
        let players = (0..10)
            .map(|index| full_flex_player(format!("Player{index}"), 1_500, 100 + index))
            .collect::<Vec<_>>();
        let low_priority = HashSet::from([100, 105]);
        let shuffler = BalancedShuffler {
            use_glicko: false,
            rd_priority_weight: 0.0,
            ..BalancedShuffler::default()
        };
        let (team1, team2) = shuffler
            .shuffle_with_constraints(
                &players,
                ShuffleConstraints {
                    low_priority_ids: Some(&low_priority),
                    ..ShuffleConstraints::default()
                },
            )
            .expect("fixed ten shuffle");
        let team1_ids = team1
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        let team2_ids = team2
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        assert!(
            low_priority.is_subset(&team1_ids) || low_priority.is_subset(&team2_ids),
            "low-priority players should be grouped: {team1_ids:?} / {team2_ids:?}"
        );
    }

    #[test]
    fn test_branch_bound_groups_selected_low_priority_players() {
        let players = (0..14)
            .map(|index| full_flex_player(format!("Player{index:02}"), 1_500, 100 + index))
            .collect::<Vec<_>>();
        let low_priority = HashSet::from([100, 101]);
        let exclusion_counts = players
            .iter()
            .map(|player| {
                (
                    id(player),
                    if low_priority.contains(&player.discord_id.unwrap()) {
                        100.0
                    } else {
                        0.0
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            exclusion_penalty_weight: 70.0,
            recent_match_penalty_weight: 0.0,
            rd_priority_weight: 0.0,
            ..BalancedShuffler::default()
        };
        let result = shuffler
            .shuffle_branch_bound(
                &players,
                PoolOptions {
                    exclusion_counts: Some(&exclusion_counts),
                    constraints: ShuffleConstraints {
                        low_priority_ids: Some(&low_priority),
                        ..ShuffleConstraints::default()
                    },
                    ..PoolOptions::default()
                },
                BranchSearchOptions::default(),
            )
            .expect("branch-bound shuffle");
        let team1_ids = result
            .team1
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        let team2_ids = result
            .team2
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        let excluded_ids = result
            .excluded
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        assert!(low_priority.is_disjoint(&excluded_ids));
        assert!(low_priority.is_subset(&team1_ids) || low_priority.is_subset(&team2_ids));
    }

    #[test]
    fn test_split_bound_matches_reference_with_low_priority_grouping_two() {
        let players = seeded_pool(0x14A9, "Seeded", 3);
        let low_priority = players[..2]
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        let exclusion_counts = players
            .iter()
            .map(|player| {
                (
                    id(player),
                    if low_priority.contains(&player.discord_id.unwrap()) {
                        20.0
                    } else {
                        0.0
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        let recent_ids = players.iter().skip(10).map(id).collect::<HashSet<_>>();
        let shuffler = BalancedShuffler {
            off_role_multiplier: 0.8,
            off_role_flat_penalty: 60.0,
            role_matchup_delta_weight: 0.35,
            exclusion_penalty_weight: 100.0,
            rd_priority_weight: 0.08,
            recent_match_penalty_weight: 75.0,
            rating_spread_multiplier: 1.0 / 15.0,
            ..BalancedShuffler::default()
        };
        let options = PoolOptions {
            exclusion_counts: Some(&exclusion_counts),
            recent_match_ids: Some(&recent_ids),
            constraints: ShuffleConstraints {
                low_priority_ids: Some(&low_priority),
                ..ShuffleConstraints::default()
            },
            ..PoolOptions::default()
        };
        let reference = shuffler
            .shuffle_branch_bound(
                &players,
                options,
                BranchSearchOptions {
                    use_split_role_bound: false,
                    initial_upper_bound: Some(f64::INFINITY),
                },
            )
            .expect("reference search");
        let optimized = shuffler
            .shuffle_branch_bound(
                &players,
                options,
                BranchSearchOptions {
                    use_split_role_bound: true,
                    initial_upper_bound: Some(f64::INFINITY),
                },
            )
            .expect("optimized search");
        assert_eq!(
            result_signature(&optimized, false),
            result_signature(&reference, false)
        );
    }

    #[test]
    fn test_split_bound_matches_reference_with_low_priority_grouping_five() {
        let players = seeded_pool(0x14AC, "Seeded", 3);
        let low_priority = players[..5]
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        let exclusion_counts = players
            .iter()
            .map(|player| {
                (
                    id(player),
                    if low_priority.contains(&player.discord_id.unwrap()) {
                        20.0
                    } else {
                        0.0
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        let recent_ids = players.iter().skip(10).map(id).collect::<HashSet<_>>();
        let shuffler = BalancedShuffler {
            off_role_multiplier: 0.8,
            off_role_flat_penalty: 60.0,
            role_matchup_delta_weight: 0.35,
            exclusion_penalty_weight: 100.0,
            rd_priority_weight: 0.08,
            recent_match_penalty_weight: 75.0,
            rating_spread_multiplier: 1.0 / 15.0,
            ..BalancedShuffler::default()
        };
        let options = PoolOptions {
            exclusion_counts: Some(&exclusion_counts),
            recent_match_ids: Some(&recent_ids),
            constraints: ShuffleConstraints {
                low_priority_ids: Some(&low_priority),
                ..ShuffleConstraints::default()
            },
            ..PoolOptions::default()
        };
        let reference = shuffler
            .shuffle_branch_bound(
                &players,
                options,
                BranchSearchOptions {
                    use_split_role_bound: false,
                    initial_upper_bound: Some(f64::INFINITY),
                },
            )
            .expect("reference search");
        let optimized = shuffler
            .shuffle_branch_bound(
                &players,
                options,
                BranchSearchOptions {
                    use_split_role_bound: true,
                    initial_upper_bound: Some(f64::INFINITY),
                },
            )
            .expect("optimized search");
        assert_eq!(
            result_signature(&optimized, false),
            result_signature(&reference, false)
        );
    }

    fn soft_avoid_teams() -> (HashSet<i64>, HashSet<i64>) {
        (
            HashSet::from([1000, 1001, 1002, 1003, 1004]),
            HashSet::from([1005, 1006, 1007, 1008, 1009]),
        )
    }

    fn soft_avoid_players(count: usize) -> Vec<Player> {
        (0..count)
            .map(|index| Player {
                mmr: Some(3_000 + i64::try_from(index).expect("small fixture") * 100),
                glicko_rating: Some(1_500.0),
                glicko_rd: Some(100.0),
                discord_id: Some(1_000 + i64::try_from(index).expect("small fixture")),
                ..Player::new(format!("Player{}", index + 1))
            })
            .collect()
    }

    #[test]
    fn test_no_avoids_returns_zero() {
        let (team1, team2) = soft_avoid_teams();
        let shuffler = BalancedShuffler::default();
        assert_eq!(
            shuffler.calculate_soft_avoid_penalty(&team1, &team2, None, None),
            0.0
        );
        assert_eq!(
            shuffler.calculate_soft_avoid_penalty(&team1, &team2, Some(&[]), None),
            0.0
        );
    }

    #[test]
    fn test_avoid_same_team_applies_penalty() {
        let (team1, team2) = soft_avoid_teams();
        let avoids = [SoftAvoid {
            avoider_discord_id: 1000,
            avoided_discord_id: 1001,
        }];
        assert_eq!(
            BalancedShuffler {
                soft_avoid_penalty: 500.0,
                ..BalancedShuffler::default()
            }
            .calculate_soft_avoid_penalty(&team1, &team2, Some(&avoids), None),
            500.0
        );
    }

    #[test]
    fn test_default_avoid_same_team_adds_180_goodness() {
        let (team1, team2) = soft_avoid_teams();
        let avoids = [SoftAvoid {
            avoider_discord_id: 1000,
            avoided_discord_id: 1001,
        }];

        assert_eq!(
            BalancedShuffler::default().calculate_soft_avoid_penalty(
                &team1,
                &team2,
                Some(&avoids),
                None,
            ),
            180.0
        );
    }

    #[test]
    fn test_low_priority_avoid_modifiers_apply_by_direction() {
        let (team1, team2) = soft_avoid_teams();
        let avoids = [SoftAvoid {
            avoider_discord_id: 1000,
            avoided_discord_id: 1001,
        }];
        let shuffler = BalancedShuffler {
            soft_avoid_penalty: 500.0,
            ..BalancedShuffler::default()
        };
        assert_eq!(
            shuffler.calculate_soft_avoid_penalty(
                &team1,
                &team2,
                Some(&avoids),
                Some(&HashSet::from([1000])),
            ),
            250.0
        );
        assert_eq!(
            shuffler.calculate_soft_avoid_penalty(
                &team1,
                &team2,
                Some(&avoids),
                Some(&HashSet::from([1001])),
            ),
            1_000.0
        );
        assert_eq!(
            shuffler.calculate_soft_avoid_penalty(
                &team1,
                &team2,
                Some(&avoids),
                Some(&HashSet::from([1000, 1001])),
            ),
            500.0
        );
    }

    #[test]
    fn test_shuffle_display_uses_directional_low_priority_avoid_strength() {
        let (team1, team2) = soft_avoid_teams();
        let selected = team1.union(&team2).copied().collect::<HashSet<_>>();
        let avoids = [SoftAvoid {
            avoider_discord_id: 1000,
            avoided_discord_id: 1001,
        }];
        let shuffler = BalancedShuffler::default();
        let total_penalty = |low_priority: Option<&HashSet<i64>>| {
            shuffler.calculate_soft_avoid_penalty(&team1, &team2, Some(&avoids), low_priority)
                + BalancedShuffler::calculate_low_priority_penalty(&selected, low_priority)
        };
        let target_only = HashSet::from([1001]);
        let both = HashSet::from([1000, 1001]);
        let baseline = total_penalty(None);
        let target_penalty = total_penalty(Some(&target_only));
        let both_penalty = total_penalty(Some(&both));

        assert_eq!(
            target_penalty - baseline,
            LOW_PRIORITY_GOODNESS_PENALTY + shuffler.soft_avoid_penalty
        );
        assert_eq!(
            both_penalty - target_penalty,
            LOW_PRIORITY_GOODNESS_PENALTY - shuffler.soft_avoid_penalty
        );
    }

    #[test]
    fn test_shuffle_accounts_for_all_sixteen_players() {
        let players = (0..16)
            .map(|index| {
                full_flex_player(
                    format!("Player{index}"),
                    1_500 + i64::from(index),
                    1_000 + i64::from(index),
                )
            })
            .collect::<Vec<_>>();
        let result = BalancedShuffler {
            use_glicko: false,
            ..BalancedShuffler::default()
        }
        .shuffle_from_pool(&players, PoolOptions::default())
        .expect("sixteen-player shuffle succeeds");
        let selected = selected_ids(&result);
        let excluded = result
            .excluded
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        assert_eq!(selected.len(), 10);
        assert_eq!(excluded.len(), 6);
        assert_eq!(
            selected.union(&excluded).copied().collect::<HashSet<_>>(),
            players
                .iter()
                .filter_map(|player| player.discord_id)
                .collect::<HashSet<_>>()
        );
    }

    #[test]
    fn test_goodness_adds_990_per_active_low_priority_player() {
        let selected = (1_000..1_010).collect::<HashSet<_>>();
        let active = HashSet::from([1_000, 1_001]);
        let baseline = BalancedShuffler::calculate_low_priority_penalty(&selected, None);
        let penalized = BalancedShuffler::calculate_low_priority_penalty(&selected, Some(&active));
        assert_eq!(penalized - baseline, 1_980.0);
    }

    #[test]
    fn test_goodness_subtracts_selected_players_lobby_wait_minutes() {
        let players = (0..10)
            .map(|index| full_flex_player(format!("Player{index}"), 1_500, 1_000 + index))
            .collect::<Vec<_>>();
        let refs = players.iter().collect::<Vec<_>>();
        let waits = players
            .iter()
            .enumerate()
            .map(|(index, player)| {
                (
                    player.discord_id.expect("fixture ID"),
                    i64::try_from(index + 1).expect("small fixture"),
                )
            })
            .collect::<HashMap<_, _>>();
        let baseline = BalancedShuffler::calculate_lobby_wait_bonus(&refs, None);
        let waited = BalancedShuffler::calculate_lobby_wait_bonus(&refs, Some(&waits));
        approx(baseline - waited, -77.0);
    }

    #[test]
    fn test_goodness_subtracts_rd_priority_bonus() {
        let make_players = |rd| {
            (0..10)
                .map(|index| Player {
                    discord_id: Some(1_000 + index),
                    glicko_rd: Some(rd),
                    ..Player::new(format!("Player{index}"))
                })
                .collect::<Vec<_>>()
        };
        let shuffler = BalancedShuffler::default();
        let high = make_players(350.0);
        let low = make_players(100.0);
        let high_refs = high.iter().collect::<Vec<_>>();
        let low_refs = low.iter().collect::<Vec<_>>();
        assert_eq!(
            shuffler.calculate_rd_priority(&high_refs) - shuffler.calculate_rd_priority(&low_refs),
            10.0 * 250.0 * shuffler.rd_priority_weight
        );
    }

    #[test]
    fn test_goodness_adds_recent_match_penalty_for_selected_last_match_player() {
        let players = (0..10)
            .map(|index| {
                player(
                    format!("Player{index}"),
                    1_500,
                    &[match index % 5 {
                        0 => "1",
                        1 => "2",
                        2 => "3",
                        3 => "4",
                        _ => "5",
                    }],
                )
            })
            .collect::<Vec<_>>();
        let players = with_discord_ids(players);
        let recent = HashSet::from([id(&players[0])]);
        let shuffler = BalancedShuffler {
            use_glicko: false,
            rd_priority_weight: 0.0,
            ..BalancedShuffler::default()
        };
        let baseline = shuffler
            .greedy_shuffle(&players, PoolOptions::default())
            .expect("baseline shuffle");
        let penalized = shuffler
            .greedy_shuffle(
                &players,
                PoolOptions {
                    recent_match_ids: Some(&recent),
                    ..PoolOptions::default()
                },
            )
            .expect("recent-player shuffle");
        assert_eq!(penalized.score - baseline.score, 370.0);
    }

    #[test]
    fn goodness_weights_adjusted_team_value_difference() {
        let team1 = vec![
            player("RadiantCarry", 1_100, &["1"]),
            player("RadiantMid", 1_000, &["2"]),
            player("RadiantOfflane", 1_000, &["3"]),
            player("RadiantSoft", 1_000, &["4"]),
            player("RadiantHard", 1_000, &["5"]),
        ];
        let team2 = vec![
            player("DireCarry", 1_000, &["1"]),
            player("DireMid", 1_000, &["2"]),
            player("DireOfflane", 1_000, &["3"]),
            player("DireSoft", 1_000, &["4"]),
            player("DireHard", 1_000, &["5"]),
        ];
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_multiplier: 1.0,
            off_role_flat_value_penalty: 0.0,
            off_role_flat_penalty: 0.0,
            role_matchup_delta_weight: 0.0,
            rd_priority_weight: 0.0,
            ..BalancedShuffler::default()
        };

        let (_, _, score) = shuffler
            .score_role_assignments_for_matchup(&team1, &team2, 1, ShuffleConstraints::default())
            .expect("fixed matchup scores");

        approx(score, 570.0);
    }

    #[test]
    fn adjusted_value_weight_changes_borderline_pool_selection() {
        let ratings = [
            1_832, 1_604, 1_380, 392, 2_072, 1_847, 432, 1_273, 888, 1_085, 678,
        ];
        let exclusion_factors = [6, 4, 1, 3, 0, 0, 6, 5, 1, 2, 1];
        let players = ratings
            .into_iter()
            .enumerate()
            .map(|(index, rating)| {
                full_flex_player(
                    format!("Player{index}"),
                    rating,
                    1_000 + i64::try_from(index).expect("small fixture index"),
                )
            })
            .collect::<Vec<_>>();
        let exclusion_counts = players
            .iter()
            .zip(exclusion_factors)
            .map(|(player, factor)| (id(player), f64::from(factor)))
            .collect::<HashMap<_, _>>();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_multiplier: 1.0,
            off_role_flat_value_penalty: 0.0,
            off_role_flat_penalty: 0.0,
            role_matchup_delta_weight: 0.0,
            rd_priority_weight: 0.0,
            rating_spread_multiplier: 0.0,
            ..BalancedShuffler::default()
        };

        let result = shuffler
            .shuffle_from_pool(
                &players,
                PoolOptions {
                    exclusion_counts: Some(&exclusion_counts),
                    ..PoolOptions::default()
                },
            )
            .expect("borderline pool shuffles");

        assert_eq!(
            result
                .excluded
                .iter()
                .map(|player| player.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Player8"]
        );
    }

    #[test]
    fn large_pool_preselection_weights_adjusted_value_difference() {
        let mut players = (0..15)
            .map(|index| full_flex_player(format!("Player{index}"), 1_000, index + 1))
            .collect::<Vec<_>>();
        players[0].mmr = Some(1_100);
        let refs = players.iter().collect::<Vec<_>>();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            rd_priority_weight: 0.0,
            rating_spread_multiplier: 0.0,
            ..BalancedShuffler::default()
        };

        let selection = shuffler.build_pool_selection(
            &refs,
            (0..10).collect(),
            PoolOptions::default(),
            &mut super::ScoringContext::default(),
        );

        approx(selection.preselection_score, -2_662.0);

        let exhaustive = shuffler.build_pool_selection(
            &refs[..13],
            (0..10).collect(),
            PoolOptions::default(),
            &mut super::ScoringContext::default(),
        );
        approx(exhaustive.preselection_score, 0.0);
        approx(exhaustive.combo_penalty, selection.combo_penalty);
    }

    #[test]
    fn doubled_pool_rating_bonus_prefers_higher_total_in_large_pool() {
        let ratings = [
            650, 800, 950, 1_000, 1_275, 1_300, 1_525, 1_650, 1_850, 2_100, 2_125, 2_400, 2_625,
            2_775, 2_825,
        ];
        let players = ratings
            .into_iter()
            .enumerate()
            .map(|(index, rating)| {
                full_flex_player(
                    format!("Player{index}"),
                    rating,
                    i64::try_from(index + 1).expect("fixture index fits"),
                )
            })
            .collect::<Vec<_>>();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_flat_penalty: 0.0,
            role_matchup_delta_weight: 0.0,
            exclusion_penalty_weight: 0.0,
            rd_priority_weight: 0.0,
            recent_match_penalty_weight: 0.0,
            rating_spread_multiplier: 0.1,
            ..BalancedShuffler::default()
        };

        let result = shuffler
            .shuffle_from_pool(&players, PoolOptions::default())
            .expect("large pool shuffles");

        assert_eq!(
            result
                .excluded
                .iter()
                .map(|player| player.mmr.expect("fixture MMR"))
                .collect::<HashSet<_>>(),
            HashSet::from([650, 800, 1_000, 1_275, 1_525])
        );
    }

    #[test]
    fn test_goodness_score_respects_role_matchup_weight() {
        let team1 = vec![
            player("RadiantCarry", 2_000, &["1"]),
            player("RadiantMid", 1_500, &["2"]),
            player("RadiantOfflane", 1_000, &["3"]),
            player("RadiantSoft", 1_000, &["4"]),
            player("RadiantHard", 1_000, &["5"]),
        ];
        let team2 = vec![
            player("DireCarry", 1_400, &["1"]),
            player("DireMid", 1_500, &["2"]),
            player("DireOfflane", 1_900, &["3"]),
            player("DireSoft", 1_000, &["4"]),
            player("DireHard", 1_000, &["5"]),
        ];
        let values = team1
            .iter()
            .chain(&team2)
            .map(|player| player.mmr.expect("fixture MMR") as f64)
            .collect::<Vec<_>>();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_multiplier: 1.0,
            off_role_flat_penalty: 0.0,
            role_matchup_delta_weight: 0.17,
            rd_priority_weight: 0.0,
            ..BalancedShuffler::default()
        };
        let combo_penalty = shuffler.calculate_rating_spread_penalty(&values)
            - BalancedShuffler::calculate_lobby_rating_bonus(&values);
        let matchup = shuffler
            .evaluate_pool_matchup(
                &team1,
                &team2,
                combo_penalty,
                0.0,
                0.0,
                1,
                ShuffleConstraints::default(),
            )
            .expect("fixed role matchup evaluates");
        approx(matchup.total_score, -2_241.0);
    }

    #[test]
    fn test_avoid_opposite_teams_no_penalty() {
        let (team1, team2) = soft_avoid_teams();
        let avoids = [SoftAvoid {
            avoider_discord_id: 1000,
            avoided_discord_id: 1005,
        }];
        assert_eq!(
            BalancedShuffler {
                soft_avoid_penalty: 500.0,
                ..BalancedShuffler::default()
            }
            .calculate_soft_avoid_penalty(&team1, &team2, Some(&avoids), None),
            0.0
        );
    }

    #[test]
    fn test_bidirectional_avoids_additive() {
        let (team1, team2) = soft_avoid_teams();
        let avoids = [
            SoftAvoid {
                avoider_discord_id: 1000,
                avoided_discord_id: 1001,
            },
            SoftAvoid {
                avoider_discord_id: 1001,
                avoided_discord_id: 1000,
            },
        ];
        assert_eq!(
            BalancedShuffler {
                soft_avoid_penalty: 500.0,
                ..BalancedShuffler::default()
            }
            .calculate_soft_avoid_penalty(&team1, &team2, Some(&avoids), None),
            1_000.0
        );
    }

    #[test]
    fn test_multiple_avoids_same_team() {
        let (team1, team2) = soft_avoid_teams();
        let avoids = [
            SoftAvoid {
                avoider_discord_id: 1000,
                avoided_discord_id: 1001,
            },
            SoftAvoid {
                avoider_discord_id: 1002,
                avoided_discord_id: 1003,
            },
        ];
        assert_eq!(
            BalancedShuffler {
                soft_avoid_penalty: 500.0,
                ..BalancedShuffler::default()
            }
            .calculate_soft_avoid_penalty(&team1, &team2, Some(&avoids), None),
            1_000.0
        );
    }

    #[test]
    fn test_mixed_avoids() {
        let (team1, team2) = soft_avoid_teams();
        let avoids = [
            SoftAvoid {
                avoider_discord_id: 1000,
                avoided_discord_id: 1001,
            },
            SoftAvoid {
                avoider_discord_id: 1000,
                avoided_discord_id: 1005,
            },
            SoftAvoid {
                avoider_discord_id: 1005,
                avoided_discord_id: 1006,
            },
        ];
        assert_eq!(
            BalancedShuffler {
                soft_avoid_penalty: 500.0,
                ..BalancedShuffler::default()
            }
            .calculate_soft_avoid_penalty(&team1, &team2, Some(&avoids), None),
            1_000.0
        );
    }

    #[test]
    fn test_shuffle_accepts_avoids_parameter() {
        let players = soft_avoid_players(10);
        let avoids = [SoftAvoid {
            avoider_discord_id: 1000,
            avoided_discord_id: 1001,
        }];
        let (team1, team2) = BalancedShuffler::default()
            .shuffle_with_constraints(
                &players,
                ShuffleConstraints {
                    avoids: Some(&avoids),
                    ..ShuffleConstraints::default()
                },
            )
            .expect("avoid-constrained shuffle succeeds");
        assert_eq!(team1.players.len(), 5);
        assert_eq!(team2.players.len(), 5);
    }

    #[test]
    fn test_shuffle_from_pool_accepts_avoids_parameter() {
        let players = soft_avoid_players(14);
        let avoids = [SoftAvoid {
            avoider_discord_id: 1000,
            avoided_discord_id: 1001,
        }];
        let result = BalancedShuffler::default()
            .shuffle_from_pool(
                &players,
                PoolOptions {
                    constraints: ShuffleConstraints {
                        avoids: Some(&avoids),
                        ..ShuffleConstraints::default()
                    },
                    ..PoolOptions::default()
                },
            )
            .expect("avoid-constrained pool shuffle succeeds");
        assert_eq!(result.team1.players.len(), 5);
        assert_eq!(result.team2.players.len(), 5);
        assert_eq!(result.excluded.len(), 4);
    }

    #[test]
    fn test_avoid_influences_team_selection() {
        let players = soft_avoid_players(10);
        let avoids = [SoftAvoid {
            avoider_discord_id: 1000,
            avoided_discord_id: 1001,
        }];
        let (team1, team2) = BalancedShuffler {
            rd_priority_weight: 0.0,
            soft_avoid_penalty: 10_000.0,
            ..BalancedShuffler::default()
        }
        .shuffle_with_constraints(
            &players,
            ShuffleConstraints {
                avoids: Some(&avoids),
                ..ShuffleConstraints::default()
            },
        )
        .expect("avoid-constrained shuffle succeeds");
        let team1_ids = team1
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        let team2_ids = team2
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        assert!(
            !((team1_ids.contains(&1000) && team1_ids.contains(&1001))
                || (team2_ids.contains(&1000) && team2_ids.contains(&1001)))
        );
    }

    #[test]
    fn test_low_priority_direction_changes_the_selected_split() {
        let mut players = soft_avoid_players(10);
        players[0].glicko_rating = Some(1_600.0);
        players[1].glicko_rating = Some(1_400.0);
        let avoids = [SoftAvoid {
            avoider_discord_id: 1000,
            avoided_discord_id: 1001,
        }];
        let shuffler = BalancedShuffler {
            rd_priority_weight: 0.0,
            // Doubled avoidance must outweigh the 200-rating split at the current parity weight.
            soft_avoid_penalty: 600.0,
            ..BalancedShuffler::default()
        };
        let target_low_priority = HashSet::from([1001]);
        let both_low_priority = HashSet::from([1000, 1001]);
        let (target_team1, _) = shuffler
            .shuffle_with_constraints(
                &players,
                ShuffleConstraints {
                    avoids: Some(&avoids),
                    low_priority_ids: Some(&target_low_priority),
                    ..ShuffleConstraints::default()
                },
            )
            .expect("target-low-priority shuffle succeeds");
        let (both_team1, _) = shuffler
            .shuffle_with_constraints(
                &players,
                ShuffleConstraints {
                    avoids: Some(&avoids),
                    low_priority_ids: Some(&both_low_priority),
                    ..ShuffleConstraints::default()
                },
            )
            .expect("both-low-priority shuffle succeeds");
        let target_team1_ids = target_team1
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        let both_team1_ids = both_team1
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        assert_ne!(
            target_team1_ids.contains(&1000),
            target_team1_ids.contains(&1001)
        );
        assert_eq!(
            both_team1_ids.contains(&1000),
            both_team1_ids.contains(&1001)
        );
    }

    #[test]
    fn test_spread_penalty_calculation() {
        let shuffler = BalancedShuffler {
            use_glicko: false,
            ..BalancedShuffler::default()
        };
        approx(
            shuffler.calculate_rating_spread_penalty(&[1_000.0, 1_500.0, 2_000.0]),
            220.0,
        );
    }

    #[test]
    fn test_spread_penalty_zero_when_equal() {
        let shuffler = BalancedShuffler {
            use_glicko: false,
            ..BalancedShuffler::default()
        };
        assert_eq!(
            shuffler.calculate_rating_spread_penalty(&[1_500.0; 10]),
            0.0
        );
    }

    #[test]
    fn test_spread_penalty_single_player() {
        let shuffler = BalancedShuffler {
            use_glicko: false,
            ..BalancedShuffler::default()
        };
        assert_eq!(shuffler.calculate_rating_spread_penalty(&[1_500.0]), 0.0);
    }

    #[test]
    fn test_spread_penalty_empty() {
        let shuffler = BalancedShuffler {
            use_glicko: false,
            ..BalancedShuffler::default()
        };
        assert_eq!(shuffler.calculate_rating_spread_penalty(&[]), 0.0);
    }

    #[test]
    fn test_custom_multiplier() {
        let shuffler = BalancedShuffler {
            use_glicko: false,
            rating_spread_multiplier: 0.2,
            ..BalancedShuffler::default()
        };
        approx(
            shuffler.calculate_rating_spread_penalty(&[1_000.0, 2_000.0]),
            200.0,
        );
    }

    #[test]
    fn test_default_multiplier_from_config() {
        let shuffler = BalancedShuffler {
            use_glicko: false,
            ..BalancedShuffler::default()
        };
        assert_eq!(shuffler.rating_spread_multiplier, 0.22);
    }

    #[test]
    fn test_pool_shuffle_penalizes_outlier() {
        let mut players: Vec<Player> = (0..11)
            .map(|index| Player {
                mmr: Some(1_400 + index * 20),
                preferred_roles: role_list(&["1"]),
                discord_id: Some(100 + index),
                ..Player::new(format!("Close{index}"))
            })
            .collect();
        players.push(Player {
            mmr: Some(3_000),
            preferred_roles: role_list(&["1"]),
            discord_id: Some(200),
            ..Player::new("Outlier")
        });

        let result = BalancedShuffler {
            use_glicko: false,
            rating_spread_multiplier: 1.0,
            ..BalancedShuffler::default()
        }
        .shuffle_from_pool(&players, PoolOptions::default())
        .expect("pool shuffle succeeds");
        assert!(
            result
                .excluded
                .iter()
                .any(|player| player.discord_id == Some(200))
        );
    }

    fn package_players(count: usize, rating: i64) -> Vec<Player> {
        (0..count)
            .map(|index| Player {
                mmr: Some(rating),
                glicko_rating: Some(rating as f64),
                preferred_roles: role_list(&["3"]),
                discord_id: Some(100 + index as i64),
                ..Player::new(format!("Player{index}"))
            })
            .collect()
    }

    fn package_team_ids() -> (HashSet<i64>, HashSet<i64>) {
        (
            HashSet::from([100, 101, 102, 103, 104]),
            HashSet::from([105, 106, 107, 108, 109]),
        )
    }

    #[test]
    fn test_package_deal_penalty_when_separated() {
        let (team1_ids, team2_ids) = package_team_ids();
        let deals = [PackageDeal {
            buyer_discord_id: 100,
            partner_discord_id: 105,
        }];
        let shuffler = BalancedShuffler::default();
        assert_eq!(
            shuffler.calculate_package_deal_penalty(&team1_ids, &team2_ids, Some(&deals), None,),
            120.0
        );
    }

    #[test]
    fn test_only_low_priority_buyer_gets_half_strength() {
        let (team1_ids, team2_ids) = package_team_ids();
        let deals = [PackageDeal {
            buyer_discord_id: 100,
            partner_discord_id: 105,
        }];
        let buyer_low_priority = HashSet::from([100]);
        let partner_low_priority = HashSet::from([105]);
        let shuffler = BalancedShuffler {
            package_deal_penalty: 100.0,
            package_deal_split_penalty: 80.0,
            ..BalancedShuffler::default()
        };
        assert_eq!(
            shuffler.calculate_package_deal_penalty(
                &team1_ids,
                &team2_ids,
                Some(&deals),
                Some(&buyer_low_priority),
            ),
            50.0
        );
        assert_eq!(
            shuffler.calculate_package_deal_penalty(
                &team1_ids,
                &team2_ids,
                Some(&deals),
                Some(&partner_low_priority),
            ),
            100.0
        );
        assert_eq!(
            shuffler.calculate_package_deal_split_penalty(
                &HashSet::from([100]),
                &HashSet::from([105]),
                Some(&deals),
                Some(&buyer_low_priority),
            ),
            40.0
        );
        assert_eq!(
            shuffler.calculate_package_deal_split_penalty(
                &HashSet::from([100]),
                &HashSet::from([105]),
                Some(&deals),
                Some(&partner_low_priority),
            ),
            80.0
        );
    }

    #[test]
    fn test_no_penalty_when_together() {
        let (team1_ids, team2_ids) = package_team_ids();
        let deals = [PackageDeal {
            buyer_discord_id: 100,
            partner_discord_id: 101,
        }];
        assert_eq!(
            BalancedShuffler::default().calculate_package_deal_penalty(
                &team1_ids,
                &team2_ids,
                Some(&deals),
                None,
            ),
            0.0
        );
    }

    #[test]
    fn test_multiple_deals_penalty_stacks() {
        let (team1_ids, team2_ids) = package_team_ids();
        let deals = [
            PackageDeal {
                buyer_discord_id: 100,
                partner_discord_id: 105,
            },
            PackageDeal {
                buyer_discord_id: 101,
                partner_discord_id: 106,
            },
        ];
        let shuffler = BalancedShuffler::default();
        assert_eq!(
            shuffler.calculate_package_deal_penalty(&team1_ids, &team2_ids, Some(&deals), None,),
            2.0 * shuffler.package_deal_penalty
        );
    }

    #[test]
    fn test_bidirectional_deals_stack() {
        let (team1_ids, team2_ids) = package_team_ids();
        let deals = [
            PackageDeal {
                buyer_discord_id: 100,
                partner_discord_id: 105,
            },
            PackageDeal {
                buyer_discord_id: 105,
                partner_discord_id: 100,
            },
        ];
        let shuffler = BalancedShuffler::default();
        assert_eq!(
            shuffler.calculate_package_deal_penalty(&team1_ids, &team2_ids, Some(&deals), None,),
            2.0 * shuffler.package_deal_penalty
        );
    }

    #[test]
    fn test_no_deals_no_penalty() {
        let (team1_ids, team2_ids) = package_team_ids();
        let shuffler = BalancedShuffler::default();
        assert_eq!(
            shuffler.calculate_package_deal_penalty(&team1_ids, &team2_ids, Some(&[]), None,),
            0.0
        );
        assert_eq!(
            shuffler.calculate_package_deal_penalty(&team1_ids, &team2_ids, None, None),
            0.0
        );
    }

    #[test]
    fn test_shuffle_respects_package_deals() {
        let players = package_players(10, 4_000);
        let deals = [PackageDeal {
            buyer_discord_id: 100,
            partner_discord_id: 105,
        }];
        let (team1, team2) = BalancedShuffler {
            package_deal_penalty: 10_000.0,
            ..BalancedShuffler::default()
        }
        .shuffle_with_constraints(
            &players,
            ShuffleConstraints {
                deals: Some(&deals),
                ..ShuffleConstraints::default()
            },
        )
        .expect("deal-constrained shuffle succeeds");
        let team1_ids: HashSet<i64> = team1
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect();
        let team2_ids: HashSet<i64> = team2
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect();
        assert!(
            (team1_ids.contains(&100) && team1_ids.contains(&105))
                || (team2_ids.contains(&100) && team2_ids.contains(&105))
        );
    }

    #[test]
    fn test_package_deal_penalty_customizable() {
        assert_eq!(
            BalancedShuffler {
                package_deal_penalty: 999.0,
                ..BalancedShuffler::default()
            }
            .package_deal_penalty,
            999.0
        );
    }

    #[test]
    fn test_package_deal_vs_soft_avoid_independence() {
        let (team1_ids, team2_ids) = package_team_ids();
        let deals = [PackageDeal {
            buyer_discord_id: 100,
            partner_discord_id: 105,
        }];
        let avoids = [SoftAvoid {
            avoider_discord_id: 100,
            avoided_discord_id: 101,
        }];
        let shuffler = BalancedShuffler::default();
        let deal_penalty =
            shuffler.calculate_package_deal_penalty(&team1_ids, &team2_ids, Some(&deals), None);
        let avoid_penalty =
            shuffler.calculate_soft_avoid_penalty(&team1_ids, &team2_ids, Some(&avoids), None);
        assert_eq!(deal_penalty, shuffler.package_deal_penalty);
        assert_eq!(avoid_penalty, shuffler.soft_avoid_penalty);
        assert_ne!(deal_penalty, avoid_penalty);
    }

    #[test]
    fn test_pool_shuffle_with_deals() {
        let players = package_players(11, 4_000);
        let deals = [PackageDeal {
            buyer_discord_id: 100,
            partner_discord_id: 105,
        }];
        let result = BalancedShuffler {
            package_deal_penalty: 5_000.0,
            package_deal_split_penalty: 5_000.0,
            ..BalancedShuffler::default()
        }
        .shuffle_from_pool(
            &players,
            PoolOptions {
                constraints: ShuffleConstraints {
                    deals: Some(&deals),
                    ..ShuffleConstraints::default()
                },
                ..PoolOptions::default()
            },
        )
        .expect("deal-constrained pool shuffle succeeds");
        let team1_ids: HashSet<i64> = result
            .team1
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect();
        let team2_ids: HashSet<i64> = result
            .team2
            .players
            .iter()
            .filter_map(|player| player.discord_id)
            .collect();
        let included: HashSet<i64> = team1_ids.union(&team2_ids).copied().collect();
        assert!(included.contains(&100) && included.contains(&105));
        assert!(
            (team1_ids.contains(&100) && team1_ids.contains(&105))
                || (team2_ids.contains(&100) && team2_ids.contains(&105))
        );
    }

    #[test]
    fn test_branch_bound_respects_split_penalty() {
        let players = package_players(14, 2_000);
        let deals = [PackageDeal {
            buyer_discord_id: 100,
            partner_discord_id: 110,
        }];
        let shuffler = BalancedShuffler {
            package_deal_split_penalty: 5_000.0,
            ..BalancedShuffler::default()
        };
        let result = shuffler
            .shuffle_branch_bound(
                &players,
                PoolOptions {
                    constraints: ShuffleConstraints {
                        deals: Some(&deals),
                        ..ShuffleConstraints::default()
                    },
                    ..PoolOptions::default()
                },
                BranchSearchOptions {
                    initial_upper_bound: Some(f64::INFINITY),
                    ..BranchSearchOptions::default()
                },
            )
            .expect("deal-constrained branch search succeeds");
        let included = selected_ids(&result);
        let excluded: HashSet<i64> = result
            .excluded
            .iter()
            .filter_map(|player| player.discord_id)
            .collect();
        assert!(
            (included.contains(&100) && included.contains(&110))
                || (excluded.contains(&100) && excluded.contains(&110))
        );
        assert!(shuffler.diagnostics().constraint_penalty_calls > 0);
    }

    #[test]
    fn test_greedy_shuffle_includes_split_penalty() {
        let players = package_players(14, 2_000);
        let deals = [PackageDeal {
            buyer_discord_id: 100,
            partner_discord_id: 113,
        }];
        let shuffler = BalancedShuffler {
            package_deal_split_penalty: 1_000.0,
            ..BalancedShuffler::default()
        };
        let with_deal = shuffler
            .greedy_shuffle(
                &players,
                PoolOptions {
                    constraints: ShuffleConstraints {
                        deals: Some(&deals),
                        ..ShuffleConstraints::default()
                    },
                    ..PoolOptions::default()
                },
            )
            .expect("deal-constrained greedy shuffle succeeds");
        let without_deal = shuffler
            .greedy_shuffle(&players, PoolOptions::default())
            .expect("unconstrained greedy shuffle succeeds");
        let included = selected_ids(&PoolResult {
            team1: with_deal.team1.clone(),
            team2: with_deal.team2.clone(),
            excluded: with_deal.excluded.clone(),
            score: with_deal.score,
            team1_value: 0.0,
            team2_value: 0.0,
        });
        let excluded: HashSet<i64> = with_deal
            .excluded
            .iter()
            .filter_map(|player| player.discord_id)
            .collect();
        assert_ne!(included.contains(&100), included.contains(&113));
        assert_ne!(excluded.contains(&100), excluded.contains(&113));
        approx(
            with_deal.score - without_deal.score,
            shuffler.package_deal_split_penalty,
        );
    }

    fn package_split_ids() -> (HashSet<i64>, HashSet<i64>) {
        (
            HashSet::from([100, 101, 102, 103, 104, 105, 106, 107, 108, 109]),
            HashSet::from([110, 111, 112, 113]),
        )
    }

    #[test]
    fn test_split_penalty_when_one_excluded() {
        let (selected, excluded) = package_split_ids();
        let deals = [PackageDeal {
            buyer_discord_id: 100,
            partner_discord_id: 110,
        }];
        let shuffler = BalancedShuffler::default();
        assert_eq!(
            shuffler
                .calculate_package_deal_split_penalty(&selected, &excluded, Some(&deals), None,),
            120.0
        );
    }

    #[test]
    fn test_package_deal_split_adds_configured_penalty() {
        let players = package_players(14, 2_000);
        let deals = [PackageDeal {
            buyer_discord_id: 100,
            partner_discord_id: 113,
        }];
        let shuffler = BalancedShuffler::default();
        let with_deal = shuffler
            .greedy_shuffle(
                &players,
                PoolOptions {
                    constraints: ShuffleConstraints {
                        deals: Some(&deals),
                        ..ShuffleConstraints::default()
                    },
                    ..PoolOptions::default()
                },
            )
            .expect("package-deal split scoring succeeds");
        let without_deal = shuffler
            .greedy_shuffle(&players, PoolOptions::default())
            .expect("baseline split scoring succeeds");
        let included = selected_ids(&PoolResult {
            team1: with_deal.team1.clone(),
            team2: with_deal.team2.clone(),
            excluded: with_deal.excluded.clone(),
            score: with_deal.score,
            team1_value: 0.0,
            team2_value: 0.0,
        });
        let excluded = with_deal
            .excluded
            .iter()
            .filter_map(|player| player.discord_id)
            .collect::<HashSet<_>>();
        assert_ne!(included.contains(&100), included.contains(&113));
        assert_ne!(excluded.contains(&100), excluded.contains(&113));
        approx(
            with_deal.score - without_deal.score,
            BalancedShuffler::default().package_deal_split_penalty,
        );
    }

    #[test]
    fn test_no_split_penalty_when_both_selected() {
        let (selected, excluded) = package_split_ids();
        let deals = [PackageDeal {
            buyer_discord_id: 100,
            partner_discord_id: 101,
        }];
        assert_eq!(
            BalancedShuffler::default().calculate_package_deal_split_penalty(
                &selected,
                &excluded,
                Some(&deals),
                None,
            ),
            0.0
        );
    }

    #[test]
    fn test_no_split_penalty_when_both_excluded() {
        let (selected, excluded) = package_split_ids();
        let deals = [PackageDeal {
            buyer_discord_id: 110,
            partner_discord_id: 111,
        }];
        assert_eq!(
            BalancedShuffler::default().calculate_package_deal_split_penalty(
                &selected,
                &excluded,
                Some(&deals),
                None,
            ),
            0.0
        );
    }

    #[test]
    fn test_multiple_splits_stack() {
        let (selected, excluded) = package_split_ids();
        let deals = [
            PackageDeal {
                buyer_discord_id: 100,
                partner_discord_id: 110,
            },
            PackageDeal {
                buyer_discord_id: 101,
                partner_discord_id: 111,
            },
        ];
        let shuffler = BalancedShuffler::default();
        assert_eq!(
            shuffler
                .calculate_package_deal_split_penalty(&selected, &excluded, Some(&deals), None,),
            2.0 * shuffler.package_deal_split_penalty
        );
    }

    #[test]
    fn test_reverse_split_direction() {
        let (selected, excluded) = package_split_ids();
        let deals = [PackageDeal {
            buyer_discord_id: 110,
            partner_discord_id: 100,
        }];
        let shuffler = BalancedShuffler::default();
        assert_eq!(
            shuffler
                .calculate_package_deal_split_penalty(&selected, &excluded, Some(&deals), None,),
            shuffler.package_deal_split_penalty
        );
    }

    #[test]
    fn test_no_deals_no_split_penalty() {
        let (selected, excluded) = package_split_ids();
        let shuffler = BalancedShuffler::default();
        assert_eq!(
            shuffler.calculate_package_deal_split_penalty(&selected, &excluded, Some(&[]), None,),
            0.0
        );
        assert_eq!(
            shuffler.calculate_package_deal_split_penalty(&selected, &excluded, None, None),
            0.0
        );
    }

    #[test]
    fn test_split_penalty_customizable() {
        assert_eq!(
            BalancedShuffler {
                package_deal_split_penalty: 888.0,
                ..BalancedShuffler::default()
            }
            .package_deal_split_penalty,
            888.0
        );
    }

    #[test]
    fn test_pool_shuffle_prefers_keeping_deals_together() {
        let players: Vec<Player> = (0..12)
            .map(|index| {
                let rating = if index < 5 {
                    2_500
                } else if index < 7 {
                    2_000
                } else {
                    1_500
                };
                Player {
                    mmr: Some(rating),
                    glicko_rating: Some(rating as f64),
                    preferred_roles: role_list(&["3"]),
                    discord_id: Some(100 + index),
                    ..Player::new(format!("Player{index}"))
                }
            })
            .collect();
        let deals = [PackageDeal {
            buyer_discord_id: 105,
            partner_discord_id: 106,
        }];
        let result = BalancedShuffler {
            package_deal_split_penalty: 5_000.0,
            ..BalancedShuffler::default()
        }
        .shuffle_from_pool(
            &players,
            PoolOptions {
                constraints: ShuffleConstraints {
                    deals: Some(&deals),
                    ..ShuffleConstraints::default()
                },
                ..PoolOptions::default()
            },
        )
        .expect("deal-constrained pool shuffle succeeds");
        let included = selected_ids(&result);
        let excluded: HashSet<i64> = result
            .excluded
            .iter()
            .filter_map(|player| player.discord_id)
            .collect();
        assert!(
            (included.contains(&105) && included.contains(&106))
                || (excluded.contains(&105) && excluded.contains(&106))
        );
    }

    #[test]
    fn test_pool_shuffle_prefers_excluding_low_priority_player() {
        let players: Vec<Player> = (0..11)
            .map(|index| full_flex_player(format!("Player{index}"), 3_000, 100 + index))
            .collect();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            exclusion_penalty_weight: 0.0,
            recent_match_penalty_weight: 0.0,
            rating_spread_multiplier: 0.1,
            rd_priority_weight: 0.0,
            ..BalancedShuffler::default()
        };
        let low_priority = HashSet::from([100]);
        let options = PoolOptions {
            constraints: ShuffleConstraints {
                low_priority_ids: Some(&low_priority),
                ..ShuffleConstraints::default()
            },
            sampling_seed: 0,
            ..PoolOptions::default()
        };
        let result = shuffler
            .shuffle_from_pool(&players, options)
            .expect("pool shuffle succeeds");
        assert_eq!(
            result
                .excluded
                .iter()
                .filter_map(|player| player.discord_id)
                .collect::<HashSet<_>>(),
            HashSet::from([100])
        );
    }

    fn assert_long_waiter_selected(player_count: usize, long_waiter_id: i64) {
        let players: Vec<Player> = (0..player_count)
            .map(|index| full_flex_player(format!("Player{index}"), 1_500, 100 + index as i64))
            .collect();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            exclusion_penalty_weight: 72.0,
            recent_match_penalty_weight: 0.0,
            rd_priority_weight: 0.0,
            ..BalancedShuffler::default()
        };
        // Everyone else has half a point of exclusion credit (36 points).
        // At 1.4 per minute the waiter overtakes them between 25 and 26 minutes.
        let exclusions = players
            .iter()
            .map(id)
            .filter(|id| *id != long_waiter_id)
            .map(|id| (id, 0.5))
            .collect::<HashMap<_, _>>();
        for (minutes, selected) in [(25, false), (26, true)] {
            let waits = HashMap::from([(long_waiter_id, minutes)]);
            let result = shuffler
                .shuffle_from_pool(
                    &players,
                    PoolOptions {
                        exclusion_counts: Some(&exclusions),
                        lobby_wait_minutes: Some(&waits),
                        ..PoolOptions::default()
                    },
                )
                .expect("pool shuffle succeeds");
            assert_eq!(selected_ids(&result).contains(&long_waiter_id), selected);
        }
    }

    #[test]
    fn test_pool_shuffle_includes_player_with_longer_lobby_wait_11_109() {
        assert_long_waiter_selected(11, 109);
    }

    #[test]
    fn test_pool_shuffle_includes_player_with_longer_lobby_wait_14_100() {
        assert_long_waiter_selected(14, 100);
    }

    #[test]
    fn test_cached_role_assignments_reuse_immutable_cache_value() {
        let players: Vec<Player> = (0..5)
            .map(|index| {
                player(
                    format!("Player{index}"),
                    0,
                    &[match index {
                        0 => "1",
                        1 => "2",
                        2 => "3",
                        3 => "4",
                        _ => "5",
                    }],
                )
            })
            .collect();
        let expected = Arc::new(vec![default_role_assignment()]);
        let provider = Arc::new(RecordingProvider {
            calls: Mutex::new(Vec::new()),
            value: Arc::clone(&expected),
        });
        let shuffler = BalancedShuffler::default().with_role_assignment_provider(provider.clone());
        let refs: Vec<&Player> = players.iter().collect();
        let first = shuffler.cached_role_assignments(&refs);
        let second = shuffler.cached_role_assignments(&refs);
        assert!(Arc::ptr_eq(&first, &expected));
        assert!(Arc::ptr_eq(&second, &expected));
        let calls = provider.calls.lock().expect("recording provider mutex");
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0],
            vec![
                vec!["1".to_owned()],
                vec!["2".to_owned()],
                vec!["3".to_owned()],
                vec!["4".to_owned()],
                vec!["5".to_owned()],
            ]
        );
        assert_eq!(calls[0], calls[1]);
    }

    #[test]
    fn test_pool_rating_bonus_keeps_high_rating_outlier() {
        let ratings = [
            1_000.0, 1_400.0, 1_450.0, 1_475.0, 1_500.0, 1_525.0, 1_550.0, 1_575.0, 1_600.0,
            1_650.0, 2_200.0,
        ];
        let players: Vec<Player> = ratings
            .into_iter()
            .enumerate()
            .map(|(index, rating)| Player {
                discord_id: Some(index as i64 + 1),
                glicko_rating: Some(rating),
                preferred_roles: role_list(&["1", "2", "3", "4", "5"]),
                ..Player::new(format!("Player{index}"))
            })
            .collect();
        let shuffler = BalancedShuffler {
            off_role_flat_penalty: 0.0,
            role_matchup_delta_weight: 0.0,
            exclusion_penalty_weight: 0.0,
            rd_priority_weight: 0.0,
            recent_match_penalty_weight: 0.0,
            rating_spread_multiplier: 0.1,
            ..BalancedShuffler::default()
        };
        let result = shuffler
            .shuffle_from_pool(&players, PoolOptions::default())
            .expect("pool shuffle succeeds");
        assert_eq!(result.excluded.len(), 1);
        assert_eq!(result.excluded[0].glicko_rating, Some(1_475.0));
    }

    #[test]
    fn stronger_pool_rating_bonus_excludes_borderline_low_rating_player() {
        let ratings = [
            800.0, 875.0, 950.0, 1_400.0, 1_450.0, 1_525.0, 1_550.0, 1_675.0, 2_075.0, 2_225.0,
            2_375.0,
        ];
        let players = ratings
            .into_iter()
            .enumerate()
            .map(|(index, rating)| Player {
                discord_id: Some(index as i64 + 1),
                glicko_rating: Some(rating),
                preferred_roles: role_list(&["1", "2", "3", "4", "5"]),
                ..Player::new(format!("Player{index}"))
            })
            .collect::<Vec<_>>();
        let shuffler = BalancedShuffler {
            off_role_flat_penalty: 0.0,
            role_matchup_delta_weight: 0.0,
            exclusion_penalty_weight: 0.0,
            rd_priority_weight: 0.0,
            recent_match_penalty_weight: 0.0,
            rating_spread_multiplier: 0.1,
            ..BalancedShuffler::default()
        };

        let result = shuffler
            .shuffle_from_pool(&players, PoolOptions::default())
            .expect("pool shuffle succeeds");

        assert_eq!(result.excluded.len(), 1);
        assert_eq!(result.excluded[0].glicko_rating, Some(875.0));
    }

    #[test]
    fn test_shuffle_evaluates_duplicate_display_names_by_identity() {
        let players: Vec<Player> = (0..10)
            .map(|index| Player {
                mmr: Some(1_500 + index),
                discord_id: Some(index + 1),
                ..Player::new("SameName")
            })
            .collect();
        let shuffler = configured_mmr_shuffler();
        shuffler.shuffle(&players).expect("shuffle succeeds");
        let diagnostics = shuffler.diagnostics();
        assert_eq!(diagnostics.fixed_splits_evaluated, 126);
        let unique: HashSet<Vec<usize>> = diagnostics.fixed_team1_keys.iter().cloned().collect();
        assert_eq!(unique.len(), 126);
        let first_key = std::ptr::from_ref(&players[0]).addr();
        assert!(
            diagnostics
                .fixed_team1_keys
                .iter()
                .all(|split| split.contains(&first_key))
        );
    }

    #[test]
    fn test_rd_priority_bonus_scales_with_sum() {
        let players = [
            Player {
                mmr: Some(1_500),
                glicko_rd: Some(200.0),
                ..Player::new("HighRD")
            },
            Player {
                mmr: Some(1_500),
                glicko_rd: Some(50.0),
                ..Player::new("MidRD")
            },
        ];
        let refs: Vec<&Player> = players.iter().collect();
        let shuffler = BalancedShuffler {
            rd_priority_weight: 0.1,
            ..BalancedShuffler::default()
        };
        approx(shuffler.calculate_rd_priority(&refs), 25.0);
    }

    #[test]
    fn test_shuffle_reuses_rd_priority_for_same_player_selection() {
        let players: Vec<Player> = (0..10)
            .map(|index| Player {
                discord_id: Some(index + 1),
                glicko_rating: Some(1_300.0 + index as f64 * 40.0),
                glicko_rd: Some(75.0 + index as f64),
                preferred_roles: role_list(&["1", "2", "3", "4", "5"]),
                ..Player::new(format!("Player{index}"))
            })
            .collect();
        let shuffler = BalancedShuffler {
            rd_priority_weight: 0.137,
            ..BalancedShuffler::default()
        };
        shuffler.shuffle(&players).expect("shuffle succeeds");
        assert_eq!(shuffler.diagnostics().rd_priority_calls, 1);
    }

    #[test]
    fn test_rd_priority_favors_high_rd_players_in_pool() {
        let mut players: Vec<Player> = (0..10)
            .map(|index| Player {
                mmr: Some(1_500),
                glicko_rating: Some(1_500.0),
                glicko_rd: Some(50.0),
                discord_id: Some(index + 1),
                ..Player::new(format!("Active{index}"))
            })
            .collect();
        players.push(Player {
            mmr: Some(1_500),
            glicko_rating: Some(1_500.0),
            glicko_rd: Some(350.0),
            discord_id: Some(11),
            ..Player::new("HighRD")
        });
        let shuffler = BalancedShuffler {
            rd_priority_weight: 1.0,
            ..BalancedShuffler::default()
        };
        let result = shuffler
            .shuffle_from_pool(&players, PoolOptions::default())
            .expect("pool shuffle succeeds");
        assert!(
            result
                .team1
                .players
                .iter()
                .chain(&result.team2.players)
                .any(|player| player.name == "HighRD")
        );
        assert!(result.excluded.iter().all(|player| player.name != "HighRD"));
    }

    #[test]
    fn test_shuffle_wrong_number_of_players() {
        let players: Vec<Player> = (0..9)
            .map(|index| player(format!("Player{index}"), 1_500, &[]))
            .collect();
        assert!(BalancedShuffler::default().shuffle(&players).is_err());
    }

    #[test]
    fn test_shuffle_balanced_teams() {
        let players: Vec<Player> = (0..10)
            .map(|index| player(format!("P{}", index + 1), 2_000 - index * 100, &[]))
            .collect();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_flat_penalty: 50.0,
            ..BalancedShuffler::default()
        };
        let (team1, team2) = shuffler.shuffle(&players).expect("shuffle succeeds");
        assert_eq!(team1.players.len(), 5);
        assert_eq!(team2.players.len(), 5);
        let all_names: HashSet<String> = team1
            .players
            .iter()
            .chain(&team2.players)
            .map(|player| player.name.clone())
            .collect();
        assert_eq!(all_names, names(&players));
        let value_diff = team_value(&shuffler, &team1) - team_value(&shuffler, &team2);
        assert!(value_diff.abs() <= 100.0);
    }

    #[test]
    fn test_shuffle_with_roles() {
        let players: Vec<Player> = (0..10)
            .map(|index| {
                let role = ["1", "2", "3", "4", "5"][index % 5];
                player(
                    format!("P{}", index + 1),
                    2_000 - index as i64 * 100,
                    &[role],
                )
            })
            .collect();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_flat_penalty: 50.0,
            ..BalancedShuffler::default()
        };
        let (team1, team2) = shuffler.shuffle(&players).expect("shuffle succeeds");
        assert_eq!(team1.role_assignments.as_ref().map(Vec::len), Some(5));
        assert_eq!(team2.role_assignments.as_ref().map(Vec::len), Some(5));
    }

    fn assert_pool_size(pool_size: usize) {
        let players: Vec<Player> = (0..pool_size)
            .map(|index| player(format!("Player{index}"), 1_500 + index as i64 * 10, &[]))
            .collect();
        let result = BalancedShuffler {
            use_glicko: false,
            off_role_flat_penalty: 50.0,
            ..BalancedShuffler::default()
        }
        .shuffle_from_pool(&players, PoolOptions::default())
        .expect("pool shuffle succeeds");
        assert_eq!(result.team1.players.len(), 5);
        assert_eq!(result.team2.players.len(), 5);
        assert_eq!(result.excluded.len(), pool_size - 10);
        let all: HashSet<String> = result
            .team1
            .players
            .iter()
            .chain(&result.team2.players)
            .chain(&result.excluded)
            .map(|player| player.name.clone())
            .collect();
        assert_eq!(all, names(&players));
    }

    #[test]
    fn test_shuffle_from_pool_12() {
        assert_pool_size(12);
    }

    #[test]
    fn test_shuffle_from_pool_13() {
        assert_pool_size(13);
    }

    #[test]
    fn test_large_pool_bounds_full_role_matchup_evaluations() {
        let roles = [
            &["1"][..],
            &["2"][..],
            &["3"][..],
            &["3"][..],
            &["4"][..],
            &["5"][..],
            &["1", "2"][..],
            &["3", "4"][..],
            &["4", "5"][..],
        ];
        let players: Vec<Player> = (0..20)
            .map(|index| Player {
                discord_id: Some(1_000 + index),
                mmr: Some(1_500 + index * 40),
                glicko_rating: Some(1_500.0 + index as f64 * 20.0),
                glicko_rd: Some(50.0 + index as f64),
                preferred_roles: role_list(roles[index as usize % roles.len()]),
                ..Player::new(format!("Player{index}"))
            })
            .collect();
        let shuffler = BalancedShuffler::default();
        let result = shuffler
            .shuffle_from_pool(
                &players,
                PoolOptions {
                    sampling_seed: 42,
                    ..PoolOptions::default()
                },
            )
            .expect("large pool shuffle succeeds");
        assert_eq!(result.team1.players.len(), 5);
        assert_eq!(result.team2.players.len(), 5);
        assert_eq!(result.excluded.len(), 10);
        assert!(shuffler.diagnostics().pool_matchups_evaluated <= 4_000);
    }

    #[test]
    fn test_pool_candidates_rank_by_numbers_then_signature() {
        let signature = |name: &str| PoolSignature(vec![name.to_owned()], Vec::new(), Vec::new());
        let (early, late) = (signature("a"), signature("z"));
        let best = (20.0, 10.0, 2);
        let better = |candidate, name: &PoolSignature, best_name: &PoolSignature| {
            super::pool_candidate_is_better(candidate, name, best, Some(best_name))
        };

        assert!(better((10.0, 99.0, 9), &late, &early));
        assert!(better((20.0, 9.0, 9), &late, &early));
        assert!(better((20.0, 10.0, 1), &late, &early));
        assert!(!better((30.0, 0.0, 0), &early, &late));
        assert!(better(best, &early, &late));
        assert!(!better(best, &late, &early));
        assert!(super::pool_candidate_is_better(best, &late, best, None));
    }

    #[test]
    fn test_shuffle_from_pool_less_than_10() {
        let players: Vec<Player> = (0..9)
            .map(|index| player(format!("Player{index}"), 1_500, &[]))
            .collect();
        assert!(
            BalancedShuffler::default()
                .shuffle_from_pool(&players, PoolOptions::default())
                .is_err()
        );
    }

    #[test]
    fn test_off_role_penalty_applied() {
        let mut players = vec![
            player("CarryA", 900, &["1"]),
            player("CarryB", 1_100, &["1"]),
        ];
        for (index, role) in ["2", "2", "3", "3", "4", "4", "5", "5"]
            .into_iter()
            .enumerate()
        {
            players.push(player(format!("Filler{index}"), 1_000, &[role]));
        }
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_flat_penalty: 1_000.0,
            role_matchup_delta_weight: 0.0,
            ..BalancedShuffler::default()
        };
        let (team1, team2) = shuffler.shuffle(&players).expect("shuffle succeeds");
        assert_eq!(off_role_count(&team1) + off_role_count(&team2), 0);
    }

    #[test]
    fn test_higher_off_role_goodness_prefers_lower_off_role_roster() {
        let configured_shuffler = |off_role_flat_penalty| {
            let mut shuffler = BalancedShuffler {
                use_glicko: false,
                off_role_multiplier: 1.0,
                off_role_flat_value_penalty: 0.0,
                role_matchup_delta_weight: 0.0,
                exclusion_penalty_weight: 0.0,
                rd_priority_weight: 0.0,
                recent_match_penalty_weight: 0.0,
                rating_spread_multiplier: 1e-9,
                ..BalancedShuffler::default()
            };
            if let Some(value) = off_role_flat_penalty {
                shuffler.off_role_flat_penalty = value;
            }
            shuffler.with_tie_breaker(Arc::new(|_| 0))
        };
        let fixture = [
            (3_685, "1"),
            (5_667, "1"),
            (1_791, "1"),
            (5_477, "2"),
            (5_187, "2"),
            (2_118, "3"),
            (1_377, "3"),
            (4_628, "4"),
            (2_244, "4"),
            (1_270, "5"),
            (5_644, "5"),
        ];
        let players = fixture
            .into_iter()
            .enumerate()
            .map(|(index, (mmr, role))| Player {
                discord_id: Some(i64::try_from(index + 1).expect("fixture index fits")),
                ..player(format!("Player{index}"), mmr, &[role])
            })
            .collect::<Vec<_>>();
        let previous = configured_shuffler(Some(550.0))
            .shuffle_from_pool(&players, PoolOptions::default())
            .expect("550-point pool shuffle");
        // The stronger team-delta weight needs a larger off-role penalty to favor this roster.
        let actual = configured_shuffler(Some(3_000.0))
            .shuffle_from_pool(&players, PoolOptions::default())
            .expect("3000-point pool shuffle");
        let excluded_ids = |result: &PoolResult| {
            result
                .excluded
                .iter()
                .filter_map(|player| player.discord_id)
                .collect::<HashSet<_>>()
        };
        let off_roles =
            |result: &PoolResult| off_role_count(&result.team1) + off_role_count(&result.team2);

        assert_eq!(excluded_ids(&previous), HashSet::from([10]));
        assert_eq!(off_roles(&previous), 1);
        assert_eq!(excluded_ids(&actual), HashSet::from([3]));
        assert_eq!(
            off_roles(&actual),
            0,
            "a 3000-point penalty should prefer the lower-off-role roster"
        );
    }

    #[test]
    fn test_role_assignments_consider_matchup_delta() {
        let team1 = [
            player("HighMid", 1_791, &["2", "1", "5"]),
            player("FlexMid", 1_409, &["1", "2", "3", "4", "5"]),
            player("Offlane", 1_560, &["3"]),
            player("Soft", 1_464, &["4"]),
            player("Hard", 1_791, &["5"]),
        ];
        let team2 = [
            player("DireCarry", 1_837, &["1"]),
            player("DireMid", 1_973, &["2"]),
            player("DireOfflane", 1_462, &["3"]),
            player("DireSoft", 1_234, &["4"]),
            player("DireHard", 1_070, &["5"]),
        ];
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_multiplier: 1.0,
            ..BalancedShuffler::default()
        };
        let (roles, _, _) = shuffler
            .score_role_assignments_for_matchup(&team1, &team2, 20, no_rating_constraints())
            .expect("score succeeds");
        let roles = roles.expect("assignment selected");
        assert_eq!(roles[0], "2");
        assert_ne!(roles[1], "2");
    }

    #[test]
    fn test_shuffle_from_pool_with_exclusion_counts() {
        let players: Vec<Player> = (0..11)
            .map(|index| full_flex_player(format!("Player{index}"), 1_500, index + 1))
            .collect();
        let mut counts: HashMap<i64, f64> =
            players.iter().map(|player| (id(player), 5.0)).collect();
        counts.insert(id(&players[0]), 0.0);
        let shuffler = BalancedShuffler {
            use_glicko: false,
            exclusion_penalty_weight: 500.0,
            ..BalancedShuffler::default()
        };
        let result = shuffler
            .shuffle_from_pool(
                &players,
                PoolOptions {
                    exclusion_counts: Some(&counts),
                    ..PoolOptions::default()
                },
            )
            .expect("pool shuffle succeeds");
        assert_eq!(
            result
                .excluded
                .iter()
                .map(|player| player.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Player0"]
        );
    }

    #[test]
    fn test_pool_penalties_distinguish_players_sharing_a_name() {
        // Stored names are not unique, so two pool players named "Twin" must
        // keep their own exclusion count and recent-match status.
        let mut players: Vec<Player> = (0..11)
            .map(|index| full_flex_player(format!("Player{index}"), 1_500, index + 1))
            .collect();
        players[0].name = "Twin".to_owned();
        players[1].name = "Twin".to_owned();

        let mut counts: HashMap<i64, f64> =
            players.iter().map(|player| (id(player), 5.0)).collect();
        counts.insert(2, 0.0);
        let exclusion_shuffler = BalancedShuffler {
            use_glicko: false,
            exclusion_penalty_weight: 500.0,
            ..BalancedShuffler::default()
        };
        let exclusion_options = PoolOptions {
            exclusion_counts: Some(&counts),
            ..PoolOptions::default()
        };
        let pool = exclusion_shuffler
            .shuffle_from_pool(&players, exclusion_options)
            .expect("pool shuffle succeeds");
        assert_eq!(excluded_ids(&pool.excluded), HashSet::from([2]));
        let greedy = exclusion_shuffler
            .greedy_shuffle(&players, exclusion_options)
            .expect("greedy shuffle succeeds");
        assert_eq!(excluded_ids(&greedy.excluded), HashSet::from([2]));

        let zero_counts: HashMap<i64, f64> =
            players.iter().map(|player| (id(player), 0.0)).collect();
        let recent = HashSet::from([2_i64]);
        let recent_shuffler = BalancedShuffler {
            use_glicko: false,
            recent_match_penalty_weight: 500.0,
            exclusion_penalty_weight: 50.0,
            rd_priority_weight: 0.0,
            ..BalancedShuffler::default()
        };
        let recent_options = PoolOptions {
            exclusion_counts: Some(&zero_counts),
            recent_match_ids: Some(&recent),
            ..PoolOptions::default()
        };
        let pool = recent_shuffler
            .shuffle_from_pool(&players, recent_options)
            .expect("pool shuffle succeeds");
        assert_eq!(excluded_ids(&pool.excluded), HashSet::from([2]));
        let greedy = recent_shuffler
            .greedy_shuffle(&players, recent_options)
            .expect("greedy shuffle succeeds");
        assert_eq!(excluded_ids(&greedy.excluded), HashSet::from([2]));
    }

    #[test]
    fn test_greedy_shuffle_excludes_lowest_effective_exclusion_count() {
        let players: Vec<Player> = (0..12)
            .map(|index| {
                player(
                    format!("Player{index}"),
                    1_000 + index * 200,
                    &[["1", "2", "3", "4", "5"][index as usize % 5]],
                )
            })
            .collect();
        let players = with_discord_ids(players);
        let mut counts: HashMap<i64, f64> =
            players.iter().map(|player| (id(player), 5.0)).collect();
        counts.insert(id(&players[8]), 0.0);
        counts.insert(id(&players[9]), 0.0);
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_flat_penalty: 50.0,
            exclusion_penalty_weight: 5.0,
            ..BalancedShuffler::default()
        };
        let result = shuffler
            .greedy_shuffle(
                &players,
                PoolOptions {
                    exclusion_counts: Some(&counts),
                    ..PoolOptions::default()
                },
            )
            .expect("greedy shuffle succeeds");
        assert_eq!(
            names(&result.excluded),
            HashSet::from(["Player8".to_owned(), "Player9".to_owned()])
        );
        assert_eq!(result.team1.players.len(), 5);
        assert_eq!(result.team2.players.len(), 5);
    }

    #[test]
    fn test_zero_exclusion_penalty_weight_with_recent_participants() {
        let players: Vec<Player> = (0..12)
            .map(|index| {
                player(
                    format!("Player{index}"),
                    1_000 + index * 200,
                    &[["1", "2", "3", "4", "5"][index as usize % 5]],
                )
            })
            .collect();
        let players = with_discord_ids(players);
        let counts: HashMap<i64, f64> = players
            .iter()
            .enumerate()
            .map(|(index, player)| (id(player), index as f64))
            .collect();
        let recent = HashSet::from([id(&players[0]), id(&players[3]), id(&players[7])]);
        let result = BalancedShuffler {
            use_glicko: false,
            off_role_flat_penalty: 50.0,
            exclusion_penalty_weight: 0.0,
            ..BalancedShuffler::default()
        }
        .greedy_shuffle(
            &players,
            PoolOptions {
                exclusion_counts: Some(&counts),
                recent_match_ids: Some(&recent),
                ..PoolOptions::default()
            },
        )
        .expect("zero-weight greedy shuffle succeeds");
        assert_eq!(result.team1.players.len(), 5);
        assert_eq!(result.team2.players.len(), 5);
        assert_eq!(result.excluded.len(), 2);
    }

    fn recent_penalty_players() -> Vec<Player> {
        (0..14)
            .map(|index| {
                full_flex_player(format!("Player{index}"), 3_000 + index * 100, 1_000 + index)
            })
            .collect()
    }

    #[test]
    fn test_config_default_value() {
        assert_eq!(
            BalancedShuffler::default().recent_match_penalty_weight,
            370.0
        );
    }

    #[test]
    fn test_shuffler_accepts_custom_weight() {
        assert_eq!(
            BalancedShuffler {
                recent_match_penalty_weight: 50.0,
                ..BalancedShuffler::default()
            }
            .recent_match_penalty_weight,
            50.0
        );
    }

    #[test]
    fn test_shuffler_zero_weight_disables_penalty() {
        assert_eq!(
            BalancedShuffler {
                recent_match_penalty_weight: 0.0,
                ..BalancedShuffler::default()
            }
            .recent_match_penalty_weight,
            0.0
        );
    }

    #[test]
    fn test_greedy_shuffle_prefers_excluding_recent_players() {
        let players = recent_penalty_players();
        let recent = HashSet::from([id(&players[12]), id(&players[13])]);
        let counts = players
            .iter()
            .map(|player| (id(player), 5.0))
            .collect::<HashMap<_, _>>();
        let result = BalancedShuffler {
            use_glicko: false,
            recent_match_penalty_weight: 100.0,
            exclusion_penalty_weight: 50.0,
            ..BalancedShuffler::default()
        }
        .greedy_shuffle(
            &players,
            PoolOptions {
                exclusion_counts: Some(&counts),
                recent_match_ids: Some(&recent),
                ..PoolOptions::default()
            },
        )
        .expect("greedy shuffle");
        assert!(recent.is_subset(&excluded_ids(&result.excluded)));
    }

    #[test]
    fn test_penalty_disabled_when_zero() {
        let players = recent_penalty_players();
        let recent = HashSet::from([id(&players[0]), id(&players[1])]);
        let counts = players
            .iter()
            .map(|player| (id(player), 0.0))
            .collect::<HashMap<_, _>>();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            recent_match_penalty_weight: 0.0,
            exclusion_penalty_weight: 50.0,
            ..BalancedShuffler::default()
        };
        let with_recent = shuffler
            .greedy_shuffle(
                &players,
                PoolOptions {
                    exclusion_counts: Some(&counts),
                    recent_match_ids: Some(&recent),
                    ..PoolOptions::default()
                },
            )
            .expect("shuffle with recent players");
        let without_recent = shuffler
            .greedy_shuffle(
                &players,
                PoolOptions {
                    exclusion_counts: Some(&counts),
                    ..PoolOptions::default()
                },
            )
            .expect("shuffle without recent players");
        assert_eq!(
            names(&with_recent.excluded),
            names(&without_recent.excluded)
        );
        approx(with_recent.score, without_recent.score);
    }

    #[test]
    fn test_greedy_shuffle_includes_recent_penalty() {
        let players = recent_penalty_players();
        let recent = players.iter().map(id).collect::<HashSet<_>>();
        let counts = players
            .iter()
            .map(|player| (id(player), 0.0))
            .collect::<HashMap<_, _>>();
        let shuffler = BalancedShuffler {
            use_glicko: false,
            recent_match_penalty_weight: 25.0,
            ..BalancedShuffler::default()
        };
        let with_recent = shuffler
            .greedy_shuffle(
                &players,
                PoolOptions {
                    exclusion_counts: Some(&counts),
                    recent_match_ids: Some(&recent),
                    ..PoolOptions::default()
                },
            )
            .expect("shuffle with recent players");
        let without_recent = shuffler
            .greedy_shuffle(
                &players,
                PoolOptions {
                    exclusion_counts: Some(&counts),
                    ..PoolOptions::default()
                },
            )
            .expect("shuffle without recent players");
        approx(with_recent.score - without_recent.score, 250.0);
    }

    #[test]
    fn test_branch_bound_prefers_excluding_recent_players() {
        let players: Vec<Player> = (0..14)
            .map(|index| full_flex_player(format!("Player{index}"), 1_500, 1_000 + index))
            .collect();
        let recent = players[..4].iter().map(id).collect::<HashSet<_>>();
        let counts = players
            .iter()
            .map(|player| (id(player), 0.0))
            .collect::<HashMap<_, _>>();
        let result = BalancedShuffler {
            use_glicko: false,
            recent_match_penalty_weight: 50.0,
            exclusion_penalty_weight: 0.0,
            rd_priority_weight: 0.0,
            ..BalancedShuffler::default()
        }
        .shuffle_from_pool(
            &players,
            PoolOptions {
                exclusion_counts: Some(&counts),
                recent_match_ids: Some(&recent),
                ..PoolOptions::default()
            },
        )
        .expect("branch-bound shuffle");
        assert_eq!(excluded_ids(&result.excluded), recent);
    }

    #[test]
    fn test_high_exclusion_count_overrides_recent_penalty() {
        let players = recent_penalty_players();
        let recent = HashSet::from([id(&players[0])]);
        let mut counts = players
            .iter()
            .map(|player| (id(player), 0.0))
            .collect::<HashMap<_, _>>();
        counts.insert(id(&players[0]), 100.0);
        let result = BalancedShuffler {
            use_glicko: false,
            recent_match_penalty_weight: 25.0,
            exclusion_penalty_weight: 50.0,
            ..BalancedShuffler::default()
        }
        .greedy_shuffle(
            &players,
            PoolOptions {
                exclusion_counts: Some(&counts),
                recent_match_ids: Some(&recent),
                ..PoolOptions::default()
            },
        )
        .expect("greedy shuffle");
        let selected = names(&result.team1.players)
            .into_iter()
            .chain(names(&result.team2.players))
            .collect::<HashSet<_>>();
        assert!(selected.contains(&players[0].name));
        assert!(!names(&result.excluded).contains(&players[0].name));
    }

    #[test]
    fn test_default_role_matchup_delta_weight_is_point_three_six() {
        approx(BalancedShuffler::default().role_matchup_delta_weight, 0.36);
    }

    fn role_delta_fixture() -> (Vec<Player>, Vec<Player>) {
        (
            vec![
                player("Carry1", 2_000, &["1"]),
                player("Mid1", 1_500, &["2"]),
                player("Offlane1", 1_200, &["3"]),
                player("Sup1", 1_100, &["4"]),
                player("Sup2", 1_000, &["5"]),
            ],
            vec![
                player("Carry2", 1_000, &["1"]),
                player("Mid2", 1_500, &["2"]),
                player("Offlane2", 1_900, &["3"]),
                player("Sup3", 1_050, &["4"]),
                player("Sup4", 950, &["5"]),
            ],
        )
    }

    #[test]
    fn test_role_matchup_delta_weight_applied_in_shuffler_scoring() {
        let team1 = vec![
            player("RadiantCarry", 2_000, &["1"]),
            player("RadiantMid", 1_500, &["2"]),
            player("RadiantOfflane", 1_000, &["3"]),
            player("RadiantSoft", 1_000, &["4"]),
            player("RadiantHard", 1_000, &["5"]),
        ];
        let team2 = vec![
            player("DireCarry", 1_400, &["1"]),
            player("DireMid", 1_500, &["2"]),
            player("DireOfflane", 1_900, &["3"]),
            player("DireSoft", 1_000, &["4"]),
            player("DireHard", 1_000, &["5"]),
        ];
        let score = |weight| {
            BalancedShuffler {
                use_glicko: false,
                off_role_multiplier: 1.0,
                off_role_flat_penalty: 0.0,
                role_matchup_delta_weight: weight,
                ..BalancedShuffler::default()
            }
            .optimize_role_assignments_for_matchup(&team1, &team2, 1, no_rating_constraints())
            .expect("optimization succeeds")
            .2
        };
        approx(score(1.0), 2_210.0);
        approx(score(0.5), 1_960.0);
    }

    #[test]
    fn test_pool_score_uses_weighted_parity_penalty() {
        let team1 = vec![
            player("RadiantCarry", 2_000, &["1"]),
            player("RadiantMid", 1_500, &["2"]),
            player("RadiantOfflane", 1_000, &["3"]),
            player("RadiantSoft", 1_000, &["4"]),
            player("RadiantHard", 1_000, &["5"]),
        ];
        let team2 = vec![
            player("DireCarry", 1_400, &["1"]),
            player("DireMid", 1_300, &["2"]),
            player("DireOfflane", 1_900, &["3"]),
            player("DireSoft", 1_000, &["4"]),
            player("DireHard", 1_000, &["5"]),
        ];
        let matchup = BalancedShuffler {
            use_glicko: false,
            off_role_multiplier: 1.0,
            off_role_flat_penalty: 0.0,
            role_matchup_delta_weight: 0.5,
            ..BalancedShuffler::default()
        }
        .evaluate_pool_matchup(&team1, &team2, 0.0, 0.0, 0.0, 1, no_rating_constraints())
        .expect("matchup evaluates");
        approx(matchup.total_score, 920.0);
    }

    #[test]
    fn test_support_cross_lane_delta_in_shuffler() {
        let team1 = [
            player("RadiantCarry", 1_500, &["1"]),
            player("RadiantMid", 1_500, &["2"]),
            player("RadiantOfflane", 1_500, &["3"]),
            player("RadiantSoft", 1_300, &["4"]),
            player("RadiantHard", 900, &["5"]),
        ];
        let team2 = [
            player("DireCarry", 1_500, &["1"]),
            player("DireMid", 1_500, &["2"]),
            player("DireOfflane", 1_500, &["3"]),
            player("DireSoft", 1_100, &["4"]),
            player("DireHard", 1_200, &["5"]),
        ];
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_multiplier: 1.0,
            ..BalancedShuffler::default()
        };
        let refs1: Vec<&Player> = team1.iter().collect();
        let refs2: Vec<&Player> = team2.iter().collect();
        let mut context = super::ScoringContext::default();
        let metrics1 = shuffler.assigned_metrics(&refs1, &default_role_assignment(), &mut context);
        let metrics2 = shuffler.assigned_metrics(&refs2, &default_role_assignment(), &mut context);
        assert_eq!(
            crate::team_balancing::role_matchup_delta_from_values(
                &metrics1.role_values,
                &metrics2.role_values
            ),
            300.0
        );
    }

    #[test]
    fn test_inlined_hot_loops_match_shared_formulas() {
        let (mut players1, mut players2) = role_delta_fixture();
        for (index, player) in players1.iter_mut().chain(players2.iter_mut()).enumerate() {
            player.discord_id = Some(index as i64 + 1);
        }
        let shuffler = BalancedShuffler {
            use_glicko: false,
            off_role_multiplier: 1.0,
            off_role_flat_penalty: 0.0,
            role_matchup_delta_weight: 0.5,
            rd_priority_weight: 0.0,
            ..BalancedShuffler::default()
        };
        let common = shuffler
            .score_role_assignments_for_matchup(&players1, &players2, 1, no_rating_constraints())
            .expect("common scoring succeeds");
        let avoid = [SoftAvoid {
            avoider_discord_id: 1,
            avoided_discord_id: 6,
        }];
        let fallback = shuffler
            .score_role_assignments_for_matchup(
                &players1,
                &players2,
                1,
                ShuffleConstraints {
                    avoids: Some(&avoid),
                    ..ShuffleConstraints::default()
                },
            )
            .expect("fallback scoring succeeds");
        approx(common.2, 2_530.0);
        assert_eq!(common, fallback);
    }

    #[test]
    fn pool_result_score_is_the_objective_of_the_returned_split() {
        // 10 players take the exhaustive fixed-pool split search, 12 the
        // enumerated pool search, 14 branch-and-bound, 16 the sampled search.
        for (count, max_assignments) in [(10, 20), (12, 3), (14, 3), (16, 3)] {
            let players = with_discord_ids(create_players_with_roles(count, 1_400, 37));
            let recent = HashSet::from([id(&players[1]), id(&players[count - 1])]);
            let exclusions = players
                .iter()
                .enumerate()
                .map(|(index, player)| (id(player), (index % 3) as f64))
                .collect::<HashMap<_, _>>();
            let waits = HashMap::from([(id(&players[0]), 12), (id(&players[2]), 30)]);
            let low_priority = HashSet::from([id(&players[3])]);
            let options = PoolOptions {
                exclusion_counts: Some(&exclusions),
                recent_match_ids: Some(&recent),
                constraints: ShuffleConstraints {
                    low_priority_ids: Some(&low_priority),
                    ..ShuffleConstraints::default()
                },
                lobby_wait_minutes: Some(&waits),
                sampling_seed: 7,
            };
            let shuffler = BalancedShuffler::default();
            let result = shuffler
                .shuffle_from_pool(&players, options)
                .expect("pool shuffle succeeds");

            let (_, _, split_score) = shuffler
                .score_role_assignments_for_matchup(
                    &result.team1.players,
                    &result.team2.players,
                    max_assignments,
                    options.constraints,
                )
                .expect("returned split scores");
            let refs = players.iter().collect::<Vec<_>>();
            let selected = players
                .iter()
                .enumerate()
                .filter(|(_, player)| {
                    !result
                        .excluded
                        .iter()
                        .any(|excluded| excluded.discord_id == player.discord_id)
                })
                .map(|(index, _)| index)
                .collect();
            let selection = shuffler.build_pool_selection(
                &refs,
                selected,
                options,
                &mut super::ScoringContext::default(),
            );
            approx(
                result.score,
                split_score + selection.combo_penalty + selection.recent_penalty,
            );

            for (team, value) in [
                (&result.team1, result.team1_value),
                (&result.team2, result.team2_value),
            ] {
                approx(value, team_value(&shuffler, team));
            }
        }
    }

    fn create_players_with_roles(count: usize, base: i64, spread: i64) -> Vec<Player> {
        let roles: [&[&str]; 8] = [
            &["1"],
            &["2"],
            &["3"],
            &["4"],
            &["5"],
            &["1", "2"],
            &["3", "4"],
            &["4", "5"],
        ];
        (0..count)
            .map(|index| Player {
                mmr: Some(base + index as i64 * spread),
                glicko_rating: Some((base + index as i64 * spread / 2) as f64),
                preferred_roles: role_list(roles[index % roles.len()]),
                ..Player::new(format!("Player{index}"))
            })
            .collect()
    }

    #[test]
    fn test_common_path_skips_constraint_penalty_work() {
        let players = create_players_with_roles(10, 1_500, 50);
        let shuffler = BalancedShuffler::default();
        let result = shuffler
            .score_role_assignments_for_matchup(
                &players[..5],
                &players[5..],
                5,
                no_rating_constraints(),
            )
            .expect("scoring succeeds");
        assert!(result.0.is_some() && result.1.is_some() && result.2.is_finite());
        let diagnostics = shuffler.diagnostics();
        assert_eq!(diagnostics.constraint_penalty_calls, 0);
        assert_eq!(diagnostics.unconstrained_score_calls, 1);
    }

    fn assert_constraint_uses_fallback(kind: &str) {
        let mut players = create_players_with_roles(10, 1_500, 50);
        for (index, player) in players.iter_mut().enumerate() {
            player.discord_id = Some(index as i64 + 1);
        }
        let avoids = [SoftAvoid {
            avoider_discord_id: 1,
            avoided_discord_id: 6,
        }];
        let deals = [PackageDeal {
            buyer_discord_id: 1,
            partner_discord_id: 2,
        }];
        let shuffler = BalancedShuffler::default();
        let constraints = ShuffleConstraints {
            avoids: (kind == "avoid").then_some(&avoids[..]),
            deals: (kind == "deal").then_some(&deals[..]),
            low_priority_ids: None,
        };
        let result = shuffler
            .score_role_assignments_for_matchup(&players[..5], &players[5..], 3, constraints)
            .expect("scoring succeeds");
        assert!(result.0.is_some() && result.1.is_some() && result.2.is_finite());
        assert_eq!(shuffler.diagnostics().constrained_score_calls, 1);
        assert_eq!(shuffler.diagnostics().unconstrained_score_calls, 0);
    }

    #[test]
    fn test_configured_constraints_retain_general_fallback_avoid() {
        assert_constraint_uses_fallback("avoid");
    }

    #[test]
    fn test_configured_constraints_retain_general_fallback_deal() {
        assert_constraint_uses_fallback("deal");
    }

    fn unit_f64(random: &mut SplitMix64) -> f64 {
        (random.next() >> 11) as f64 / (1_u64 << 53) as f64
    }

    fn uniform(random: &mut SplitMix64, low: f64, high: f64) -> f64 {
        low + unit_f64(random) * (high - low)
    }

    fn random_roles(random: &mut SplitMix64, maximum: usize) -> Vec<String> {
        let count = 1 + random.index(maximum);
        let mut roles = ["1", "2", "3", "4", "5"];
        for index in 0..count {
            let selected = index + random.index(roles.len() - index);
            roles.swap(index, selected);
        }
        roles[..count]
            .iter()
            .map(|role| (*role).to_owned())
            .collect()
    }

    #[test]
    fn test_seeded_randomized_common_path_exactly_matches_zero_penalty_fallback() {
        let mut random = SplitMix64(0xCADA);
        for case in 0..60 {
            let players: Vec<Player> = (0..10)
                .map(|index| Player {
                    discord_id: Some(case * 100 + index + 1),
                    glicko_rating: Some(uniform(&mut random, 900.0, 2_600.0)),
                    glicko_rd: Some(uniform(&mut random, 30.0, 350.0)),
                    preferred_roles: Some(random_roles(&mut random, 5)),
                    ..Player::new(format!("Case{case}Player{index}"))
                })
                .collect();
            let shuffler = BalancedShuffler {
                off_role_multiplier: uniform(&mut random, 0.75, 1.0),
                off_role_flat_penalty: uniform(&mut random, 0.0, 250.0),
                role_matchup_delta_weight: uniform(&mut random, 0.0, 1.5),
                rd_priority_weight: uniform(&mut random, 0.0, 0.25),
                ..BalancedShuffler::default()
            };
            let limit = 1 + random.index(20);
            let common = shuffler
                .score_role_assignments_for_matchup(
                    &players[..5],
                    &players[5..],
                    limit,
                    no_rating_constraints(),
                )
                .expect("common scoring");
            let avoid = [SoftAvoid {
                avoider_discord_id: players[0].discord_id.unwrap(),
                avoided_discord_id: players[5].discord_id.unwrap(),
            }];
            let fallback = shuffler
                .score_role_assignments_for_matchup(
                    &players[..5],
                    &players[5..],
                    limit,
                    ShuffleConstraints {
                        avoids: Some(&avoid),
                        ..ShuffleConstraints::default()
                    },
                )
                .expect("fallback scoring");
            assert_eq!(common, fallback);
        }
    }

    fn seeded_pool(seed: u64, prefix: &str, max_roles: usize) -> Vec<Player> {
        let mut random = SplitMix64(seed);
        (0..14)
            .map(|index| Player {
                discord_id: Some(index + 1),
                glicko_rating: Some(uniform(&mut random, 850.0, 2_750.0)),
                glicko_rd: if index % 5 == 0 {
                    None
                } else {
                    Some(uniform(&mut random, 20.0, 350.0))
                },
                preferred_roles: Some(random_roles(&mut random, max_roles)),
                ..Player::new(format!("{prefix}{index}"))
            })
            .collect()
    }

    fn result_signature(result: &PoolResult, identity_only: bool) -> Vec<String> {
        let team_signature = |team: &Team| {
            let roles = team.role_assignments.as_ref().expect("roles assigned");
            let mut values: Vec<String> = team
                .players
                .iter()
                .zip(roles)
                .map(|(player, role)| {
                    if identity_only {
                        format!("{}:{role}", player.discord_id.unwrap_or_default())
                    } else {
                        format!(
                            "{}:{}:{role}",
                            player.name,
                            player.discord_id.unwrap_or_default()
                        )
                    }
                })
                .collect();
            values.sort();
            values.join("|")
        };
        let mut teams = [team_signature(&result.team1), team_signature(&result.team2)];
        teams.sort();
        let mut excluded: Vec<String> = result
            .excluded
            .iter()
            .map(|player| {
                if identity_only {
                    player.discord_id.unwrap_or_default().to_string()
                } else {
                    format!("{}:{}", player.name, player.discord_id.unwrap_or_default())
                }
            })
            .collect();
        excluded.sort();
        vec![teams[0].clone(), teams[1].clone(), excluded.join("|")]
    }

    fn branch_pair(
        players: &[Player],
        shuffler: &BalancedShuffler,
        options: PoolOptions<'_>,
    ) -> (PoolResult, PoolResult) {
        let reference = shuffler
            .shuffle_branch_bound(
                players,
                options,
                BranchSearchOptions {
                    use_split_role_bound: false,
                    initial_upper_bound: Some(f64::INFINITY),
                },
            )
            .expect("reference search");
        let optimized = shuffler
            .shuffle_branch_bound(
                players,
                options,
                BranchSearchOptions {
                    use_split_role_bound: true,
                    initial_upper_bound: Some(f64::INFINITY),
                },
            )
            .expect("optimized search");
        (reference, optimized)
    }

    #[test]
    fn test_split_bound_indexes_each_team_summary_once() {
        let players = seeded_pool(0x14CA, "Mask", 3);
        let shuffler = BalancedShuffler::default();
        shuffler
            .shuffle_branch_bound(
                &players,
                PoolOptions::default(),
                BranchSearchOptions {
                    initial_upper_bound: Some(f64::INFINITY),
                    ..BranchSearchOptions::default()
                },
            )
            .expect("branch search");
        let diagnostics = shuffler.diagnostics();
        assert!(diagnostics.team_summaries_built > 0);
        let unique: HashSet<Vec<usize>> = diagnostics.team_summary_keys.iter().cloned().collect();
        assert_eq!(unique.len(), diagnostics.team_summary_keys.len());
        assert!(unique.len() <= super::binomial(14, 5));
    }

    fn assert_split_bound_matches(seed: u64, recent_count: usize, max_roles: usize) {
        let players = seeded_pool(seed, "Seeded", max_roles);
        let mut random = SplitMix64(seed ^ 0xB0A0D);
        let counts: HashMap<i64, f64> = players
            .iter()
            .map(|player| (id(player), random.index(6) as f64))
            .collect();
        let recent: HashSet<i64> = players.iter().take(recent_count).map(id).collect();
        let shuffler = BalancedShuffler {
            off_role_multiplier: uniform(&mut random, 0.55, 1.0),
            off_role_flat_penalty: uniform(&mut random, 0.0, 220.0),
            role_matchup_delta_weight: uniform(&mut random, 0.0, 1.25),
            exclusion_penalty_weight: uniform(&mut random, 0.0, 100.0),
            rd_priority_weight: uniform(&mut random, 0.0, 0.3),
            recent_match_penalty_weight: uniform(&mut random, 0.0, 180.0),
            rating_spread_multiplier: 1.0 / uniform(&mut random, 5.0, 40.0),
            ..BalancedShuffler::default()
        };
        let options = PoolOptions {
            exclusion_counts: Some(&counts),
            recent_match_ids: Some(&recent),
            ..PoolOptions::default()
        };
        let (reference, optimized) = branch_pair(&players, &shuffler, options);
        assert_eq!(
            result_signature(&optimized, false),
            result_signature(&reference, false)
        );
    }

    #[test]
    fn test_split_bound_exactly_matches_reference_search_for_seeded_pools_5121_0_5() {
        assert_split_bound_matches(0x1401, 0, 5);
    }

    #[test]
    fn test_split_bound_exactly_matches_reference_search_for_seeded_pools_5123_7_3() {
        assert_split_bound_matches(0x1403, 7, 3);
    }

    #[test]
    fn test_duplicate_display_names_do_not_change_branch_bound_result() {
        let unique = seeded_pool(0xD00D, "Identity", 3);
        let mut duplicate = seeded_pool(0xD00D, "Identity", 3);
        duplicate[13].name = duplicate[0].name.clone();
        let search = BranchSearchOptions {
            initial_upper_bound: Some(f64::INFINITY),
            ..BranchSearchOptions::default()
        };
        let unique_result = BalancedShuffler::default()
            .shuffle_branch_bound(&unique, PoolOptions::default(), search)
            .expect("unique search");
        let duplicate_result = BalancedShuffler::default()
            .shuffle_branch_bound(&duplicate, PoolOptions::default(), search)
            .expect("duplicate search");
        assert_eq!(
            result_signature(&duplicate_result, true),
            result_signature(&unique_result, true)
        );
    }

    #[test]
    fn test_split_bound_materially_prunes_zero_width_rating_intervals() {
        let players: Vec<Player> = (0..14)
            .map(|index| Player {
                discord_id: Some(index + 1),
                glicko_rating: Some(950.0 + index as f64 * 113.0 + (index * index) as f64),
                glicko_rd: Some(0.0),
                preferred_roles: role_list(&["1", "2", "3", "4", "5"]),
                ..Player::new(format!("Fixed{index}"))
            })
            .collect();
        let settings = || BalancedShuffler {
            off_role_multiplier: 1.0,
            off_role_flat_penalty: 0.0,
            role_matchup_delta_weight: 0.0,
            exclusion_penalty_weight: 0.0,
            rd_priority_weight: 0.0,
            recent_match_penalty_weight: 0.0,
            rating_spread_multiplier: 1e-6,
            ..BalancedShuffler::default()
        };
        let reference_shuffler = settings();
        let optimized_shuffler = settings();
        let reference = reference_shuffler
            .shuffle_branch_bound(
                &players,
                PoolOptions::default(),
                BranchSearchOptions {
                    use_split_role_bound: false,
                    initial_upper_bound: Some(f64::INFINITY),
                },
            )
            .expect("reference search");
        let optimized = optimized_shuffler
            .shuffle_branch_bound(
                &players,
                PoolOptions::default(),
                BranchSearchOptions {
                    use_split_role_bound: true,
                    initial_upper_bound: Some(f64::INFINITY),
                },
            )
            .expect("optimized search");
        assert_eq!(
            result_signature(&optimized, false),
            result_signature(&reference, false)
        );
        let reference_calls = reference_shuffler.diagnostics().unconstrained_score_calls;
        let optimized_calls = optimized_shuffler.diagnostics().unconstrained_score_calls;
        assert!(
            optimized_calls * 2 < reference_calls,
            "split bound only reduced scorer calls from {reference_calls} to {optimized_calls}"
        );
    }

    fn assert_negative_term_matches(kind: &str) {
        let players = seeded_pool(0x14CE, "Negative", 3);
        let shuffler = BalancedShuffler {
            off_role_multiplier: 0.75,
            off_role_flat_penalty: 110.0,
            role_matchup_delta_weight: if kind == "role" { -0.6 } else { 0.7 },
            recent_match_penalty_weight: if kind == "recent" { -450.0 } else { 125.0 },
            soft_avoid_penalty: if kind == "avoid" { -900.0 } else { 500.0 },
            package_deal_penalty: if kind == "deal" { -900.0 } else { 100.0 },
            rd_priority_weight: 0.09,
            rating_spread_multiplier: 0.05,
            ..BalancedShuffler::default()
        };
        let recent: HashSet<i64> = if kind == "recent" {
            players[..8].iter().map(id).collect()
        } else {
            HashSet::new()
        };
        let avoids = [SoftAvoid {
            avoider_discord_id: players[0].discord_id.unwrap(),
            avoided_discord_id: players[1].discord_id.unwrap(),
        }];
        let deals = [PackageDeal {
            buyer_discord_id: players[2].discord_id.unwrap(),
            partner_discord_id: players[11].discord_id.unwrap(),
        }];
        let options = PoolOptions {
            recent_match_ids: Some(&recent),
            constraints: ShuffleConstraints {
                avoids: (kind == "avoid").then_some(&avoids[..]),
                deals: (kind == "deal").then_some(&deals[..]),
                low_priority_ids: None,
            },
            ..PoolOptions::default()
        };
        let (reference, optimized) = branch_pair(&players, &shuffler, options);
        assert_eq!(
            result_signature(&optimized, false),
            result_signature(&reference, false)
        );
    }

    #[test]
    fn test_negative_penalty_terms_match_reference_search_recent() {
        assert_negative_term_matches("recent");
    }

    #[test]
    fn test_negative_penalty_terms_match_reference_search_role() {
        assert_negative_term_matches("role");
    }

    #[test]
    fn test_negative_penalty_terms_match_reference_search_avoid() {
        assert_negative_term_matches("avoid");
    }

    #[test]
    fn test_negative_penalty_terms_match_reference_search_deal() {
        assert_negative_term_matches("deal");
    }

    #[test]
    fn test_split_bound_preserves_empty_assignment_fallback() {
        let players = create_players_with_roles(14, 1_500, 50);
        let provider = Arc::new(RecordingProvider::default());
        let shuffler = BalancedShuffler::default().with_role_assignment_provider(provider);
        let (reference, optimized) = branch_pair(&players, &shuffler, PoolOptions::default());
        assert_eq!(
            result_signature(&optimized, false),
            result_signature(&reference, false)
        );
        for team in [&optimized.team1, &optimized.team2] {
            assert_eq!(
                team.role_assignments
                    .as_ref()
                    .expect("fallback roles")
                    .iter()
                    .cloned()
                    .collect::<HashSet<_>>(),
                ["1", "2", "3", "4", "5"]
                    .map(str::to_owned)
                    .into_iter()
                    .collect()
            );
        }
    }

    #[test]
    fn test_branch_bound_does_not_prune_negative_rd_score() {
        let players: Vec<Player> = (0..14)
            .map(|index| Player {
                mmr: Some(1_500),
                glicko_rd: Some(25.0),
                preferred_roles: role_list(&["1", "2", "3", "4", "5"]),
                ..Player::new(format!("Player{index}"))
            })
            .collect();
        let shuffler = configured_mmr_shuffler();
        shuffler
            .shuffle_branch_bound(
                &players,
                PoolOptions::default(),
                BranchSearchOptions {
                    use_split_role_bound: false,
                    initial_upper_bound: Some(-100.0),
                },
            )
            .expect("branch search");
        assert!(shuffler.diagnostics().branch_matchups_evaluated > 0);
    }

    #[test]
    fn test_branch_bound_is_deterministic_with_fixed_optimizer_scores() {
        let players = create_players_with_roles(14, 1_500, 50);
        let shuffler = BalancedShuffler {
            off_role_flat_penalty: 100.0,
            ..BalancedShuffler::default()
        };
        let first = shuffler
            .shuffle_branch_bound(
                &players,
                PoolOptions::default(),
                BranchSearchOptions::default(),
            )
            .expect("first search");
        let second = shuffler
            .shuffle_branch_bound(
                &players,
                PoolOptions::default(),
                BranchSearchOptions::default(),
            )
            .expect("second search");
        assert_eq!(
            result_signature(&first, false),
            result_signature(&second, false)
        );
    }

    #[test]
    fn test_role_optimizer_is_deterministic_for_same_matchup() {
        let players = create_players_with_roles(10, 1_500, 50);
        let shuffler = BalancedShuffler {
            off_role_flat_penalty: 100.0,
            ..BalancedShuffler::default()
        };
        let first = shuffler
            .optimize_role_assignments_for_matchup(
                &players[..5],
                &players[5..],
                3,
                no_rating_constraints(),
            )
            .expect("first optimization");
        let second = shuffler
            .optimize_role_assignments_for_matchup(
                &players[..5],
                &players[5..],
                3,
                no_rating_constraints(),
            )
            .expect("second optimization");
        assert_eq!(first.0.role_assignments, second.0.role_assignments);
        assert_eq!(first.1.role_assignments, second.1.role_assignments);
        assert_eq!(first.2, second.2);
    }

    #[test]
    fn test_score_only_role_optimizer_matches_materialized_result() {
        let players = create_players_with_roles(10, 1_500, 50);
        let shuffler = BalancedShuffler {
            off_role_flat_penalty: 100.0,
            ..BalancedShuffler::default()
        };
        let scored = shuffler
            .score_role_assignments_for_matchup(
                &players[..5],
                &players[5..],
                3,
                no_rating_constraints(),
            )
            .expect("score-only optimization");
        let materialized = shuffler
            .optimize_role_assignments_for_matchup(
                &players[..5],
                &players[5..],
                3,
                no_rating_constraints(),
            )
            .expect("materialized optimization");
        assert_eq!(
            scored.0.as_ref().map(|roles| roles.to_vec()),
            materialized.0.role_assignments
        );
        assert_eq!(
            scored.1.as_ref().map(|roles| roles.to_vec()),
            materialized.1.role_assignments
        );
        assert_eq!(scored.2, materialized.2);
    }

    #[test]
    fn test_role_optimizer_reads_each_player_value_once() {
        let players: Vec<Player> = (0..10)
            .map(|index| Player {
                glicko_rating: Some(1_200.0 + index as f64 * 75.0),
                glicko_rd: Some(50.0 + index as f64),
                preferred_roles: role_list(&["1", "2", "3", "4", "5"]),
                ..Player::new(format!("Player{index}"))
            })
            .collect();
        let shuffler = BalancedShuffler::default();
        shuffler
            .optimize_role_assignments_for_matchup(
                &players[..5],
                &players[5..],
                20,
                no_rating_constraints(),
            )
            .expect("optimization");
        assert_eq!(shuffler.diagnostics().player_value_reads, players.len());
    }

    #[test]
    fn test_pool_shuffle_reuses_five_player_role_metrics() {
        let players: Vec<Player> = (0..11)
            .map(|index| Player {
                glicko_rating: Some(1_200.0 + index as f64 * 50.0),
                preferred_roles: role_list(&["1", "2", "3", "4", "5"]),
                ..Player::new(format!("Player{index}"))
            })
            .collect();
        let shuffler = BalancedShuffler::default();
        shuffler
            .shuffle_from_pool(&players, PoolOptions::default())
            .expect("pool shuffle");
        assert_eq!(
            shuffler.diagnostics().role_metrics_built,
            super::binomial(11, 5) * 3
        );
    }

    #[test]
    fn test_pool_player_value_cache_is_request_scoped() {
        let mut players = create_players_with_roles(11, 1_500, 50);
        let shuffler = BalancedShuffler::default();
        shuffler
            .shuffle_from_pool(&players, PoolOptions::default())
            .expect("first pool shuffle");
        assert_eq!(shuffler.diagnostics().player_value_reads, 11);
        players[0].glicko_rating = players[0].glicko_rating.map(|rating| rating + 100.0);
        shuffler
            .shuffle_from_pool(&players, PoolOptions::default())
            .expect("second pool shuffle");
        assert_eq!(shuffler.diagnostics().player_value_reads, 22);
    }

    #[test]
    fn test_14_player_pool_with_role_preferences() {
        let roles: [&[&str]; 14] = [
            &["1"],
            &["1"],
            &["2"],
            &["2"],
            &["3"],
            &["3"],
            &["4"],
            &["4"],
            &["5"],
            &["5"],
            &["1", "2", "3"],
            &["4", "5"],
            &["1", "2", "3", "4", "5"],
            &["1", "2", "3", "4", "5"],
        ];
        let players: Vec<Player> = (0..14)
            .map(|index| Player {
                mmr: Some(1_500 + index * 30),
                glicko_rating: Some(1_500.0 + index as f64 * 15.0),
                preferred_roles: role_list(roles[index as usize]),
                ..Player::new(format!("Player{index}"))
            })
            .collect();
        let players = with_discord_ids(players);
        let counts: HashMap<i64, f64> = players.iter().map(|player| (id(player), 0.0)).collect();
        let result = BalancedShuffler {
            off_role_flat_penalty: 100.0,
            exclusion_penalty_weight: 75.0,
            ..BalancedShuffler::default()
        }
        .shuffle_from_pool(
            &players,
            PoolOptions {
                exclusion_counts: Some(&counts),
                ..PoolOptions::default()
            },
        )
        .expect("14-player pool shuffle");
        assert_eq!(result.team1.players.len(), 5);
        assert_eq!(result.team2.players.len(), 5);
        assert_eq!(result.excluded.len(), 4);
        assert_eq!(
            result.team1.role_assignments.as_ref().map(Vec::len),
            Some(5)
        );
        assert_eq!(
            result.team2.role_assignments.as_ref().map(Vec::len),
            Some(5)
        );
        assert_eq!(
            result
                .team1
                .players
                .iter()
                .chain(&result.team2.players)
                .chain(&result.excluded)
                .map(|player| player.name.as_str())
                .collect::<HashSet<_>>()
                .len(),
            14
        );
    }

    #[test]
    fn test_default_weight_is_80() {
        assert_eq!(BalancedShuffler::default().exclusion_penalty_weight, 72.0);
    }

    #[test]
    fn test_higher_weight_prevents_repeat_exclusions() {
        let players = with_discord_ids(create_players_with_roles(14, 1_500, 0));
        let counts: HashMap<i64, f64> = players
            .iter()
            .enumerate()
            .map(|(index, player)| (id(player), if index < 4 { 2.0 } else { 0.0 }))
            .collect();
        let result = BalancedShuffler {
            off_role_flat_penalty: 100.0,
            exclusion_penalty_weight: 75.0,
            ..BalancedShuffler::default()
        }
        .shuffle_from_pool(
            &players,
            PoolOptions {
                exclusion_counts: Some(&counts),
                ..PoolOptions::default()
            },
        )
        .expect("pool shuffle");
        let protected: HashSet<&str> = players[..4]
            .iter()
            .map(|player| player.name.as_str())
            .collect();
        let excluded_protected = result
            .excluded
            .iter()
            .filter(|player| protected.contains(player.name.as_str()))
            .count();
        assert!(excluded_protected <= 1);
    }

    #[test]
    fn test_shuffler_jopacoin_balancing() {
        let players: Vec<Player> = (0..10)
            .map(|index| Player {
                mmr: Some(1_500),
                preferred_roles: role_list(&[["1", "2", "3", "4", "5"][index % 5]]),
                jopacoin_balance: (index as i64 + 1) * 100,
                ..Player::new(format!("P{index}"))
            })
            .collect();
        let shuffler = BalancedShuffler {
            use_jopacoin: true,
            ..BalancedShuffler::default()
        };
        let (team1, team2) = shuffler.shuffle(&players).expect("jopacoin shuffle");
        let value_diff = team_value(&shuffler, &team1) - team_value(&shuffler, &team2);
        assert!(value_diff.abs() <= 500.0);
    }

    #[test]
    fn test_tied_matchups_are_collected_and_selected_by_tie_breaker() {
        // Ten identical players: every one of the 126 splits scores the same,
        // so Python's `random.choice(best_matchups)` has 126 candidates. The
        // injected selectors must therefore be able to produce different
        // teams, proving ties are collected rather than first-split-wins.
        let players: Vec<Player> = (0..10)
            .map(|index| Player {
                mmr: Some(1_500),
                glicko_rating: Some(1_500.0),
                preferred_roles: role_list(&["1", "2", "3", "4", "5"]),
                ..Player::new(format!("Twin{index}"))
            })
            .collect();
        let first = BalancedShuffler::default()
            .with_tie_breaker(Arc::new(|_| 0))
            .shuffle(&players)
            .expect("first-tie shuffle");
        let last = BalancedShuffler::default()
            .with_tie_breaker(Arc::new(|count| count - 1))
            .shuffle(&players)
            .expect("last-tie shuffle");
        let names = |team: &Team| -> Vec<String> {
            team.players
                .iter()
                .map(|player| player.name.clone())
                .collect()
        };
        assert_ne!(
            names(&first.0),
            names(&last.0),
            "tie breaker index must select among distinct tied matchups"
        );
    }

    fn pinned_pool(pool_size: usize) -> (BalancedShuffler, PoolResult) {
        let players: Vec<Player> = seeded_pool(0x1213, "Pin", 3)
            .into_iter()
            .take(pool_size)
            .collect();
        let counts: HashMap<i64, f64> = players
            .iter()
            .map(|player| (id(player), (id(player) % 4) as f64))
            .collect();
        let recent: HashSet<i64> = players.iter().take(4).map(id).collect();
        let avoids = [SoftAvoid {
            avoider_discord_id: 1,
            avoided_discord_id: 2,
        }];
        let deals = [PackageDeal {
            buyer_discord_id: 3,
            partner_discord_id: 4,
        }];
        let shuffler = BalancedShuffler {
            off_role_flat_penalty: 60.0,
            role_matchup_delta_weight: 0.35,
            exclusion_penalty_weight: 40.0,
            rd_priority_weight: 0.08,
            recent_match_penalty_weight: 50.0,
            ..BalancedShuffler::default()
        };
        let result = shuffler
            .shuffle_from_pool(
                &players,
                PoolOptions {
                    exclusion_counts: Some(&counts),
                    recent_match_ids: Some(&recent),
                    constraints: ShuffleConstraints {
                        avoids: Some(&avoids),
                        deals: Some(&deals),
                        ..ShuffleConstraints::default()
                    },
                    ..PoolOptions::default()
                },
            )
            .expect("pinned pool shuffle");
        (shuffler, result)
    }

    #[test]
    fn pool_search_results_for_twelve_and_thirteen_players_are_pinned() {
        // Captured from the search that materialized every split.
        let expected = [
            (
                12,
                [
                    "Pin0:1:5|Pin2:3:2|Pin3:4:4|Pin6:7:3|Pin9:10:1",
                    "Pin10:11:4|Pin1:2:3|Pin5:6:2|Pin7:8:1|Pin8:9:5",
                    "Pin11:12|Pin4:5",
                ],
                [
                    0xc0b6_a043_e47a_a8a3,
                    0x40c4_691c_16a1_25f0,
                    0x40c4_52f4_6f72_8e71,
                ],
                8_316,
            ),
            (
                13,
                [
                    "Pin0:1:5|Pin10:11:4|Pin5:6:2|Pin7:8:3|Pin9:10:1",
                    "Pin12:13:2|Pin1:2:3|Pin3:4:4|Pin6:7:5|Pin8:9:1",
                    "Pin11:12|Pin2:3|Pin4:5",
                ],
                [
                    0xc0b6_a30a_0246_62ae,
                    0x40c4_e283_716a_3639,
                    0x40c4_e18b_78d9_d30b,
                ],
                36_036,
            ),
        ];
        for (size, signature, bits, evaluated) in expected {
            let (shuffler, result) = pinned_pool(size);
            assert_eq!(result_signature(&result, false), signature, "{size}");
            assert_eq!(
                [
                    result.score.to_bits(),
                    result.team1_value.to_bits(),
                    result.team2_value.to_bits(),
                ],
                bits,
                "{size}"
            );
            let diagnostics = shuffler.diagnostics();
            assert_eq!(diagnostics.pool_matchups_evaluated, evaluated);
            // Only improvements become owned teams.
            assert!(diagnostics.pool_matchups_materialized >= 1);
            assert!(
                diagnostics.pool_matchups_materialized <= diagnostics.pool_signatures_built,
                "{diagnostics:?}"
            );
            assert!(diagnostics.pool_matchups_materialized * 100 < evaluated);
        }
    }

    #[test]
    fn constrained_split_bound_matches_reference_and_prunes() {
        for seed in [0x5A01, 0x5A02, 0x5A03] {
            let players = seeded_pool(seed, "Avoid", 3);
            let avoids = [
                SoftAvoid {
                    avoider_discord_id: 1,
                    avoided_discord_id: 2,
                },
                SoftAvoid {
                    avoider_discord_id: 7,
                    avoided_discord_id: 3,
                },
            ];
            let deals = [PackageDeal {
                buyer_discord_id: 4,
                partner_discord_id: 9,
            }];
            let counts: HashMap<i64, f64> = players
                .iter()
                .map(|player| (id(player), (id(player) % 3) as f64))
                .collect();
            let shuffler = BalancedShuffler {
                off_role_flat_penalty: 60.0,
                role_matchup_delta_weight: 0.35,
                exclusion_penalty_weight: 30.0,
                soft_avoid_penalty: 180.0,
                package_deal_penalty: 120.0,
                ..BalancedShuffler::default()
            };
            for constraints in [
                ShuffleConstraints {
                    avoids: Some(&avoids),
                    ..ShuffleConstraints::default()
                },
                ShuffleConstraints {
                    avoids: Some(&avoids),
                    deals: Some(&deals),
                    ..ShuffleConstraints::default()
                },
            ] {
                let options = PoolOptions {
                    exclusion_counts: Some(&counts),
                    constraints,
                    ..PoolOptions::default()
                };
                let search = |use_split_role_bound| {
                    shuffler.reset_diagnostics();
                    let result = shuffler
                        .shuffle_branch_bound(
                            &players,
                            options,
                            BranchSearchOptions {
                                use_split_role_bound,
                                initial_upper_bound: Some(f64::INFINITY),
                            },
                        )
                        .expect("branch search");
                    (result, shuffler.diagnostics().branch_matchups_evaluated)
                };
                let (reference, reference_evaluated) = search(false);
                let (optimized, optimized_evaluated) = search(true);
                assert_eq!(
                    result_signature(&optimized, false),
                    result_signature(&reference, false)
                );
                assert_eq!(optimized.score.to_bits(), reference.score.to_bits());
                assert!(
                    optimized_evaluated < reference_evaluated,
                    "{optimized_evaluated} >= {reference_evaluated}"
                );
            }
        }
    }

    fn direct_role_assignments(key: &[Vec<String>]) -> Vec<RoleAssignment> {
        crate::team::compute_optimal_role_assignments(key)
            .into_iter()
            .map(|assignment| assignment.try_into().expect("five roles"))
            .collect()
    }

    fn preference_key(lists: &[&[&str]]) -> Vec<Vec<String>> {
        lists
            .iter()
            .map(|roles| roles.iter().map(|role| (*role).to_owned()).collect())
            .collect()
    }

    #[test]
    fn role_cache_shares_one_entry_across_player_orders() {
        let cache = super::RoleAssignmentCache::with_capacity(16);
        let team = preference_key(&[&["1", "2"], &["3"], &[], &["5", "4", "5"], &["2"]]);
        let permuted = vec![
            team[3].clone(),
            team[0].clone(),
            team[4].clone(),
            team[2].clone(),
            team[1].clone(),
        ];
        assert_eq!(*cache.get(&team), direct_role_assignments(&team));
        assert_eq!(*cache.get(&permuted), direct_role_assignments(&permuted));
        assert_eq!(cache.len(), 1);

        let mut random = SplitMix64(0xCA_C4E);
        for _ in 0..200 {
            let key: Vec<Vec<String>> = (0..5)
                .map(|_| {
                    let count = random.index(4);
                    (0..count)
                        .map(|_| crate::team::ROLES[random.index(5)].to_owned())
                        .collect()
                })
                .collect();
            assert_eq!(*cache.get(&key), direct_role_assignments(&key), "{key:?}");
        }
    }

    #[test]
    fn role_cache_stays_within_its_capacity() {
        let cache = super::RoleAssignmentCache::with_capacity(2);
        let keys = [
            preference_key(&[&["1"], &["2"], &["3"], &["4"], &["5"]]),
            preference_key(&[&["1"], &["1"], &["3"], &["4"], &["5"]]),
            preference_key(&[&["2"], &["2"], &["2"], &["4"], &["5"]]),
            preference_key(&[&[], &[], &[], &[], &[]]),
        ];
        for key in &keys {
            assert_eq!(*cache.get(key), direct_role_assignments(key));
            assert!(cache.len() <= 2);
        }
        for key in &keys {
            assert_eq!(*cache.get(key), direct_role_assignments(key));
            assert!(cache.len() <= 2);
        }
    }

    #[test]
    fn fixed_ten_materializes_fallback_roles_only_for_the_chosen_tie() {
        let roles = ["5", "4", "3", "2", "1"];
        let players: Vec<_> = (0..10)
            .map(|i| player(format!("P{i}"), 1_500, &[roles[i % roles.len()]]))
            .collect();
        let shuffler = BalancedShuffler::default()
            .with_role_assignment_provider(Arc::new(RecordingProvider::default()))
            .with_tie_breaker(Arc::new(|count| {
                assert_eq!(count, 126);
                count - 1
            }));

        let (first, second) = shuffler.shuffle(&players).expect("fixed-ten shuffle");
        assert_eq!(team_names(&first), ["P0", "P6", "P7", "P8", "P9"]);
        assert_eq!(team_names(&second), ["P1", "P2", "P3", "P4", "P5"]);
        assert_eq!(
            first.role_assignments,
            role_list(&["5", "4", "3", "2", "1"])
        );
        assert_eq!(
            second.role_assignments,
            role_list(&["4", "3", "2", "1", "5"])
        );
        assert_eq!(shuffler.diagnostics().role_metrics_built, 2);
    }

    #[test]
    fn test_shuffle_rejects_nan_rating() {
        let roles = ["1", "2", "3", "4", "5"];
        let mut players: Vec<_> = (0..10)
            .map(|i| player(format!("P{i}"), 1_500, &[roles[i % roles.len()]]))
            .collect();
        players[0].glicko_rating = Some(f64::NAN);
        let shuffler = BalancedShuffler {
            use_glicko: true,
            ..BalancedShuffler::default()
        };
        assert!(matches!(
            shuffler.shuffle(&players),
            Err(ShufflerError::NoMatchupEvaluated)
        ));
    }
}
