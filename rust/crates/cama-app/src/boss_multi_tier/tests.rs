use super::*;
use crate::dig_bosses::{PINNACLE_BOSSES, pinnacle_by_id};
use cama_domain::dig_gear::GearSlot;
use std::collections::VecDeque;

/// Scripted dice: queued values first, then a constant.
#[derive(Clone, Debug, Default)]
pub(crate) struct SequenceEntropy {
    units: VecDeque<f64>,
    choices: VecDeque<usize>,
    integers: VecDeque<i32>,
    fallback_unit: f64,
}

impl SequenceEntropy {
    pub(crate) fn new(units: Vec<f64>, choices: Vec<usize>, integers: Vec<i32>) -> Self {
        Self {
            units: units.into(),
            choices: choices.into(),
            integers: integers.into(),
            fallback_unit: 0.99,
        }
    }

    pub(crate) fn constant(unit: f64) -> Self {
        Self {
            fallback_unit: unit,
            ..Self::default()
        }
    }
}

impl EntropyPort for SequenceEntropy {
    fn next_unit(&mut self) -> f64 {
        self.units.pop_front().unwrap_or(self.fallback_unit)
    }

    fn choose_index(&mut self, upper_bound: usize) -> usize {
        if upper_bound == 0 {
            return 0;
        }
        self.choices.pop_front().unwrap_or(0) % upper_bound
    }

    fn inclusive_i32(&mut self, minimum: i32, maximum: i32) -> i32 {
        self.integers
            .pop_front()
            .unwrap_or(minimum)
            .clamp(minimum, maximum)
    }
}

pub(crate) struct NoEconomyEvent;

impl EconomyEventPort for NoEconomyEvent {
    fn adjust_reward(&mut self, _guild_id: GuildId, amount: i64) -> i64 {
        amount
    }
}

pub(crate) struct NoBankruptcy;

impl BankruptcyPort for NoBankruptcy {
    fn apply_penalty(&mut self, _key: PlayerKey, positive_winnings: i64) -> BankruptcyAdjustment {
        BankruptcyAdjustment {
            penalized: positive_winnings,
            ..BankruptcyAdjustment::default()
        }
    }
}

#[derive(Default)]
pub(crate) struct RecordingOutcomeSink {
    notices: Vec<BossNotice>,
}

impl BossOutcomeSinkPort for RecordingOutcomeSink {
    fn emit(&mut self, notice: BossNotice) {
        self.notices.push(notice);
    }
}

struct MultiplyingEconomyEvent {
    multiplier: i64,
    calls: Vec<(GuildId, i64)>,
}

impl EconomyEventPort for MultiplyingEconomyEvent {
    fn adjust_reward(&mut self, guild_id: GuildId, amount: i64) -> i64 {
        self.calls.push((guild_id, amount));
        amount * self.multiplier
    }
}

#[derive(Default)]
struct HalvingBankruptcy {
    calls: Vec<(PlayerKey, i64)>,
}

impl BankruptcyPort for HalvingBankruptcy {
    fn apply_penalty(&mut self, key: PlayerKey, positive_winnings: i64) -> BankruptcyAdjustment {
        self.calls.push((key, positive_winnings));
        let penalized = positive_winnings / 2;
        BankruptcyAdjustment {
            penalized,
            penalty_applied: positive_winnings - penalized,
            ..BankruptcyAdjustment::default()
        }
    }
}

struct GearPiece {
    slot: GearSlot,
    durability: i32,
}

/// Worn gear with a fixed eight-coin repair bill.
#[derive(Default)]
struct FakeGear {
    pieces: BTreeMap<(PlayerKey, i64), GearPiece>,
    equipped: BTreeMap<(PlayerKey, GearSlot), i64>,
}

impl FakeGear {
    fn add_piece(&mut self, key: PlayerKey, slot: GearSlot, durability: i32) -> i64 {
        let id = i64::try_from(self.pieces.len() + 1).unwrap();
        self.pieces
            .insert((key, id), GearPiece { slot, durability });
        id
    }

    fn equip(&mut self, key: PlayerKey, gear_id: i64) {
        let slot = self.pieces[&(key, gear_id)].slot;
        self.equipped.insert((key, slot), gear_id);
    }

    fn durability(&self, key: PlayerKey, gear_id: i64) -> i32 {
        self.pieces[&(key, gear_id)].durability
    }
}

impl GearRepairPort for FakeGear {
    fn snapshot(&self, key: PlayerKey) -> GearSnapshot {
        let worn = self.equipped.iter().filter(|((owner, _), _)| *owner == key);
        GearSnapshot {
            gear_ids: worn.map(|(_, gear_id)| *gear_id).collect(),
            armor_id: self.equipped.get(&(key, GearSlot::Armor)).copied(),
        }
    }

    fn repair_bill(&self) -> i64 {
        8
    }

    /// Every worn piece loses one point; armor loses a second one in a loss.
    fn tick_resolved_fight(
        &mut self,
        key: PlayerKey,
        snapshot: &GearSnapshot,
        won: bool,
    ) -> GearWearResult {
        let extra = snapshot.armor_id.filter(|_| !won);
        let mut broken_ids = Vec::new();
        for gear_id in snapshot.gear_ids.iter().copied().chain(extra) {
            let Some(piece) = self.pieces.get_mut(&(key, gear_id)) else {
                continue;
            };
            if piece.durability > 0 {
                piece.durability -= 1;
                if piece.durability == 0 {
                    broken_ids.push(gear_id);
                }
            }
        }
        GearWearResult { broken_ids }
    }
}

#[derive(Default)]
struct InMemoryBossRepository {
    tunnels: BTreeMap<PlayerKey, TunnelState>,
    active_duels: BTreeMap<PlayerKey, PausedBossDuel>,
    echoes: BTreeMap<(GuildId, String), EchoRecord>,
    audits: Vec<BossAuditRecord>,
    fail_next_commit: bool,
}

impl InMemoryBossRepository {
    fn insert_tunnel(&mut self, key: PlayerKey, tunnel: TunnelState) {
        self.tunnels.insert(key, tunnel);
    }

    fn active_duel(&self, key: PlayerKey) -> Option<&PausedBossDuel> {
        self.active_duels.get(&key)
    }
}

impl BossRepositoryPort for InMemoryBossRepository {
    fn load_tunnel(&self, key: PlayerKey) -> Option<TunnelState> {
        self.tunnels.get(&key).cloned()
    }

    fn commit(
        &mut self,
        key: PlayerKey,
        expected_revision: u64,
        mut commit: RepositoryCommit,
    ) -> Result<(), RepositoryError> {
        if self.fail_next_commit {
            self.fail_next_commit = false;
            return Err(RepositoryError::Storage);
        }
        let current = self
            .tunnels
            .get(&key)
            .ok_or(RepositoryError::MissingTunnel)?;
        if current.revision != expected_revision {
            return Err(RepositoryError::Conflict);
        }
        if commit.paused_duel.is_some() && self.active_duels.contains_key(&key) {
            return Err(RepositoryError::DuelAlreadyActive);
        }
        commit.next_tunnel.revision = expected_revision.saturating_add(1);
        self.tunnels.insert(key, commit.next_tunnel);
        if let Some(audit) = commit.audit {
            self.audits.push(audit);
        }
        if let Some(echo) = commit.echo {
            self.echoes
                .insert((key.guild_id, echo.boss_id.clone()), echo);
        }
        if let Some(duel) = commit.paused_duel {
            self.active_duels.insert(key, duel);
        }
        Ok(())
    }

    fn claim_active_duel(
        &mut self,
        key: PlayerKey,
    ) -> Result<Option<PausedBossDuel>, RepositoryError> {
        Ok(self.active_duels.remove(&key))
    }

    fn restore_claimed_duel(
        &mut self,
        key: PlayerKey,
        duel: PausedBossDuel,
    ) -> Result<(), RepositoryError> {
        self.active_duels.entry(key).or_insert(duel);
        Ok(())
    }

    fn active_echo(&self, guild_id: GuildId, boss_id: &str, now: i64) -> Option<EchoRecord> {
        self.echoes
            .get(&(guild_id, boss_id.to_owned()))
            .filter(|echo| echo.weakened_until > now)
            .cloned()
    }
}

type TestService = BossMultiTierService<
    InMemoryBossRepository,
    SequenceEntropy,
    NoEconomyEvent,
    NoBankruptcy,
    FakeGear,
    RecordingOutcomeSink,
>;

const PLAYER_ID: i64 = 10_001;
const GUILD_ID: i64 = 777;
const NOW: i64 = 1_000_000;

