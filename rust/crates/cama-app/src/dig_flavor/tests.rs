use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use super::*;

const USER_ID: i64 = 10_001;
const GUILD_ID: i64 = 123;

#[derive(Default)]
struct MemoryRepositoryState {
    balances: BTreeMap<(i64, i64), i64>,
    names: BTreeMap<(i64, i64), String>,
    tunnels: BTreeMap<(i64, i64), TunnelFlavorState>,
    memories: BTreeMap<(i64, i64), String>,
    actions: Vec<DigAction>,
}

/// Keeps everything the flavor service reads and writes in memory.
#[derive(Default)]
struct MemoryDigFlavorRepository {
    state: Mutex<MemoryRepositoryState>,
}

impl MemoryDigFlavorRepository {
    fn register_player(&self, discord_id: i64, guild_id: i64, name: &str, balance: i64) {
        let mut state = self
            .state
            .lock()
            .expect("memory repository is not poisoned");
        state.balances.insert((discord_id, guild_id), balance);
        state.names.insert((discord_id, guild_id), name.to_owned());
    }

    fn create_tunnel(&self, discord_id: i64, guild_id: i64, name: &str) {
        self.state
            .lock()
            .expect("memory repository is not poisoned")
            .tunnels
            .insert(
                (discord_id, guild_id),
                TunnelFlavorState {
                    tunnel_name: name.to_owned(),
                    ..TunnelFlavorState::default()
                },
            );
    }

    fn balance(&self, discord_id: i64, guild_id: i64) -> i64 {
        *self
            .state
            .lock()
            .expect("memory repository is not poisoned")
            .balances
            .get(&(discord_id, guild_id))
            .unwrap_or(&0)
    }

    fn dm_memory(&self, discord_id: i64, guild_id: i64) -> String {
        self.state
            .lock()
            .expect("memory repository is not poisoned")
            .memories
            .get(&(discord_id, guild_id))
            .cloned()
            .unwrap_or_default()
    }

    fn write_dm_memory(&self, discord_id: i64, guild_id: i64, value: &str) {
        let value = truncate_utf8_bytes(value, MEMORY_MAX_BYTES);
        self.state
            .lock()
            .expect("memory repository is not poisoned")
            .memories
            .insert((discord_id, guild_id), value);
    }
}

impl DigFlavorDataPort for MemoryDigFlavorRepository {
    fn gather(&self, discord_id: i64, guild_id: i64) -> Result<GatheredFlavorData, String> {
        let state = self.state.lock().map_err(|error| error.to_string())?;
        let names = state
            .names
            .iter()
            .filter(|((_, action_guild), _)| *action_guild == guild_id)
            .map(|((id, _), name)| (*id, name.clone()))
            .collect();
        let social_actions = state
            .actions
            .iter()
            .filter(|action| {
                action.guild_id == guild_id
                    && (action.actor_id == discord_id || action.target_id == Some(discord_id))
                    && matches!(action.action_type.as_str(), "sabotage" | "help" | "cheer")
            })
            .cloned()
            .collect();
        let recent_actions = state
            .actions
            .iter()
            .filter(|action| {
                action.guild_id == guild_id
                    && (action.actor_id == discord_id || action.target_id == Some(discord_id))
            })
            .cloned()
            .collect();
        Ok(GatheredFlavorData {
            tunnel: state.tunnels.get(&(discord_id, guild_id)).cloned(),
            balance: *state.balances.get(&(discord_id, guild_id)).unwrap_or(&0),
            social_actions,
            recent_actions,
            player_rank: 0,
            names,
        })
    }

    fn add_balance(&self, discord_id: i64, guild_id: i64, delta: i64) -> Result<(), String> {
        let mut state = self.state.lock().map_err(|error| error.to_string())?;
        *state.balances.entry((discord_id, guild_id)).or_default() += delta;
        Ok(())
    }

    fn set_dm_memory(&self, discord_id: i64, guild_id: i64, value: &str) -> Result<(), String> {
        self.write_dm_memory(discord_id, guild_id, value);
        Ok(())
    }
}

// tests/test_dig_npcs.py::TestRosterIntegrity::test_roster_is_non_empty

// tests/test_dig_npcs.py::TestRosterIntegrity::test_npc_ids_are_unique

fn validation_context() -> (BTreeSet<String>, &'static str, f64) {
    (
        BTreeSet::from(["crystal_golem".to_owned(), "void_seam".to_owned()]),
        "industrial_grim",
        5.0,
    )
}