#[test]
fn prestige_five_mechanics_have_live_prompts_and_resolve_all_outcomes() {
    for id in ["last_conductor", "neon_bailiff", "hollow_cantor"] {
        let boss = boss_by_id(id).expect("new boss");
        assert!(
            !stinger_by_id(boss.stinger_id)
                .unwrap()
                .flavor_on_loss
                .is_empty()
        );
        for mechanic_id in boss.mechanic_pool {
            let mechanic = mechanic_by_id(mechanic_id).expect("live mechanic");
            assert!(!mechanic.prompt_title.is_empty());
            assert!(!mechanic.prompt_description.is_empty());
            assert_eq!(mechanic.options.len(), 3);
            let expected_hp_change = |option: &MechanicOption| {
                option
                    .outcome_rolls
                    .iter()
                    .map(|roll| roll.probability * f64::from(roll.player_hp_delta))
                    .sum::<f64>()
            };
            let safe = expected_hp_change(&mechanic.options[mechanic.safe_option_index]);
            assert!(
                mechanic
                    .options
                    .iter()
                    .all(|option| expected_hp_change(option) <= safe),
                "{mechanic_id}: safe option must minimize expected HP loss"
            );
            for (index, option) in mechanic.options.iter().enumerate() {
                assert!(!mechanic_option_odds(mechanic_id, index).unwrap().is_empty());
                let mut cumulative = 0.0;
                for roll in &option.outcome_rolls {
                    assert!(!roll.narrative.is_empty());
                    let mut entropy =
                        SequenceEntropy::constant(cumulative + roll.probability / 2.0);
                    let outcome = apply_option_outcome(
                        option,
                        20,
                        30,
                        &CombatEffects::default(),
                        &mut entropy,
                    );
                    assert_eq!(outcome.player_hp, 20 + roll.player_hp_delta);
                    assert_eq!(outcome.boss_hp, 30 + roll.boss_hp_delta);
                    assert_eq!(outcome.narrative, roll.narrative);
                    cumulative += roll.probability;
                }
            }
        }
    }
}

#[test]
fn prestige_five_bosses_pause_resume_and_advance_through_their_phases() {
    for (depth, id) in [
        (150, "last_conductor"),
        (200, "neon_bailiff"),
        (275, "hollow_cantor"),
    ] {
        let mut service = test_service(0.99);
        for prestige in [4, 5] {
            service.entropy = SequenceEntropy::new(Vec::new(), vec![7], Vec::new());
            service
                .repository
                .insert_tunnel(key(), tunnel(depth - 1, prestige, 500));
            let selected = service.ensure_boss_locked(key(), depth).unwrap();
            assert_eq!(selected.boss_id == id, prestige == 5);
        }
        let mut current = tunnel(depth - 1, 5, 500);
        for earlier in BOSS_BOUNDARIES
            .into_iter()
            .filter(|earlier| *earlier < depth)
        {
            current.boss_progress.insert(
                earlier.to_string(),
                BossProgressValue::Legacy(BossStatus::Defeated),
            );
        }
        current
            .boss_progress
            .insert(depth.to_string(), entry(BossStatus::Active, id));
        service.repository.insert_tunnel(key(), current);
        let StartBossDuelOutcome::Paused(paused) = service
            .start_boss_duel(key(), RiskTier::Cautious, 0)
            .unwrap()
        else {
            panic!("new boss should pause for its authored mechanic");
        };
        assert_eq!(paused.boss_id, id);
        assert!(
            boss_by_id(id)
                .unwrap()
                .mechanic_pool
                .contains(&paused.mechanic_id.as_str())
        );
        let resolved = service
            .resume_boss_duel(key(), paused.pending_prompt.safe_option_index)
            .unwrap();
        assert!(resolved.round_log.iter().any(|round| {
            round
                .mechanic
                .as_ref()
                .is_some_and(|mechanic| mechanic.mechanic_id == paused.mechanic_id)
        }));
        assert!(service.repository.active_duel(key()).is_none());

        // Every hit lands and one blow fells the boss, so each phase is a win.
        service = service.with_combat_preparation(FixedCombatPreparation(winning_override()));
        service.entropy = SequenceEntropy::constant(0.0);
        for (before, after) in [
            (BossStatus::Active, BossStatus::PhaseOneDefeated),
            (BossStatus::PhaseOneDefeated, BossStatus::PhaseTwoDefeated),
            (BossStatus::PhaseTwoDefeated, BossStatus::Defeated),
        ] {
            let mut current = tunnel(depth - 1, 5, 500);
            for earlier in BOSS_BOUNDARIES
                .into_iter()
                .filter(|earlier| *earlier < depth)
            {
                current.boss_progress.insert(
                    earlier.to_string(),
                    BossProgressValue::Legacy(BossStatus::Defeated),
                );
            }
            current
                .boss_progress
                .insert(depth.to_string(), entry(before, id));
            service.repository.insert_tunnel(key(), current);
            let result = fight_through_prompt(&mut service, RiskTier::Cautious, 0);
            assert!(result.won);
            let current = service.repository.load_tunnel(key()).unwrap();
            let BossProgressValue::Entry(progress) = &current.boss_progress[&depth.to_string()]
            else {
                panic!("typed progress");
            };
            assert_eq!(progress.status, after);
            assert_eq!(progress.boss_id.as_deref(), Some(id));
        }
    }
}

#[test]
fn bundled_mechanic_catalog_preserves_authored_ogre_fireblast() {
    assert_eq!(MECHANIC_CATALOG.len(), 144);
    let mechanic = mechanic_by_id("ogre_fireblast").expect("Ogre mechanic is bundled");
    assert_eq!(mechanic.trigger_round, 3);
    assert_eq!(
        mechanic.prompt_title,
        "The Twin-Skulled chants a slow fire blast"
    );
    assert_eq!(
        mechanic.prompt_description,
        "Left head counts down. Right head forgot the number."
    );
    assert_eq!(
        mechanic
            .options
            .iter()
            .map(|option| option.label.as_str())
            .collect::<Vec<_>>(),
        [
            "Slap the left head",
            "Confuse both heads",
            "Stand in front and grin"
        ]
    );
    assert_eq!(mechanic.options[2].outcome_rolls[0].boss_hp_delta, -3);
    assert_eq!(
        mechanic.options[2].outcome_rolls[1].status_effect,
        Some(MechanicStatusEffect::Burn)
    );
}

fn key() -> PlayerKey {
    PlayerKey::new(PLAYER_ID, Some(GUILD_ID))
}

fn test_service(unit: f64) -> TestService {
    BossMultiTierService::new(
        InMemoryBossRepository::default(),
        SequenceEntropy::constant(unit),
        NOW,
        NoEconomyEvent,
        NoBankruptcy,
        FakeGear::default(),
        RecordingOutcomeSink::default(),
    )
}

#[derive(Clone, Copy, Debug)]
struct OneHpCombatPreparation;

impl BossCombatPreparationPort for OneHpCombatPreparation {
    fn prepare(
        &self,
        _request: BossCombatPreparationRequest<'_>,
        mut base_combat: CombatState,
    ) -> BossCombatPreparation {
        base_combat.player_hp = 1;
        BossCombatPreparation::neutral(base_combat)
    }
}

/// Replaces the authored base combat so a live duel's outcome is fixed.
#[derive(Clone, Debug)]
struct FixedCombatPreparation(CombatState);

impl BossCombatPreparationPort for FixedCombatPreparation {
    fn prepare(
        &self,
        _request: BossCombatPreparationRequest<'_>,
        _base_combat: CombatState,
    ) -> BossCombatPreparation {
        BossCombatPreparation::neutral(self.0.clone())
    }
}

fn entry(status: BossStatus, boss_id: &str) -> BossProgressValue {
    BossProgressValue::Entry(BossProgressEntry {
        status,
        boss_id: Some(boss_id.to_owned()),
        ..BossProgressEntry::default()
    })
}

/// Fight through the live start path, answering a mechanic prompt with its
/// safe option.
fn fight_through_prompt(service: &mut TestService, risk: RiskTier, wager: i64) -> ResolvedFight {
    match service
        .start_boss_duel(key(), risk, wager)
        .expect("duel starts")
    {
        StartBossDuelOutcome::Resolved(resolved) => resolved,
        StartBossDuelOutcome::Paused(paused) => {
            let safe = mechanic_by_id(&paused.mechanic_id)
                .expect("registered mechanic")
                .safe_option_index;
            service.resume_boss_duel(key(), safe).expect("duel resumes")
        }
    }
}

fn stored_boss_id(progress: &BossProgress, boundary: i32) -> Option<&str> {
    match progress.get(&boundary.to_string()) {
        Some(BossProgressValue::Entry(entry)) => entry.boss_id.as_deref(),
        _ => None,
    }
}

fn wounded_entry(
    status: BossStatus,
    boss_id: &str,
    hp_remaining: i32,
    hp_max: i32,
) -> BossProgressValue {
    BossProgressValue::Entry(BossProgressEntry {
        status,
        boss_id: Some(boss_id.to_owned()),
        hp_remaining: Some(hp_remaining),
        hp_max: Some(hp_max),
        last_engaged_at: Some(NOW),
        ..BossProgressEntry::default()
    })
}

fn tunnel(depth: i32, prestige_level: i32, balance: i64) -> TunnelState {
    TunnelState {
        depth,
        max_depth: depth,
        prestige_level,
        balance,
        ..TunnelState::default()
    }
}

fn seed_at_first_boss(service: &mut TestService) {
    service.repository.insert_tunnel(key(), tunnel(24, 0, 500));
}

fn set_progress(service: &mut TestService, progress: BossProgress, depth: i32) {
    let mut current = service
        .repository
        .load_tunnel(key())
        .expect("test tunnel exists");
    current.boss_progress = progress;
    current.depth = depth;
    current.max_depth = current.max_depth.max(depth);
    service.repository.insert_tunnel(key(), current);
}

fn add_default_gear(service: &mut TestService) -> (i64, i64, i64) {
    let weapon = service.gear_repair.add_piece(key(), GearSlot::Weapon, 20);
    let armor = service.gear_repair.add_piece(key(), GearSlot::Armor, 20);
    let boots = service.gear_repair.add_piece(key(), GearSlot::Boots, 20);
    service.gear_repair.equip(key(), weapon);
    service.gear_repair.equip(key(), armor);
    service.gear_repair.equip(key(), boots);
    (weapon, armor, boots)
}

fn seed_paused(
    service: &mut TestService,
    boss_id: &str,
    mechanic_id: &str,
    combat: CombatState,
    boss_hp_max: i32,
    snapshot: GearSnapshot,
) {
    let mechanic = mechanic_by_id(mechanic_id).expect("test mechanic is registered");
    let player_hp_max = combat.player_hp.max(1);
    let duel = PausedBossDuel {
        boss_id: boss_id.to_owned(),
        boundary: 25,
        mechanic_id: mechanic_id.to_owned(),
        risk_tier: RiskTier::Cautious,
        wager: 10,
        combat,
        round_num: 3,
        round_log: Vec::new(),
        pending_prompt: PendingPrompt::from(&mechanic),
        attempts_this_fight: 1,
        initial_win_chance: 0.5,
        payout_multiplier: 1.5,
        player_hp_max,
        boss_hp_max,
        starting_boss_hp: boss_hp_max,
        gear_snapshot: snapshot,
        forced_no_wager_phase: false,
        echo_applied: false,
        echo_killer_id: None,
        wager_escrowed: false,
    };
    // A real pause always follows the boss lock at its boundary.
    let mut tunnel = service
        .repository
        .load_tunnel(key())
        .expect("test tunnel exists");
    tunnel
        .boss_progress
        .insert("25".to_owned(), entry(BossStatus::Active, boss_id));
    service.repository.insert_tunnel(key(), tunnel);
    service
        .repository
        .restore_claimed_duel(key(), duel)
        .expect("test duel saves");
}

fn combat(player_hp: i32, boss_hp: i32, player_hit: f64, boss_hit: f64) -> CombatState {
    CombatState {
        player_hp,
        boss_hp,
        player_hit,
        player_damage: 1,
        boss_hit,
        boss_damage: 1,
        critical_chance: 0.0,
        critical_bonus: 0,
        effects: CombatEffects::default(),
    }
}

fn winning_override() -> CombatState {
    CombatState {
        player_hp: 100,
        boss_hp: 1,
        player_hit: 1.0,
        player_damage: 100,
        boss_hit: 1.0,
        boss_damage: 0,
        critical_chance: 0.0,
        critical_bonus: 0,
        effects: CombatEffects::default(),
    }
}

fn losing_override() -> CombatState {
    CombatState {
        player_hp: 1,
        boss_hp: 100,
        player_hit: 0.0,
        player_damage: 100,
        boss_hit: 1.0,
        boss_damage: 1,
        critical_chance: 0.0,
        critical_bonus: 0,
        effects: CombatEffects::default(),
    }
}

fn assert_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1.0e-9,
        "expected {actual} to equal {expected}"
    );
}

#[test]
fn test_pool_size_per_tier() {
    let expected = [
        (25, 3),
        (50, 3),
        (75, 3),
        (100, 3),
        (150, 8),
        (200, 8),
        (275, 8),
    ];
    for (tier, size) in expected {
        assert_eq!(boss_pool_for_tier(tier, 99).len(), size);
    }
}

#[test]
fn test_grandfathered_first() {
    let expected = [
        (25, "grothak"),
        (50, "crystalia"),
        (75, "magmus_rex"),
        (100, "void_warden"),
        (150, "sporeling_sovereign"),
        (200, "chronofrost"),
        (275, "nameless_depth"),
    ];
    for (tier, boss_id) in expected {
        assert_eq!(boss_pool_for_tier(tier, 99)[0].boss_id, boss_id);
    }
}

#[test]
fn test_every_boss_has_mechanic_and_stinger() {
    for boss in BOSSES {
        for mechanic_id in boss.mechanic_pool {
            assert!(mechanic_by_id(mechanic_id).is_some(), "{mechanic_id}");
        }
        assert!(
            stinger_by_id(boss.stinger_id).is_some(),
            "{}",
            boss.stinger_id
        );
    }
}

#[test]
fn test_pinnacle_phase_mechanics_are_registered() {
    for boss in PINNACLE_BOSSES {
        for phase in boss.phases {
            for mechanic_id in phase.mechanic_pool {
                let definition = mechanic_by_id(mechanic_id).expect(mechanic_id);
                assert!((1..=BOSS_ROUND_CAP).contains(&definition.trigger_round));
            }
        }
    }
}

#[test]
fn test_new_pinnacle_mechanics_are_registered() {
    let expected: BTreeSet<&str> = [
        "bastion_three_roads",
        "bastion_hidden_route",
        "bastion_fortify",
        "bastion_counter_siege",
        "bastion_throne_race",
        "bastion_last_reserve",
        "surveyor_marked_ground",
        "surveyor_false_landmark",
        "surveyor_memory_echo",
        "surveyor_folded_arena",
        "surveyor_corruption_ring",
        "surveyor_unwritten_end",
        "lantern_heat_cycle",
        "lantern_venting_protocol",
        "lantern_overclock",
        "lantern_gearstorm",
        "lantern_critical_mass",
        "lantern_infinite_feedback",
    ]
    .into_iter()
    .collect();
    let wired: BTreeSet<&str> = ["bastion_below", "pale_surveyor", "lantern_engine"]
        .into_iter()
        .flat_map(|id| pinnacle_by_id(id).expect("new pinnacle").phases)
        .flat_map(|phase| phase.mechanic_pool)
        .collect();
    assert_eq!(wired, expected);
    for mechanic_id in expected {
        let definition = mechanic_by_id(mechanic_id).expect("registered mechanic");
        let safe = &definition.options[definition.safe_option_index];
        assert_eq!(definition.options.len(), 3);
        assert!(
            safe.outcome_rolls
                .iter()
                .all(|roll| roll.status_effect.is_none() && roll.skip_next_round_for.is_none())
        );
    }
}

#[test]
fn test_king_feast_safe_option_is_a_low_risk_positioning_choice() {
    let definition = mechanic_by_id("king_feast").expect("king feast");
    assert_eq!(definition.safe_option_index, 2);
    let copy = definition
        .options
        .iter()
        .map(|option| format!("{} {}", option.label, option.flavor))
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    assert!(
        ["pocket", "ration", "loaf", "inventory"]
            .iter()
            .all(|word| !copy.contains(word))
    );
    let safe = &definition.options[2];
    let odds = safe
        .outcome_rolls
        .iter()
        .map(|roll| (roll.probability, roll.player_hp_delta, roll.boss_hp_delta))
        .collect::<Vec<_>>();
    assert_eq!(odds, [(0.75, 0, 0), (0.25, -1, -1)]);
    assert!(
        safe.outcome_rolls
            .iter()
            .all(|roll| roll.status_effect.is_none() && roll.skip_next_round_for.is_none())
    );
}

#[test]
fn test_existing_pinnacle_safe_choice_and_risk_regressions() {
    assert_eq!(
        mechanic_by_id("king_deathbed").expect("mechanic").options[0].outcome_rolls[0]
            .boss_hp_delta,
        -1
    );
    assert!(
        mechanic_by_id("hollow_walls_close")
            .expect("mechanic")
            .options[1]
            .label
            .to_ascii_lowercase()
            .starts_with("risk")
    );
    assert_eq!(
        mechanic_by_id("digger_phasing")
            .expect("mechanic")
            .safe_option_index,
        0
    );
    for mechanic_id in ["digger_pickaxe_duel", "digger_tunnel_collapse"] {
        assert!(
            mechanic_by_id(mechanic_id).expect("mechanic").options[2]
                .outcome_rolls
                .iter()
                .any(|outcome| outcome.player_hp_delta <= -3)
        );
    }
    assert_eq!(
        mechanic_by_id("digger_last_excavation")
            .expect("mechanic")
            .trigger_round,
        4
    );
}

fn assert_hollow_safe_option(mechanic_id: &str, safe_option_index: usize) {
    let definition = mechanic_by_id(mechanic_id).expect("hollow mechanic");
    assert_eq!(definition.safe_option_index, safe_option_index);
    let damage: Vec<f64> = definition
        .options
        .iter()
        .map(|option| {
            option
                .outcome_rolls
                .iter()
                .map(|roll| roll.probability * f64::from(-roll.player_hp_delta))
                .sum()
        })
        .collect();
    assert!(
        damage
            .iter()
            .enumerate()
            .all(|(index, value)| index == safe_option_index || damage[safe_option_index] < *value)
    );
    assert!(
        definition.options[safe_option_index]
            .outcome_rolls
            .iter()
            .all(|roll| roll.status_effect.is_none())
    );
}

#[test]
fn test_hollowforged_safe_options_minimize_expected_player_damage_hollow_shape_shift_1() {
    assert_hollow_safe_option("hollow_shape_shift", 1);
}