fn valid_args() -> FlavorToolArgs {
    FlavorToolArgs {
        narrative: Some("The walls weep dust.".to_owned()),
        tone: Some("industrial_grim".to_owned()),
        ..FlavorToolArgs::default()
    }
}

#[test]
fn test_valid_minimal_args_returns_result() {
    let (events, tone, cap) = validation_context();
    let result = validate_flavor_args(&valid_args(), &events, tone, cap).expect("valid payload");
    assert_eq!(result.narrative, "The walls weep dust.");
    assert_eq!(result.tone, "industrial_grim");
    assert_eq!(result.flavor_bonus_pct, 0.0);
    assert_eq!(result.npc_appearance, None);
    assert_eq!(result.picked_event_id, None);
    assert_eq!(result.memory_update, None);
}

#[test]
fn flavor_tool_projection_accepts_finite_numeric_strings_like_python() {
    let values = BTreeMap::from([
        (
            "narrative".to_owned(),
            AiValue::Text("The walls weep dust.".to_owned()),
        ),
        (
            "flavor_bonus_pct".to_owned(),
            AiValue::Text(" 2.5 ".to_owned()),
        ),
    ]);

    assert_eq!(
        flavor_tool_args_from_values(&values).flavor_bonus_pct,
        Some(2.5)
    );

    for invalid in ["NaN", "Infinity", "not-a-number"] {
        let invalid_values = BTreeMap::from([(
            "flavor_bonus_pct".to_owned(),
            AiValue::Text(invalid.to_owned()),
        )]);
        assert_eq!(
            flavor_tool_args_from_values(&invalid_values).flavor_bonus_pct,
            None
        );
    }
}

#[test]
fn test_empty_narrative_rejected() {
    let (events, tone, cap) = validation_context();
    let mut args = valid_args();
    args.narrative = Some("  ".to_owned());
    assert_eq!(validate_flavor_args(&args, &events, tone, cap), None);
}

#[test]
fn test_numbers_in_narrative_rejected() {
    let (events, tone, cap) = validation_context();
    let mut args = valid_args();
    args.narrative = Some("You earned 5 JC.".to_owned());
    assert_eq!(validate_flavor_args(&args, &events, tone, cap), None);
}

#[test]
fn test_long_narrative_truncated() {
    let (events, _, cap) = validation_context();
    let mut args = valid_args();
    args.narrative = Some("x ".repeat(400));
    args.tone = Some("cosmic_dread".to_owned());
    let result = validate_flavor_args(&args, &events, "cosmic_dread", cap).expect("valid payload");
    assert!(result.narrative.chars().count() <= NARRATIVE_MAX_CHARS);
    assert!(result.narrative.ends_with("..."));
}

#[test]
fn test_invalid_tone_falls_back_to_rolled() {
    let (events, _, cap) = validation_context();
    let mut args = valid_args();
    args.tone = Some("made_up_tone".to_owned());
    let result = validate_flavor_args(&args, &events, "cosmic_dread", cap).expect("valid payload");
    assert_eq!(result.tone, "cosmic_dread");
}

macro_rules! bonus_clamp_case {
    ($name:ident, $raw:expr, $cap:expr, $expected:expr) => {
        #[test]
        fn $name() {
            let (events, tone, _) = validation_context();
            let mut args = valid_args();
            args.flavor_bonus_pct = Some($raw);
            let result = validate_flavor_args(&args, &events, tone, $cap).expect("valid payload");
            assert_eq!(result.flavor_bonus_pct, $expected);
        }
    };
}

bonus_clamp_case!(test_flavor_bonus_clamped_to_cap_3_0_5_0_3_0, 3.0, 5.0, 3.0);
bonus_clamp_case!(
    test_flavor_bonus_clamped_to_cap_12_0_5_0_5_0,
    12.0,
    5.0,
    5.0
);
bonus_clamp_case!(
    test_flavor_bonus_clamped_to_cap_negative_12_0_5_0_negative_5_0,
    -12.0,
    5.0,
    -5.0
);

#[test]
fn test_picked_event_must_be_in_allow_list() {
    let (events, tone, cap) = validation_context();
    let mut args = valid_args();
    args.picked_event_id = Some("made_up_event".to_owned());
    let result = validate_flavor_args(&args, &events, tone, cap).expect("valid payload");
    assert_eq!(result.picked_event_id, None);
}

#[test]
fn test_picked_event_passes_when_in_list() {
    let (events, tone, cap) = validation_context();
    let mut args = valid_args();
    args.picked_event_id = Some("crystal_golem".to_owned());
    let result = validate_flavor_args(&args, &events, tone, cap).expect("valid payload");
    assert_eq!(result.picked_event_id.as_deref(), Some("crystal_golem"));
}

#[test]
fn test_npc_appearance_renders() {
    let (events, tone, cap) = validation_context();
    let mut args = valid_args();
    args.npc_appearance = Some(NpcAppearance {
        id_or_name: "the_old_hand".to_owned(),
        line: "Walked away from worse.".to_owned(),
    });
    let result = validate_flavor_args(&args, &events, tone, cap).expect("valid payload");
    assert_eq!(result.npc_appearance, args.npc_appearance);
}

#[test]
fn test_npc_appearance_missing_line_dropped() {
    let (events, tone, cap) = validation_context();
    let mut args = valid_args();
    args.npc_appearance = Some(NpcAppearance {
        id_or_name: "the_old_hand".to_owned(),
        line: String::new(),
    });
    let result = validate_flavor_args(&args, &events, tone, cap).expect("valid payload");
    assert_eq!(result.npc_appearance, None);
}

#[test]
fn test_memory_update_truncated_to_byte_cap() {
    let (events, tone, cap) = validation_context();
    let mut args = valid_args();
    args.memory_update = Some("🪨".repeat(MEMORY_MAX_BYTES));
    let result = validate_flavor_args(&args, &events, tone, cap).expect("valid payload");
    assert!(result.memory_update.expect("memory").len() <= MEMORY_MAX_BYTES);
}

#[test]
fn test_narrate_dig_ai_schema_preserves_python_nested_contract() {
    let tool = narrate_dig_ai_tool_definition();
    assert_eq!(tool.name, NARRATE_DIG_TOOL_NAME);
    assert_eq!(tool.required, vec!["narrative", "tone"]);
    assert_eq!(tool.additional_properties, None);

    let bonus = tool
        .properties
        .iter()
        .find(|property| property.name == "flavor_bonus_pct")
        .expect("numeric flavor bonus property");
    assert_eq!(bonus.schema, AiToolPropertySchema::Number);

    let npc = tool
        .properties
        .iter()
        .find(|property| property.name == "npc_appearance")
        .expect("nested NPC property");
    let AiToolPropertySchema::Object {
        properties,
        required,
        additional_properties,
    } = &npc.schema
    else {
        panic!("npc_appearance must be an object schema");
    };
    assert_eq!(
        properties
            .iter()
            .map(|property| property.name.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["id_or_name", "line"])
    );
    // Python leaves the nested object open and does not declare nested
    // required fields; post-call validation requires the complete pair.
    assert!(required.is_empty());
    assert_eq!(*additional_properties, None);
}

struct RecordingAi {
    requests: Mutex<Vec<DigFlavorRequest>>,
    response: Result<DigToolCallResult, String>,
}

#[derive(Default)]
struct ReceiptMemoryRepository {
    receipt: Mutex<Option<FlavorDeliveryReceipt>>,
    apply_calls: Mutex<usize>,
}

impl DigFlavorDataPort for ReceiptMemoryRepository {
    fn gather(&self, _discord_id: i64, _guild_id: i64) -> Result<GatheredFlavorData, String> {
        Ok(GatheredFlavorData::default())
    }

    fn add_balance(&self, _discord_id: i64, _guild_id: i64, _delta: i64) -> Result<(), String> {
        Ok(())
    }

    fn set_dm_memory(&self, _discord_id: i64, _guild_id: i64, _value: &str) -> Result<(), String> {
        Ok(())
    }

    fn get_flavor_receipt(
        &self,
        _dig_action_id: i64,
        _discord_id: i64,
        _guild_id: i64,
    ) -> Result<Option<FlavorDeliveryReceipt>, String> {
        Ok(self.receipt.lock().expect("receipt mutex").clone())
    }

    fn apply_flavor_receipt(
        &self,
        receipt: FlavorDeliveryReceipt,
        _discord_id: i64,
        _guild_id: i64,
    ) -> Result<FlavorDeliveryReceipt, String> {
        *self.apply_calls.lock().expect("apply calls mutex") += 1;
        *self.receipt.lock().expect("receipt mutex") = Some(receipt.clone());
        Ok(receipt)
    }
}