#[test]
fn test_hollowforged_safe_options_minimize_expected_player_damage_hollow_many_voices_2() {
    assert_hollow_safe_option("hollow_many_voices", 2);
}

#[test]
fn test_boss_ids_unique() {
    let ids: BTreeSet<&str> = BOSSES.iter().map(|boss| boss.boss_id).collect();
    assert_eq!(ids.len(), BOSSES.len());
    assert_eq!(ids.len(), 36);
}

#[test]
fn test_three_options_each() {
    for boss in BOSSES {
        for mechanic_id in boss.mechanic_pool {
            let mechanic = mechanic_by_id(mechanic_id).expect("registered mechanic");
            assert_eq!(mechanic.options.len(), 3, "{mechanic_id}");
        }
    }
}

#[test]
fn test_probabilities_sum_to_one() {
    for boss in BOSSES {
        for mechanic_id in boss.mechanic_pool {
            let mechanic = mechanic_by_id(mechanic_id).expect("registered mechanic");
            for option in mechanic.options {
                let total: f64 = option
                    .outcome_rolls
                    .iter()
                    .map(|roll| roll.probability)
                    .sum();
                assert_close(total, 1.0);
            }
        }
    }
}

#[test]
fn test_safe_option_idx_in_range() {
    for boss in BOSSES {
        for mechanic_id in boss.mechanic_pool {
            let mechanic = mechanic_by_id(mechanic_id).expect("registered mechanic");
            assert!(mechanic.safe_option_index < 3, "{mechanic_id}");
        }
    }
}

#[test]
fn test_ensure_locks_on_first_call() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let first = service
        .ensure_boss_locked(key(), 25)
        .expect("first lock succeeds")
        .boss_id;
    let stored = service
        .repository
        .load_tunnel(key())
        .expect("tunnel remains");
    assert_eq!(stored_boss_id(&stored.boss_progress, 25), Some(first));
    let second = service
        .ensure_boss_locked(key(), 25)
        .expect("second lock succeeds")
        .boss_id;
    assert_eq!(first, second);
}

#[test]
fn test_rolls_when_locked_boss_id_is_empty() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let mut progress = canonical_boss_progress();
    progress.insert("25".to_owned(), entry(BossStatus::Active, ""));
    set_progress(&mut service, progress, 24);
    let boss = service
        .ensure_boss_locked(key(), 25)
        .expect("empty lock is replaced");
    assert_eq!(boss.boss_id, "grothak");
    let stored = service
        .repository
        .load_tunnel(key())
        .expect("tunnel remains");
    assert_eq!(stored_boss_id(&stored.boss_progress, 25), Some("grothak"));
}

#[test]
fn test_fight_boss_locks_boss_id_when_empty() {
    let mut service =
        test_service(0.01).with_combat_preparation(FixedCombatPreparation(winning_override()));
    seed_at_first_boss(&mut service);
    let mut progress = canonical_boss_progress();
    progress.insert("25".to_owned(), entry(BossStatus::Active, ""));
    set_progress(&mut service, progress, 24);
    let result = fight_through_prompt(&mut service, RiskTier::Cautious, 10);
    assert!(result.won);
    assert_eq!(result.boss_id, "grothak");
    assert!(
        service
            .repository
            .active_echo(key().guild_id, "grothak", NOW)
            .is_some()
    );
}

#[test]
fn test_distribution_across_many_tunnels() {
    let mut repository = InMemoryBossRepository::default();
    for player_id in 0..3 {
        repository.insert_tunnel(
            PlayerKey::new(player_id, Some(GUILD_ID)),
            tunnel(24, 0, 500),
        );
    }
    let entropy = SequenceEntropy::new(Vec::new(), vec![0, 1, 2], Vec::new());
    let mut service = BossMultiTierService::new(
        repository,
        entropy,
        NOW,
        NoEconomyEvent,
        NoBankruptcy,
        FakeGear::default(),
        RecordingOutcomeSink::default(),
    );
    let mut seen = BTreeSet::new();
    for player_id in 0..3 {
        let selected = service
            .ensure_boss_locked(PlayerKey::new(player_id, Some(GUILD_ID)), 25)
            .expect("lock succeeds");
        seen.insert(selected.boss_id);
    }
    assert_eq!(seen, BTreeSet::from(["grothak", "ogre_magi", "pudge"]));
}

#[test]
fn test_reads_legacy_string_format() {
    let mut progress = BossProgress::new();
    progress.insert(
        "25".to_owned(),
        BossProgressValue::Legacy(BossStatus::Defeated),
    );
    progress.insert(
        "50".to_owned(),
        BossProgressValue::Legacy(BossStatus::Active),
    );
    let normalized = progress_statuses(&progress);
    assert_eq!(normalized[&25], BossStatus::Defeated);
    assert_eq!(normalized[&50], BossStatus::Active);
}

#[test]
fn test_reads_new_dict_format() {
    let mut progress = BossProgress::new();
    progress.insert("25".to_owned(), entry(BossStatus::Defeated, "pudge"));
    progress.insert("50".to_owned(), entry(BossStatus::Active, "crystalia"));
    let normalized = progress_statuses(&progress);
    assert_eq!(normalized[&25], BossStatus::Defeated);
    assert_eq!(normalized[&50], BossStatus::Active);
}

#[test]
fn test_ensure_boss_locked_rolls_for_legacy_progress() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let mut progress = canonical_boss_progress();
    progress.insert(
        "25".to_owned(),
        BossProgressValue::Legacy(BossStatus::Active),
    );
    set_progress(&mut service, progress, 24);
    let boss = service
        .ensure_boss_locked(key(), 25)
        .expect("legacy progress is locked");
    assert_eq!(boss.boss_id, "grothak");
    let stored = service
        .repository
        .load_tunnel(key())
        .expect("tunnel remains");
    assert_eq!(stored_boss_id(&stored.boss_progress, 25), Some("grothak"));
}

#[test]
fn test_ensure_boss_locked_keeps_new_format_boss() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let mut progress = canonical_boss_progress();
    progress.insert("25".to_owned(), entry(BossStatus::Active, "pudge"));
    set_progress(&mut service, progress, 24);
    let boss = service
        .ensure_boss_locked(key(), 25)
        .expect("stored lock is kept");
    assert_eq!(boss.boss_id, "pudge");
}

#[test]
fn test_resume_clears_state_row() {
    let mut service = test_service(0.0);
    seed_at_first_boss(&mut service);
    let mut progress = canonical_boss_progress();
    progress.insert("25".to_owned(), entry(BossStatus::Active, "grothak"));
    set_progress(&mut service, progress, 24);
    seed_paused(
        &mut service,
        "grothak",
        "grothak_earthquake",
        combat(3, 3, 0.60, 0.30),
        3,
        GearSnapshot::default(),
    );
    let result = service.resume_boss_duel(key(), 0).expect("resume resolves");
    let mechanic = result
        .round_log
        .iter()
        .find_map(|round| round.mechanic.as_ref())
        .expect("selected mechanic is recorded");
    assert_eq!(mechanic.mechanic_id, "grothak_earthquake");
    assert_eq!(mechanic.option_label, "Brace against the wall");
    assert!(!mechanic.narrative.is_empty());
    assert!(service.repository.active_duel(key()).is_none());
}

#[test]
fn test_voluntary_free_duel_uses_seventy_percent_accuracy() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let outcome = service
        .start_boss_duel(key(), RiskTier::Cautious, 0)
        .expect("duel starts");
    let StartBossDuelOutcome::Paused(paused) = outcome else {
        panic!("expected a prompt");
    };
    assert_close(paused.combat.player_hit, 0.42);
}

#[test]
fn test_forced_no_wager_phase_keeps_its_full_accuracy() {
    let mut service = test_service(0.99);
    service.repository.insert_tunnel(key(), tunnel(24, 2, 500));
    let mut progress = canonical_boss_progress();
    progress.insert("25".to_owned(), entry(BossStatus::Active, "grothak"));
    set_progress(&mut service, progress, 24);
    let outcome = service
        .start_boss_duel(key(), RiskTier::Cautious, 0)
        .expect("forced free phase starts");
    let StartBossDuelOutcome::Paused(paused) = outcome else {
        panic!("expected a prompt");
    };
    assert!(paused.forced_no_wager_phase);
    assert_close(paused.combat.player_hit, 0.55);
}

#[test]
fn test_paused_duel_snapshots_equipped_ring() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let ring = service.gear_repair.add_piece(key(), GearSlot::Ring, 20);
    service.gear_repair.equip(key(), ring);
    let outcome = service
        .start_boss_duel(key(), RiskTier::Cautious, 0)
        .expect("duel starts");
    let StartBossDuelOutcome::Paused(paused) = outcome else {
        panic!("expected a prompt");
    };
    assert!(paused.gear_snapshot.gear_ids.contains(&ring));
}

#[test]
fn test_resume_loss_ticks_snapshot_armor_twice_after_a_gear_swap() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let (weapon, armor, boots) = add_default_gear(&mut service);
    let replacement = service.gear_repair.add_piece(key(), GearSlot::Armor, 20);
    let snapshot = service.gear_repair.snapshot(key());
    seed_paused(
        &mut service,
        "grothak",
        "grothak_earthquake",
        combat(1, 3, 0.0, 1.0),
        3,
        snapshot,
    );
    service.gear_repair.equip(key(), replacement);
    let result = service.resume_boss_duel(key(), 0).expect("resume resolves");
    assert!(!result.won);
    assert_eq!(service.gear_repair.durability(key(), armor), 18);
    assert_eq!(service.gear_repair.durability(key(), weapon), 19);
    assert_eq!(service.gear_repair.durability(key(), boots), 19);
    assert_eq!(service.gear_repair.durability(key(), replacement), 20);
}

#[test]
fn test_resume_claims_duel_atomically() {
    let mut service = test_service(0.0);
    seed_at_first_boss(&mut service);
    seed_paused(
        &mut service,
        "grothak",
        "grothak_earthquake",
        combat(3, 3, 0.60, 0.30),
        3,
        GearSnapshot::default(),
    );
    service
        .resume_boss_duel(key(), 0)
        .expect("first resume claims and resolves");
    assert_eq!(
        service.resume_boss_duel(key(), 0),
        Err(BossServiceError::NoActiveDuel)
    );
}

#[test]
fn test_failed_resume_settlement_keeps_the_paused_duel_for_retry() {
    let mut service = test_service(0.0);
    seed_at_first_boss(&mut service);
    seed_paused(
        &mut service,
        "grothak",
        "grothak_earthquake",
        combat(3, 3, 0.60, 0.30),
        3,
        GearSnapshot::default(),
    );
    service.repository.fail_next_commit = true;
    assert!(service.resume_boss_duel(key(), 0).is_err());
    assert!(
        service.repository.active_duel(key()).is_some(),
        "a failed settlement must not drop the paused duel"
    );
    service
        .resume_boss_duel(key(), 0)
        .expect("retry resolves the restored duel");
    assert_eq!(service.repository.active_duel(key()), None);
}

#[test]
fn test_resume_without_state_errors() {
    let mut service = test_service(0.0);
    seed_at_first_boss(&mut service);
    assert_eq!(
        service.resume_boss_duel(key(), 0),
        Err(BossServiceError::NoActiveDuel)
    );
}

#[test]
fn test_start_validation_errors() {
    let mut service = test_service(0.99);
    assert_eq!(
        service.start_boss_duel(key(), RiskTier::Cautious, 0),
        Err(BossServiceError::MissingTunnel)
    );
    service.repository.insert_tunnel(key(), tunnel(0, 0, 500));
    assert_eq!(
        service.start_boss_duel(key(), RiskTier::Cautious, 0),
        Err(BossServiceError::NotAtBossBoundary)
    );
}

#[test]
fn test_pending_prompt_shape() {
    let mut service = test_service(0.5);
    seed_at_first_boss(&mut service);
    let outcome = service
        .start_boss_duel(key(), RiskTier::Cautious, 10)
        .expect("duel starts");
    let StartBossDuelOutcome::Paused(paused) = outcome else {
        panic!("expected a prompt");
    };
    assert!(!paused.pending_prompt.mechanic_id.is_empty());
    assert!(!paused.pending_prompt.prompt_title.is_empty());
    assert_eq!(paused.pending_prompt.options.len(), 3);
    for (index, option) in paused.pending_prompt.options.iter().enumerate() {
        assert_eq!(option.option_index, index);
        assert!(!option.label.is_empty());
    }
    assert_eq!(paused.round_num, 2);
    assert_eq!(paused.round_log.len(), 1);
    assert!(service.repository.active_duel(key()).is_some());
}

#[test]
fn interactive_round_one_loss_resolves_before_prompt() {
    let mut service = test_service(0.99).with_combat_preparation(OneHpCombatPreparation);
    service.entropy = SequenceEntropy::new(vec![0.99, 0.0], Vec::new(), Vec::new());
    seed_at_first_boss(&mut service);

    let outcome = service
        .start_boss_duel(key(), RiskTier::Cautious, 0)
        .expect("opening loss resolves");
    let StartBossDuelOutcome::Resolved(result) = outcome else {
        panic!("a lethal opening exchange must resolve before prompting");
    };
    assert!(!result.won);
    assert_eq!(result.round_log.len(), 1);
    assert!(service.repository.active_duel(key()).is_none());
}

fn assert_regular_mechanic_round_is_normalized(authored_round: u8) {
    let mut mechanic = mechanic_by_id("grothak_earthquake").expect("registered mechanic");
    mechanic.trigger_round = authored_round;
    assert_eq!(regular_mechanic_trigger_round(&mechanic), 2);

    let mut service = test_service(0.5);
    seed_at_first_boss(&mut service);
    let StartBossDuelOutcome::Paused(paused) = service
        .start_boss_duel(key(), RiskTier::Cautious, 0)
        .expect("regular duel pauses")
    else {
        panic!("viable regular fight must pause");
    };
    assert_eq!(paused.round_num, 2);
    assert_eq!(paused.round_log.len(), 1);
}

#[test]
fn mechanic_authored_round_one_interrupts_before_second_round() {
    assert_regular_mechanic_round_is_normalized(1);
}

#[test]
fn mechanic_authored_round_five_interrupts_before_second_round() {
    assert_regular_mechanic_round_is_normalized(5);
}

#[test]
fn test_start_boss_duel_reads_persisted_hp() {
    let mut service = test_service(0.5);
    seed_at_first_boss(&mut service);
    let mut progress = canonical_boss_progress();
    progress.insert(
        "25".to_owned(),
        wounded_entry(BossStatus::Active, "grothak", 1, 12),
    );
    set_progress(&mut service, progress, 24);
    let outcome = service
        .start_boss_duel(key(), RiskTier::Cautious, 10)
        .expect("duel resolves");
    let StartBossDuelOutcome::Resolved(result) = outcome else {
        panic!("wounded boss should die before the prompt");
    };
    assert!(result.won);
}

#[test]
fn test_resumed_duel_preserves_active_boss_max_hp() {
    let mut service = test_service(0.5);
    seed_at_first_boss(&mut service);
    let mut progress = canonical_boss_progress();
    progress.insert(
        "25".to_owned(),
        wounded_entry(BossStatus::Active, "grothak", 10, 20),
    );
    set_progress(&mut service, progress, 24);
    let outcome = service
        .start_boss_duel(key(), RiskTier::Cautious, 10)
        .expect("duel pauses");
    let StartBossDuelOutcome::Paused(paused) = outcome else {
        panic!("expected a prompt");
    };
    assert_eq!(paused.combat.boss_hp, 9);
    assert_eq!(paused.boss_hp_max, 20);
    service.entropy = SequenceEntropy::constant(0.99);
    let result = service
        .resume_boss_duel(key(), paused.pending_prompt.safe_option_index)
        .expect("resume resolves");
    assert!(!result.won);
    let fresh = service
        .repository
        .load_tunnel(key())
        .expect("tunnel remains");
    let BossProgressValue::Entry(saved) = &fresh.boss_progress["25"] else {
        panic!("progress remains detailed");
    };
    assert_eq!(saved.hp_remaining, Some(9));
    assert_eq!(saved.hp_max, Some(20));
}

#[test]
fn scout_free_odds_match_live_preparation_at_accuracy_floor_and_forced_phases() {
    for status in [BossStatus::Active, BossStatus::PhaseOneDefeated] {
        let mut service = test_service(0.99);
        let mut current = tunnel(24, 10, 500);
        current.lanterns = 1;
        current
            .boss_progress
            .insert("25".to_owned(), wounded_entry(status, "grothak", 1, 10));
        service.repository.insert_tunnel(key(), current);
        let scouted = service.scout_boss(key()).expect("scout");
        let fresh = service.repository.load_tunnel(key()).expect("tunnel");
        let boss = boss_by_id("grothak").expect("boss");
        for risk in [RiskTier::Cautious, RiskTier::Bold, RiskTier::Reckless] {
            let (combat, _, _, _) = service.build_combat(BuildCombatRequest {
                key: key(),
                tunnel: &mut fresh.clone(),
                boss,
                boundary: 25,
                risk,
                wager: 0,
                echo_applied: false,
                consume_phase_event: false,
            });
            assert_eq!(
                scouted.odds.for_risk(risk).free_fight_chance,
                combat_win_probability(&combat),
                "{status:?} {risk:?}"
            );
        }
    }
}

#[test]
fn test_scout_uses_active_boss_hp_for_every_risk_tier() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let mut progress = canonical_boss_progress();
    progress.insert(
        "25".to_owned(),
        wounded_entry(BossStatus::Active, "grothak", 7, 12),
    );
    set_progress(&mut service, progress, 24);
    let mut current = service
        .repository
        .load_tunnel(key())
        .expect("tunnel exists");
    current.lanterns = 1;
    service.repository.insert_tunnel(key(), current);
    let result = service.scout_boss(key()).expect("scout succeeds");
    assert_eq!(result.odds.for_risk(RiskTier::Cautious).boss_hp, 7);
    assert_eq!(result.odds.for_risk(RiskTier::Bold).boss_hp, 7);
    assert_eq!(result.odds.for_risk(RiskTier::Reckless).boss_hp, 7);
}