impl RecordingAi {
    fn success(args: FlavorToolArgs) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            response: Ok(DigToolCallResult {
                tool_name: NARRATE_DIG_TOOL_NAME.to_owned(),
                tool_args: args,
            }),
        }
    }

    fn request_count(&self) -> usize {
        self.requests.lock().expect("requests mutex").len()
    }

    fn request(&self, index: usize) -> DigFlavorRequest {
        self.requests.lock().expect("requests mutex")[index].clone()
    }
}

impl DigFlavorAiPort for RecordingAi {
    fn call_with_tools(&self, request: DigFlavorRequest) -> Result<DigToolCallResult, String> {
        self.requests
            .lock()
            .map_err(|error| error.to_string())?
            .push(request);
        self.response.clone()
    }
}

#[derive(Clone)]
struct FixedContext {
    calls: Arc<Mutex<usize>>,
}

impl Default for FixedContext {
    fn default() -> Self {
        Self {
            calls: Arc::new(Mutex::new(0)),
        }
    }
}

impl DigFlavorContextPort for FixedContext {
    fn build(&self, _discord_id: i64, _guild_id: i64) -> Result<DigDmContext, String> {
        *self.calls.lock().map_err(|error| error.to_string())? += 1;
        Ok(DigDmContext {
            last_match_summary: "No recent inhouse matches.".to_owned(),
            economy_state: "No outstanding loan.".to_owned(),
            server_activity: "Server is quiet.".to_owned(),
            ..DigDmContext::default()
        })
    }
}

struct FixedConfig(bool);

impl DigFlavorConfigPort for FixedConfig {
    fn ai_enabled(&self, _guild_id: i64) -> Result<bool, String> {
        Ok(self.0)
    }
}

struct FixedRng;

impl DigFlavorRng for FixedRng {
    fn choose_tone(&mut self, _tone_count: usize) -> usize {
        1
    }

    fn sample(&mut self) -> f64 {
        0.84
    }
}

fn default_ai_args() -> FlavorToolArgs {
    FlavorToolArgs {
        narrative: Some("The walls listen. They have always listened.".to_owned()),
        tone: Some("cryptic_folkloric".to_owned()),
        ..FlavorToolArgs::default()
    }
}

fn registered_repository(balance: i64) -> Arc<MemoryDigFlavorRepository> {
    let repository = Arc::new(MemoryDigFlavorRepository::default());
    repository.register_player(USER_ID, GUILD_ID, "Player10001", balance);
    repository.create_tunnel(USER_ID, GUILD_ID, "Test Tunnel");
    repository
}

fn service_with(
    ai: Arc<RecordingAi>,
    repository: Arc<MemoryDigFlavorRepository>,
    context: Arc<FixedContext>,
) -> DigFlavorService {
    DigFlavorService::new(ai, repository, context, Box::new(FixedRng))
}

#[test]
fn test_flavor_replays_durable_receipt_without_second_ai_call() {
    let repository = Arc::new(ReceiptMemoryRepository {
        receipt: Mutex::new(Some(FlavorDeliveryReceipt {
            source_action_id: 77,
            state: FlavorDeliveryState::Applied,
            narrative: Some("The seam answers twice.".to_owned()),
            tone: Some("industrial_grim".to_owned()),
            callback_reference: Some("old dust".to_owned()),
            npc_appearance: Some(FlavorDeliveryNpcAppearance {
                id_or_name: "the_old_hand".to_owned(),
                line: "Keep the lamp low.".to_owned(),
            }),
            picked_event_id: Some("old_seam".to_owned()),
            memory_update: Some("The seam answered twice.".to_owned()),
            bonus: FlavorBonusReceipt { delta: 3 },
        })),
        ..ReceiptMemoryRepository::default()
    });
    let ai = Arc::new(RecordingAi::success(FlavorToolArgs {
        narrative: Some("This must never be requested.".to_owned()),
        tone: Some("industrial_grim".to_owned()),
        ..FlavorToolArgs::default()
    }));
    let service = DigFlavorService::new(
        ai.clone(),
        repository.clone(),
        Arc::new(FixedContext::default()),
        Box::new(FixedRng),
    );
    let mut result = DigFlavorOutcome {
        dig_action_id: Some(77),
        jc_earned: 15,
        depth_after: 10,
        ..DigFlavorOutcome::default()
    };
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(ai.request_count(), 0);
    assert_eq!(
        result.llm_narrative.as_deref(),
        Some("The seam answers twice.")
    );
    assert_eq!(result.llm_jc_delta, Some(3));
    assert_eq!(result.llm_picked_event_id.as_deref(), Some("old_seam"));
    assert_eq!(*repository.apply_calls.lock().expect("apply calls"), 0);
}

fn ordinary_outcome(jc_earned: i64) -> DigFlavorOutcome {
    DigFlavorOutcome {
        success: true,
        advance: 3,
        jc_earned,
        depth_after: 10,
        ..DigFlavorOutcome::default()
    }
}

#[test]
fn test_flavor_adds_narrative_keys() {
    let repository = registered_repository(100);
    let ai = Arc::new(RecordingAi::success(default_ai_args()));
    let service = service_with(ai.clone(), repository, Arc::new(FixedContext::default()));
    let mut result = ordinary_outcome(5);
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(
        result.llm_narrative.as_deref(),
        Some("The walls listen. They have always listened.")
    );
    assert_eq!(result.llm_tone.as_deref(), Some("cryptic_folkloric"));
    let request = ai.request(0);
    assert_eq!(request.feature, "dig.flavor");
    assert_eq!(request.timeout_millis, 5_000);
    assert!(
        request.messages[1]
            .content
            .contains("=== PERSONALITY ===\nNew player, no history yet."),
        "{}",
        request.messages[1].content
    );
}

#[test]
fn test_flavor_skips_parked_boss_reopen() {
    let repository = Arc::new(MemoryDigFlavorRepository::default());
    let ai = Arc::new(RecordingAi::success(default_ai_args()));
    let context = Arc::new(FixedContext::default());
    let service = service_with(ai.clone(), repository, context.clone());
    let mut result = DigFlavorOutcome {
        success: true,
        dig_consumed: Some(false),
        boss_pending: true,
        ..DigFlavorOutcome::default()
    };
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(ai.request_count(), 0);
    assert_eq!(*context.calls.lock().expect("context calls"), 0);
}

#[test]
fn test_flavor_honors_guild_ai_disable() {
    let repository = Arc::new(MemoryDigFlavorRepository::default());
    let ai = Arc::new(RecordingAi::success(default_ai_args()));
    let context = Arc::new(FixedContext::default());
    let service = service_with(ai.clone(), repository, context.clone())
        .with_config(Arc::new(FixedConfig(false)));
    let mut result = ordinary_outcome(4);
    result.dig_consumed = Some(true);
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(ai.request_count(), 0);
    assert_eq!(*context.calls.lock().expect("context calls"), 0);
}

fn assert_flavor_error_falls_back(message: &str) {
    let repository = registered_repository(100);
    let ai = Arc::new(RecordingAi {
        requests: Mutex::new(Vec::new()),
        response: Err(message.to_owned()),
    });
    let service = service_with(ai, repository, Arc::new(FixedContext::default()));
    let mut result = ordinary_outcome(5);
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(result.llm_narrative, None);
    assert_eq!(result.advance, 3);
}

#[test]
fn test_flavor_falls_back_silently_on_error_side_effect0() {
    assert_flavor_error_falls_back("timeout");
}

#[test]
fn test_flavor_falls_back_on_wrong_tool() {
    let repository = registered_repository(100);
    let ai = Arc::new(RecordingAi {
        requests: Mutex::new(Vec::new()),
        response: Ok(DigToolCallResult {
            tool_name: "other_tool".to_owned(),
            tool_args: FlavorToolArgs::default(),
        }),
    });
    let service = service_with(ai, repository, Arc::new(FixedContext::default()));
    let mut result = ordinary_outcome(2);
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(result.llm_narrative, None);
}

#[test]
fn test_flavor_falls_back_on_numbers_in_narrative() {
    let repository = registered_repository(100);
    let ai = Arc::new(RecordingAi::success(FlavorToolArgs {
        narrative: Some("You earned 5 JC.".to_owned()),
        tone: Some("industrial_grim".to_owned()),
        ..FlavorToolArgs::default()
    }));
    let service = service_with(ai, repository, Arc::new(FixedContext::default()));
    let mut result = ordinary_outcome(5);
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(result.llm_narrative, None);
}