#[test]
fn test_loss_write_preserves_other_boundaries() {
    let mut service = test_service(0.99);
    service.repository.insert_tunnel(key(), tunnel(49, 0, 500));
    let mut progress = canonical_boss_progress();
    progress.insert("25".to_owned(), entry(BossStatus::Defeated, "grothak"));
    progress.insert("50".to_owned(), entry(BossStatus::Active, "crystalia"));
    progress.insert(
        "100".to_owned(),
        wounded_entry(BossStatus::Active, "void_warden", 2, 10),
    );
    set_progress(&mut service, progress, 49);
    let result = fight_through_prompt(&mut service, RiskTier::Cautious, 10);
    assert!(!result.won);
    let fresh = service
        .repository
        .load_tunnel(key())
        .expect("tunnel remains");
    let BossProgressValue::Entry(saved) = &fresh.boss_progress["100"] else {
        panic!("unrelated entry remains detailed");
    };
    assert_eq!(saved.hp_remaining, Some(2));
    assert_eq!(saved.hp_max, Some(10));
}

#[test]
fn test_applies_player_hp_delta() {
    let mechanic = mechanic_by_id("pudge_hook").expect("pudge mechanic");
    let mut entropy = SequenceEntropy::constant(0.0);
    let outcome = apply_option_outcome(
        &mechanic.options[0],
        5,
        5,
        &CombatEffects::default(),
        &mut entropy,
    );
    assert_eq!(outcome.player_hp, 5);
    assert_eq!(outcome.boss_hp, 5);
}

#[test]
fn test_applies_boss_hp_delta() {
    let mechanic = mechanic_by_id("pudge_hook").expect("pudge mechanic");
    let mut entropy = SequenceEntropy::constant(0.0);
    let outcome = apply_option_outcome(
        &mechanic.options[2],
        5,
        5,
        &CombatEffects::default(),
        &mut entropy,
    );
    assert_eq!(outcome.player_hp, 5);
    assert_eq!(outcome.boss_hp, 1);
}

#[test]
fn test_applies_skip_next_round() {
    let mechanic = mechanic_by_id("pudge_hook").expect("pudge mechanic");
    let mut entropy = SequenceEntropy::constant(0.99);
    let outcome = apply_option_outcome(
        &mechanic.options[1],
        5,
        5,
        &CombatEffects::default(),
        &mut entropy,
    );
    assert_eq!(outcome.effects.skip_next_round_for, Some(Combatant::Player));
}

#[test]
fn test_applies_status_effect() {
    let mechanic = mechanic_by_id("cm_frostbite").expect("frostbite mechanic");
    let mut entropy = SequenceEntropy::constant(0.99);
    let outcome = apply_option_outcome(
        &mechanic.options[1],
        5,
        5,
        &CombatEffects::default(),
        &mut entropy,
    );
    assert!(outcome.effects.frostbite_next_round);
}

fn combat_for_effect_test(effects: CombatEffects) -> CombatState {
    CombatState {
        player_hp: 5,
        boss_hp: 10,
        player_hit: 0.0,
        player_damage: 1,
        boss_hit: 0.0,
        boss_damage: 1,
        critical_chance: 0.0,
        critical_bonus: 0,
        effects,
    }
}

#[test]
fn test_python_trophy_relic_round_effects() {
    let mut venom = combat_for_effect_test(CombatEffects {
        trophy_venom_rounds: 4,
        ..CombatEffects::default()
    });
    let (record, terminal) = run_round(2, &mut venom, &mut SequenceEntropy::constant(0.99));
    assert_eq!(terminal, None);
    assert_eq!(venom.boss_hp, 9);
    assert!(record.effect_log.venom);

    let mut forewarned = combat_for_effect_test(CombatEffects {
        trophy_forewarned: true,
        ..CombatEffects::default()
    });
    forewarned.boss_hit = 1.0;
    let (record, _) = run_round(1, &mut forewarned, &mut SequenceEntropy::constant(0.0));
    assert_eq!(forewarned.player_hp, 5);
    assert!(record.effect_log.forewarned);
    let (record, _) = run_round(2, &mut forewarned, &mut SequenceEntropy::constant(0.0));
    assert_eq!(forewarned.player_hp, 4);
    assert!(!record.effect_log.forewarned);

    let mut lifesteal = combat_for_effect_test(CombatEffects {
        trophy_start_hp: Some(3),
        trophy_lifesteal: true,
        ..CombatEffects::default()
    });
    lifesteal.player_hp = 2;
    lifesteal.player_hit = 1.0;
    let (record, _) = run_round(1, &mut lifesteal, &mut SequenceEntropy::constant(0.0));
    assert_eq!(lifesteal.player_hp, 3);
    assert!(record.effect_log.lifesteal);
    assert!(!lifesteal.effects.trophy_lifesteal);

    let mut regrowth = combat_for_effect_test(CombatEffects {
        trophy_start_hp: Some(5),
        trophy_regrowth: true,
        ..CombatEffects::default()
    });
    regrowth.player_hp = 3;
    let (record, _) = run_round(2, &mut regrowth, &mut SequenceEntropy::constant(0.99));
    assert_eq!(regrowth.player_hp, 4);
    assert!(record.effect_log.regrowth);

    let mut laststand = combat_for_effect_test(CombatEffects {
        trophy_laststand: true,
        ..CombatEffects::default()
    });
    laststand.player_hp = 1;
    laststand.player_hit = 1.0;
    let (record, _) = run_round(2, &mut laststand, &mut SequenceEntropy::constant(0.0));
    assert_eq!(laststand.boss_hp, 8);
    assert!(record.effect_log.laststand);
}

#[test]
fn test_berserk_gambler_bottled_quake_and_deaths_door_match_python() {
    let mut combat = combat_for_effect_test(CombatEffects {
        relic_berserk_rage: Some(0),
        relic_double_hit: true,
        relic_bottled_quake: true,
        ..CombatEffects::default()
    });
    combat.player_hit = 1.0;
    combat.boss_hit = 1.0;
    combat.player_hp = 20;
    combat.boss_hp = 100;
    let (first, _) = run_round(1, &mut combat, &mut SequenceEntropy::constant(0.0));
    assert_eq!(combat.boss_hp, 96); // (1 base + 1 quake) doubled.
    assert!(first.effect_log.bottled_quake);
    assert!(first.effect_log.double_hit);
    assert_eq!(combat.effects.relic_berserk_rage, Some(1));
    combat.effects.relic_double_hit = false;
    let (second, _) = run_round(2, &mut combat, &mut SequenceEntropy::constant(0.0));
    assert_eq!(combat.boss_hp, 94); // 1 base + 1 rage.
    assert_eq!(second.effect_log.berserk_bonus, 1);
    let (third, _) = run_round(3, &mut combat, &mut SequenceEntropy::constant(0.0));
    assert_eq!(combat.boss_hp, 91); // rage caps at +2.
    assert_eq!(third.effect_log.berserk_bonus, 2);

    let mut saved = combat_for_effect_test(CombatEffects {
        bleed_rounds_remaining: 1,
        relic_deaths_door: true,
        ..CombatEffects::default()
    });
    saved.player_hp = 1;
    let (record, terminal) = run_round(
        1,
        &mut saved,
        &mut SequenceEntropy::new(vec![0.0, 0.99, 0.99], vec![], vec![]),
    );
    assert_eq!(terminal, None);
    assert_eq!(saved.player_hp, 1);
    assert!(record.effect_log.deaths_door);
    assert!(!saved.effects.relic_deaths_door);
}

#[test]
fn test_deaths_door_is_one_shot_and_gamblers_edge_needs_its_roll() {
    let mut doomed = combat_for_effect_test(CombatEffects {
        relic_deaths_door: true,
        ..CombatEffects::default()
    });
    doomed.player_hp = 1;
    doomed.boss_hit = 1.0;
    doomed.boss_damage = 5;
    let (first, terminal) = run_round(1, &mut doomed, &mut SequenceEntropy::constant(0.0));
    assert_eq!(terminal, None);
    assert_eq!(doomed.player_hp, 1);
    assert!(first.effect_log.deaths_door);
    let (second, terminal) = run_round(2, &mut doomed, &mut SequenceEntropy::constant(0.0));
    assert_eq!(terminal, Some(false));
    assert!(!second.effect_log.deaths_door);

    let mut gambler = combat_for_effect_test(CombatEffects {
        relic_double_hit: true,
        ..CombatEffects::default()
    });
    gambler.player_hit = 1.0;
    let (record, _) = run_round(1, &mut gambler, &mut SequenceEntropy::constant(0.99));
    assert_eq!(gambler.boss_hp, 9);
    assert!(record.player_hit);
    assert!(!record.effect_log.double_hit);
}

#[test]
fn test_mechanic_defenses_have_python_precedence_and_are_one_shot() {
    let option = MechanicOption {
        label: "Take it".to_owned(),
        flavor: "Test".to_owned(),
        outcome_rolls: vec![OutcomeRoll {
            probability: 1.0,
            player_hp_delta: 0,
            boss_hp_delta: 0,
            skip_next_round_for: Some(Combatant::Player),
            status_effect: Some(MechanicStatusEffect::Burn),
            narrative: "Burned.".to_owned(),
        }],
    };
    let effects = CombatEffects {
        relic_paper_crane: true,
        gear_block_first_status: true,
        gear_block_first_skip: true,
        ..CombatEffects::default()
    };
    let first = apply_option_outcome(&option, 5, 5, &effects, &mut SequenceEntropy::constant(0.0));
    assert_eq!(
        first.effects.paper_crane_blocked,
        Some(MechanicStatusEffect::Burn)
    );
    assert!(first.effects.gear_block_first_status);
    assert!(first.effects.anchor_boots_blocked);
    assert_eq!(first.effects.burn_rounds_remaining, 0);
    assert_eq!(first.effects.skip_next_round_for, None);
    let second = apply_option_outcome(
        &option,
        5,
        5,
        &first.effects,
        &mut SequenceEntropy::constant(0.0),
    );
    assert_eq!(
        second.effects.nullweave_blocked,
        Some(MechanicStatusEffect::Burn)
    );
    assert_eq!(second.effects.burn_rounds_remaining, 0);
}

#[test]
fn test_unique_gear_round_effects_and_red_thread_consumption() {
    let mut combat = combat_for_effect_test(CombatEffects {
        trophy_start_hp: Some(5),
        gear_reflect_first_hit: true,
        gear_springheel_counter: true,
        gear_heal_first_crit: true,
        gear_reroll_first_miss: true,
        ..CombatEffects::default()
    });
    combat.player_hp = 4;
    combat.player_hit = 0.5;
    combat.boss_hit = 1.0;
    combat.critical_chance = 1.0;
    combat.critical_bonus = 1;
    let mut entropy = SequenceEntropy::new(vec![0.9, 0.2, 0.0, 0.0], vec![], vec![]);
    let (record, _) = run_round(1, &mut combat, &mut entropy);
    assert!(record.player_hit);
    assert!(record.effect_log.red_thread_reroll);
    assert!(record.effect_log.blood_locket_heal);
    assert!(record.effect_log.briarplate_reflect);
    assert_eq!(combat.player_hp, 4); // heal to 5, then the boss hits for 1.
    assert_eq!(combat.boss_hp, 7); // 2 crit damage plus 1 reflected.
    assert!(!combat.effects.gear_reroll_first_miss);
    assert!(!combat.effects.gear_heal_first_crit);
    assert!(!combat.effects.gear_reflect_first_hit);

    let mut counter = combat_for_effect_test(CombatEffects {
        gear_springheel_counter: true,
        ..CombatEffects::default()
    });
    let (record, _) = run_round(1, &mut counter, &mut SequenceEntropy::constant(0.99));
    assert_eq!(counter.boss_hp, 9);
    assert!(record.effect_log.springheel_counter);

    let mut silenced = combat_for_effect_test(CombatEffects {
        silenced_next_round: true,
        gear_reroll_first_miss: true,
        ..CombatEffects::default()
    });
    silenced.player_hit = 0.5;
    let (record, _) = run_round(1, &mut silenced, &mut SequenceEntropy::constant(0.9));
    assert!(!record.effect_log.red_thread_reroll);
    assert!(silenced.effects.gear_reroll_first_miss);
}

#[test]
fn test_halves_next_new_wager_and_consumes_curse() {
    let mut service = test_service(0.5);
    seed_at_first_boss(&mut service);
    let mut current = service
        .repository
        .load_tunnel(key())
        .expect("tunnel exists");
    current
        .stinger_curse
        .insert(CurseKind::HalveNextWager, "crystal_maiden");
    service.repository.insert_tunnel(key(), current);
    let outcome = service
        .start_boss_duel(key(), RiskTier::Cautious, 101)
        .expect("duel starts");
    let StartBossDuelOutcome::Paused(paused) = outcome else {
        panic!("expected a prompt");
    };
    assert_eq!(paused.wager, 51);
    let fresh = service
        .repository
        .load_tunnel(key())
        .expect("tunnel remains");
    assert!(!fresh.stinger_curse.contains(CurseKind::HalveNextWager));
}

#[test]
fn test_halves_legacy_fight_wager_and_consumes_curse() {
    let mut service = test_service(0.999);
    seed_at_first_boss(&mut service);
    let mut current = service
        .repository
        .load_tunnel(key())
        .expect("tunnel exists");
    current
        .stinger_curse
        .insert(CurseKind::HalveNextWager, "crystal_maiden");
    service.repository.insert_tunnel(key(), current);
    let result = fight_through_prompt(&mut service, RiskTier::Cautious, 101);
    assert!(!result.won);
    assert_eq!(result.jc_delta, -51);
    let fresh = service
        .repository
        .load_tunnel(key())
        .expect("tunnel remains");
    assert_eq!(fresh.balance, 449);
    assert!(!fresh.stinger_curse.contains(CurseKind::HalveNextWager));
}

#[test]
fn test_no_scout_curse_blocks_once_without_consuming_lantern() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let mut current = service
        .repository
        .load_tunnel(key())
        .expect("tunnel exists");
    current.lanterns = 1;
    current
        .stinger_curse
        .insert(CurseKind::NoScoutNextDig, "spectre");
    service.repository.insert_tunnel(key(), current);
    assert_eq!(
        service.scout_boss(key()),
        Err(BossServiceError::ScoutCurseBlocked)
    );
    let after_block = service
        .repository
        .load_tunnel(key())
        .expect("tunnel remains");
    assert_eq!(after_block.lanterns, 1);
    assert!(
        !after_block
            .stinger_curse
            .contains(CurseKind::NoScoutNextDig)
    );
    service.scout_boss(key()).expect("second scout succeeds");
    assert_eq!(
        service
            .repository
            .load_tunnel(key())
            .expect("tunnel remains")
            .lanterns,
        0
    );
}

#[test]
fn test_new_additive_knockback_flavor_describes_extra_distance() {
    for stinger_id in ["cairn_aftershock", "saltveil_pressgang"] {
        let flavor = stinger_by_id(stinger_id)
            .expect("stinger exists")
            .flavor_on_loss
            .to_lowercase();
        assert!(flavor.contains("farther"));
    }
}

#[test]
fn test_extra_knockback_widens_loss() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let mut progress = canonical_boss_progress();
    progress.insert("25".to_owned(), entry(BossStatus::Active, "pudge"));
    set_progress(&mut service, progress, 24);
    seed_paused(
        &mut service,
        "pudge",
        "pudge_hook",
        combat(1, 4, 0.60, 0.30),
        4,
        GearSnapshot::default(),
    );
    let result = service.resume_boss_duel(key(), 2).expect("resume resolves");
    assert!(!result.won);
    assert_eq!(
        result.extra_knockback,
        stinger_by_id("pudge_drag")
            .expect("pudge stinger")
            .extra_knockback
    );
}

#[test]
fn test_cursed_status_written_on_loss() {
    let mut service =
        test_service(0.999).with_combat_preparation(FixedCombatPreparation(losing_override()));
    seed_at_first_boss(&mut service);
    let mut progress = canonical_boss_progress();
    progress.insert("25".to_owned(), entry(BossStatus::Active, "ogre_magi"));
    set_progress(&mut service, progress, 24);
    let result = fight_through_prompt(&mut service, RiskTier::Cautious, 10);
    assert!(!result.won);
    assert_eq!(result.extra_cooldown_seconds, 900);
    let fresh = service
        .repository
        .load_tunnel(key())
        .expect("tunnel remains");
    assert!(fresh.stinger_curse.active.is_empty());
}

#[test]
fn test_cursed_status_writes_when_configured() {
    let mut service =
        test_service(0.999).with_combat_preparation(FixedCombatPreparation(losing_override()));
    service.repository.insert_tunnel(key(), tunnel(49, 0, 500));
    let mut progress = canonical_boss_progress();
    progress.insert("25".to_owned(), entry(BossStatus::Defeated, "grothak"));
    progress.insert("50".to_owned(), entry(BossStatus::Active, "crystal_maiden"));
    set_progress(&mut service, progress, 49);
    let result = fight_through_prompt(&mut service, RiskTier::Cautious, 10);
    assert!(!result.won);
    let fresh = service
        .repository
        .load_tunnel(key())
        .expect("tunnel remains");
    assert!(fresh.stinger_curse.contains(CurseKind::HalveNextWager));
}

#[test]
fn test_echo_written_under_specific_boss_id() {
    let mut service =
        test_service(0.0).with_combat_preparation(FixedCombatPreparation(winning_override()));
    seed_at_first_boss(&mut service);
    let mut progress = canonical_boss_progress();
    progress.insert("25".to_owned(), entry(BossStatus::Active, "pudge"));
    set_progress(&mut service, progress, 24);
    let result = fight_through_prompt(&mut service, RiskTier::Cautious, 10);
    assert!(result.won);
    assert!(
        service
            .repository
            .active_echo(key().guild_id, "pudge", NOW)
            .is_some()
    );
    assert!(
        service
            .repository
            .active_echo(key().guild_id, "grothak", NOW)
            .is_none()
    );
    assert!(
        service
            .repository
            .active_echo(key().guild_id, "ogre_magi", NOW)
            .is_none()
    );
}