fn bonus_service(percent: f64, balance: i64) -> (DigFlavorService, Arc<MemoryDigFlavorRepository>) {
    let repository = registered_repository(balance);
    let ai = Arc::new(RecordingAi::success(FlavorToolArgs {
        narrative: Some("Pickaxe sings against the seam.".to_owned()),
        tone: Some("industrial_grim".to_owned()),
        flavor_bonus_pct: Some(percent),
        ..FlavorToolArgs::default()
    }));
    (
        service_with(ai, repository.clone(), Arc::new(FixedContext::default())),
        repository,
    )
}

#[test]
fn test_flavor_bonus_credits_balance_when_within_cap() {
    let (service, repository) = bonus_service(4.0, 100);
    let mut result = ordinary_outcome(15);
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(result.llm_jc_delta, Some(1));
    assert_eq!(repository.balance(USER_ID, GUILD_ID), 101);
}

#[test]
fn test_flavor_positive_bonus_clamped_at_nonstreak_cap() {
    let (service, repository) = bonus_service(4.0, 100);
    let mut result = ordinary_outcome(20);
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(result.llm_jc_delta, None);
    assert_eq!(repository.balance(USER_ID, GUILD_ID), 100);
}

#[test]
fn test_flavor_headroom_follows_lifted_cap_under_yield_buff() {
    let (service, repository) = bonus_service(4.0, 100);
    let mut result = ordinary_outcome(30);
    result.nonstreak_jc = Some(30);
    result.nonstreak_cap = Some(35);
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(result.llm_jc_delta, Some(1));
    assert_eq!(repository.balance(USER_ID, GUILD_ID), 101);
}

#[test]
fn test_flavor_headroom_ignores_milestone_and_streak() {
    let (service, repository) = bonus_service(4.0, 100);
    let mut result = ordinary_outcome(100);
    result.milestone_bonus = 85;
    result.streak_bonus = 5;
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(result.llm_jc_delta, Some(4));
    assert_eq!(repository.balance(USER_ID, GUILD_ID), 104);
}

#[test]
fn test_flavor_clamp_uses_pretax_nonstreak_basis() {
    let (service, repository) = bonus_service(4.0, 100);
    let mut result = ordinary_outcome(162);
    result.nonstreak_jc = Some(20);
    result.milestone_bonus = 150;
    result.streak_bonus = 10;
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(result.llm_jc_delta, None);
    assert_eq!(repository.balance(USER_ID, GUILD_ID), 100);
}

#[test]
fn test_flavor_negative_bonus_applies_past_cap() {
    let (service, repository) = bonus_service(-4.0, 100);
    let mut result = ordinary_outcome(20);
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(result.llm_jc_delta, Some(-1));
    assert_eq!(repository.balance(USER_ID, GUILD_ID), 99);
}

#[test]
fn test_flavor_bonus_not_clamped_for_boss() {
    let (service, repository) = bonus_service(4.0, 100);
    let mut result = ordinary_outcome(100);
    result.won = true;
    result.boss_name = "Test Boss".to_owned();
    result.boundary = 25;
    result.risk_tier = "cautious".to_owned();
    result.win_chance = 0.5;
    service.flavor(&mut result, USER_ID, GUILD_ID, true);
    assert_eq!(result.llm_jc_delta, Some(4));
    assert_eq!(repository.balance(USER_ID, GUILD_ID), 104);
}

#[test]
fn test_flavor_bonus_skipped_when_jc_earned_zero() {
    let (service, repository) = bonus_service(5.0, 100);
    let mut result = ordinary_outcome(0);
    result.advance = 0;
    result.cave_in = true;
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert_eq!(result.llm_jc_delta, None);
    assert_eq!(repository.balance(USER_ID, GUILD_ID), 100);
}

#[test]
fn test_flavor_writes_dm_memory() {
    let repository = registered_repository(100);
    let ai = Arc::new(RecordingAi::success(FlavorToolArgs {
        narrative: Some("First descent. The depth notes you.".to_owned()),
        tone: Some("cosmic_dread".to_owned()),
        memory_update: Some("Player crossed first threshold quietly. The dark noticed.".to_owned()),
        ..FlavorToolArgs::default()
    }));
    let service = service_with(ai, repository.clone(), Arc::new(FixedContext::default()));
    let mut result = ordinary_outcome(1);
    service.flavor(&mut result, USER_ID, GUILD_ID, false);
    assert!(
        repository
            .dm_memory(USER_ID, GUILD_ID)
            .contains("first threshold")
    );
}