#[test]
fn test_win_applies_economy_event_and_bankruptcy_debuff() {
    let mut repository = InMemoryBossRepository::default();
    repository.insert_tunnel(key(), tunnel(24, 0, 500));
    let mut service = BossMultiTierService::new(
        repository,
        SequenceEntropy::constant(0.01),
        NOW,
        MultiplyingEconomyEvent {
            multiplier: 2,
            calls: Vec::new(),
        },
        HalvingBankruptcy::default(),
        FakeGear::default(),
        RecordingOutcomeSink::default(),
    )
    .with_combat_preparation(FixedCombatPreparation(winning_override()));
    let result = match service
        .start_boss_duel(key(), RiskTier::Cautious, 0)
        .expect("duel starts")
    {
        StartBossDuelOutcome::Resolved(resolved) => resolved,
        StartBossDuelOutcome::Paused(_) => panic!("a one-hit win resolves before any mechanic"),
    };
    assert!(result.won);
    let base = boss_base_reward(25, 0);
    assert_eq!(result.gross_payout, 2 * base);
    let full = scale_positive_dig_jc(2 * base);
    assert_eq!(result.jc_delta, full / 2);
    assert_eq!(result.bankruptcy_penalty, full - full / 2);
    assert_eq!(service.economy_event.calls, vec![(key().guild_id, base)]);
}

#[test]
fn regular_win_enters_phase_two_only_from_prestige_two() {
    for (prestige, expected) in [(1, BossStatus::Defeated), (2, BossStatus::PhaseOneDefeated)] {
        let mut service =
            test_service(0.01).with_combat_preparation(FixedCombatPreparation(winning_override()));
        service
            .repository
            .insert_tunnel(key(), tunnel(24, prestige, 500));
        let result = fight_through_prompt(&mut service, RiskTier::Cautious, 0);
        assert!(result.won);
        let current = service.repository.load_tunnel(key()).unwrap();
        assert_eq!(
            current.boss_progress["25"].status(),
            expected,
            "P{prestige}"
        );
    }
}

fn progress_with_hp(hp_remaining: i32, hp_max: i32, last_engaged_at: Option<i64>) -> BossProgress {
    BossProgress::from([(
        "25".to_owned(),
        BossProgressValue::Entry(BossProgressEntry {
            hp_remaining: Some(hp_remaining),
            hp_max: Some(hp_max),
            last_engaged_at,
            ..BossProgressEntry::default()
        }),
    )])
}

#[test]
fn persisted_hp_falls_back_to_fresh_without_a_wounded_entry() {
    assert_eq!(
        resolve_persisted_hp(&BossProgress::new(), 25, 10, 0),
        (10, 10)
    );
    let legacy = BossProgress::from([(
        "25".to_owned(),
        BossProgressValue::Legacy(BossStatus::Active),
    )]);
    assert_eq!(resolve_persisted_hp(&legacy, 25, 10, 0), (10, 10));
}

#[test]
fn persisted_hp_regenerates_one_point_per_complete_day_up_to_its_cap() {
    let wounded = progress_with_hp(4, 12, Some(0));
    assert_eq!(resolve_persisted_hp(&wounded, 25, 12, 0), (4, 12));
    assert_eq!(resolve_persisted_hp(&wounded, 25, 12, 86_399).0, 4);
    assert_eq!(resolve_persisted_hp(&wounded, 25, 12, 3 * 86_400).0, 7);
    assert_eq!(
        resolve_persisted_hp(&wounded, 25, 12, 100 * 86_400),
        (12, 12)
    );
}

#[test]
fn persisted_hp_keeps_the_active_boss_cap_when_the_fresh_cap_changes() {
    let wounded = progress_with_hp(7, 12, Some(0));
    assert_eq!(resolve_persisted_hp(&wounded, 25, 9, 0), (7, 12));
    assert_eq!(resolve_persisted_hp(&wounded, 25, 15, 0), (7, 12));
    assert_eq!(resolve_persisted_hp(&wounded, 25, 9, 2 * 86_400), (9, 12));
    assert_eq!(
        resolve_persisted_hp(&progress_with_hp(20, 12, None), 25, 15, 0),
        (12, 12)
    );
}

#[test]
fn persisting_boss_hp_writes_the_wound_and_keeps_the_phase_status() {
    let mut progress = BossProgress::new();
    persist_boss_hp(&mut progress, 25, "grothak", 3, 10, "loss", 42);
    let BossProgressValue::Entry(stored) = &progress["25"] else {
        panic!("entry expected")
    };
    assert_eq!(stored.hp_remaining, Some(3));
    assert_eq!(stored.hp_max, Some(10));
    assert_eq!(stored.last_engaged_at, Some(42));
    assert_eq!(stored.last_outcome.as_deref(), Some("loss"));
    assert!(stored.first_meet_seen);
    assert_eq!(stored.status, BossStatus::Active);
    assert_eq!(stored.boss_id.as_deref(), Some("grothak"));

    let mut progress = BossProgress::from([(
        "25".to_owned(),
        BossProgressValue::Entry(BossProgressEntry {
            status: BossStatus::PhaseOneDefeated,
            boss_id: Some("pudge".to_owned()),
            ..BossProgressEntry::default()
        }),
    )]);
    persist_boss_hp(&mut progress, 25, "pudge", 2, 8, "loss", 100);
    assert_eq!(progress["25"].status(), BossStatus::PhaseOneDefeated);
}

#[test]
fn every_boss_stinger_and_phase_event_resolves_in_the_live_catalogs() {
    for boss in &BOSSES {
        assert!(
            stinger_by_id(boss.stinger_id).is_some(),
            "{} stinger {}",
            boss.boss_id,
            boss.stinger_id
        );
    }
    assert!(PHASE_TRANSITION_EVENTS.len() >= 4);
    let ids: BTreeSet<_> = PHASE_TRANSITION_EVENTS
        .iter()
        .map(|event| event.id)
        .collect();
    assert_eq!(ids.len(), PHASE_TRANSITION_EVENTS.len());
}

#[test]
fn test_free_fight_loss_repair_bill_floors_at_live_balance() {
    let mut service =
        test_service(0.5).with_combat_preparation(FixedCombatPreparation(losing_override()));
    service.repository.insert_tunnel(key(), tunnel(24, 0, 2));
    assert!(service.gear_repair.repair_bill() > 2);
    let result = fight_through_prompt(&mut service, RiskTier::Cautious, 0);
    assert!(!result.won);
    assert_eq!(result.jc_delta, -2);
    assert_eq!(
        service
            .repository
            .load_tunnel(key())
            .expect("tunnel remains")
            .balance,
        0
    );
}

#[test]
fn test_paused_wager_is_escrowed_and_a_drained_loss_takes_nothing_more() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let StartBossDuelOutcome::Paused(paused) = service
        .start_boss_duel(key(), RiskTier::Cautious, 40)
        .expect("duel starts")
    else {
        panic!("expected the duel to pause on its mechanic");
    };
    assert!(paused.wager_escrowed);
    let mut drained = service.repository.load_tunnel(key()).expect("tunnel");
    assert_eq!(drained.balance, 460, "the stake is escrowed at the pause");
    drained.balance = 0;
    service.repository.insert_tunnel(key(), drained);
    let resolved = service
        .resume_boss_duel(key(), paused.pending_prompt.safe_option_index)
        .expect("resume resolves");
    assert!(!resolved.won);
    assert_eq!(resolved.jc_delta, -40);
    assert_eq!(
        service
            .repository
            .load_tunnel(key())
            .expect("tunnel")
            .balance,
        0
    );
}

#[test]
fn test_halving_curse_is_consumed_with_the_escrow_not_before() {
    let mut service = test_service(0.99);
    let mut cursed = tunnel(24, 0, 500);
    cursed
        .stinger_curse
        .insert(CurseKind::HalveNextWager, "grothak");
    service.repository.insert_tunnel(key(), cursed);
    let StartBossDuelOutcome::Paused(paused) = service
        .start_boss_duel(key(), RiskTier::Cautious, 41)
        .expect("duel starts")
    else {
        panic!("expected the duel to pause on its mechanic");
    };
    assert_eq!(paused.wager, 21);
    let after = service.repository.load_tunnel(key()).expect("tunnel");
    assert_eq!(after.balance, 479);
    assert!(!after.stinger_curse.contains(CurseKind::HalveNextWager));
}

#[test]
fn test_resume_after_leaving_the_boundary_neither_restores_depth_nor_pays() {
    let mut service = test_service(0.99);
    seed_at_first_boss(&mut service);
    let StartBossDuelOutcome::Paused(paused) = service
        .start_boss_duel(key(), RiskTier::Cautious, 40)
        .expect("duel starts")
    else {
        panic!("expected the duel to pause on its mechanic");
    };
    // The tunnel is reset while the prompt is open, as an abandon would.
    let mut reset = service.repository.load_tunnel(key()).expect("tunnel");
    reset.depth = 0;
    reset.boss_progress = canonical_boss_progress();
    service.repository.insert_tunnel(key(), reset);
    assert_eq!(
        service.resume_boss_duel(key(), paused.pending_prompt.safe_option_index),
        Err(BossServiceError::FightResolvedElsewhere)
    );
    let after = service.repository.load_tunnel(key()).expect("tunnel");
    assert_eq!(after.depth, 0, "the depth is not restored");
    assert_eq!(after.balance, 460, "the escrowed stake is not paid back");
    assert!(service.repository.audits.is_empty());
}
