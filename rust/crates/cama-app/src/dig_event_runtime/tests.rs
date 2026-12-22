//! Migrated-SQLite application tests for the canonical event runtime.

use crate::economy_event_service::EconomyEventConfig;
use crate::test_support::{FastTestDatabase, fast_migrated_database};
use cama_db::dig_event_runtime::{DigEventActorKey, DigEventRuntimeRepository};
use cama_db::economy_event_repository::{
    EconomyEventRepository, EventDirection, EventDraft, EventEffects,
};
use rusqlite::{Connection, params};

use super::*;

const ACTOR: i64 = 91_001;
const GUILD: i64 = 42;
const NOW: i64 = 1_700_000_000;

impl DigEventRuntimeService {
    /// Resolve an event whose result goes to a test channel.
    fn resolve_event(
        &self,
        request: DigRuntimeEventRequest<'_>,
    ) -> Result<DigEventRuntimeOutcome, DigEventRuntimeError> {
        self.resolve_event_with_delivery(
            request,
            DigEventDeliveryContext::new(request.discord_id, request.guild_id, 88_001, 88_002),
        )
    }

    /// Resolve a Dig action's event whose result goes to a test channel.
    fn resolve_action_event(
        &self,
        request: DigEventActionRequest<'_>,
    ) -> Result<DigEventRuntimeOutcome, DigEventRuntimeError> {
        let context =
            DigEventDeliveryContext::new(request.discord_id, request.guild_id, 88_001, 88_002);
        self.resolve_action_event_with_delivery(request, context)
    }
}

#[test]
fn persisted_survival_changes_event_outcome_and_replay_keeps_the_result() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 10, 0);
    let snapshot = fixture.snapshot();
    let base_policy = event_policy(&snapshot, false, 1.0);
    let key = (0..10_000)
        .map(|index| format!("survival-event:{index}"))
        .find(|key| {
            let mut entropy =
                SeededLootEntropy::new(event_seed(request("underground_stream", "risky", key), 0));
            let roll = entropy.unit();
            (0.62..0.82).contains(&roll)
        })
        .expect("roll between the base and improved success thresholds");
    let event_request = request("underground_stream", "risky", &key);
    let mut entropy = SeededLootEntropy::new(event_seed(event_request, 0));
    let rolls = CanonicalEventRolls {
        success_roll: entropy.unit(),
        ..Default::default()
    };
    assert!(
        !resolve_canonical_event_with_policy("underground_stream", "risky", rolls, base_policy)
            .unwrap()
            .succeeded
    );
    fixture
        .connection()
        .execute(
            "UPDATE tunnels SET stat_survival=20 WHERE discord_id=?1 AND guild_id=?2",
            params![ACTOR, GUILD],
        )
        .unwrap();
    assert_eq!(event_policy(&fixture.snapshot(), false, 1.0).survival, 20);
    let runtime = fixture.service();
    let outcome = runtime
        .resolve_event_with_delivery(
            event_request,
            DigEventDeliveryContext::new(ACTOR, GUILD, 77_001, 77_002),
        )
        .unwrap();
    assert!(outcome.applied_now);
    assert!(outcome.resolution.as_ref().unwrap().succeeded);
    fixture
        .connection()
        .execute(
            "UPDATE tunnels SET stat_survival=0 WHERE discord_id=?1 AND guild_id=?2",
            params![ACTOR, GUILD],
        )
        .unwrap();
    let replay = runtime.resolve_event(event_request).unwrap();
    assert!(!replay.applied_now);
    assert_eq!(replay.resolution, outcome.resolution);
}

#[test]
fn event_perk_bonuses_remain_bounded_for_legacy_duplicate_stacks() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 200, 9);
    let mut snapshot = fixture.snapshot();
    snapshot.prestige_perks_json = serde_json::to_string(
        &std::iter::repeat_n("veteran_miner", 100)
            .chain(std::iter::repeat_n("tunnel_mastery", 100))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let policy = event_policy(&snapshot, true, 1.0);
    assert_eq!(policy.risky_success_bonus, 0.25);
    assert_eq!(policy.expedition_reward_bonus, 2.5);
}

struct Fixture {
    database: FastTestDatabase,
}

impl Fixture {
    fn new() -> Self {
        let database = fast_migrated_database();
        Self { database }
    }

    fn connection(&self) -> Connection {
        let connection = Connection::open(self.database.path()).expect("fixture connection");
        connection
            .pragma_update(None, "foreign_keys", false)
            .expect("match Python foreign-key behavior");
        connection
    }

    fn seed_actor(&self, discord_id: i64, balance: i64, depth: i64, prestige_level: i64) {
        let connection = self.connection();
        connection
            .execute(
                "INSERT INTO players (
                     discord_id, guild_id, discord_username, jopacoin_balance
                 ) VALUES (?1, ?2, ?3, ?4)",
                params![
                    discord_id,
                    GUILD,
                    format!("event-test-{discord_id}"),
                    balance
                ],
            )
            .expect("seed player");
        connection
            .execute(
                "INSERT INTO tunnels (
                     discord_id, guild_id, depth, max_depth, luminosity,
                     prestige_level, prestige_perks, boss_progress, streak_days
                 ) VALUES (?1, ?2, ?3, ?3, 100, ?4, '[]', '{}', 4)",
                params![discord_id, GUILD, depth, prestige_level],
            )
            .expect("seed tunnel");
    }

    fn mark_active_digger(&self, discord_id: i64) {
        self.connection()
            .execute(
                "INSERT INTO dig_actions (
                     guild_id, actor_id, target_id, action_type, depth_before,
                     depth_after, jc_delta, detail, created_at
                 ) VALUES (?1, ?2, NULL, 'dig', 1, 2, 0, '{}', ?3)",
                params![GUILD, discord_id, NOW - 30],
            )
            .expect("seed active dig action");
    }

    fn seed_event_dig_action(&self, event_id: &str) -> i64 {
        let connection = self.connection();
        connection
            .execute(
                "INSERT INTO dig_actions (
                     guild_id, actor_id, target_id, action_type, depth_before,
                     depth_after, jc_delta, detail, created_at
                 ) VALUES (?1, ?2, NULL, 'dig', 49, 50, 1, ?3, ?4)",
                params![
                    GUILD,
                    ACTOR,
                    serde_json::json!({"event": event_id}).to_string(),
                    NOW - 1
                ],
            )
            .expect("seed event Dig action");
        connection.last_insert_rowid()
    }

    fn balance(&self, discord_id: i64) -> i64 {
        self.connection()
            .query_row(
                "SELECT jopacoin_balance FROM players
                  WHERE discord_id=?1 AND guild_id=?2",
                params![discord_id, GUILD],
                |row| row.get(0),
            )
            .expect("player balance")
    }

    fn count_actions(&self, actor_id: i64, action_type: &str) -> i64 {
        self.connection()
            .query_row(
                "SELECT COUNT(*) FROM dig_actions
                  WHERE guild_id=?1 AND actor_id=?2 AND action_type=?3",
                params![GUILD, actor_id, action_type],
                |row| row.get(0),
            )
            .expect("action count")
    }

    fn snapshot(&self) -> DigEventActorSnapshot {
        DigEventRuntimeRepository::new(self.database.path())
            .actor_snapshot_for_event(DigEventActorKey {
                discord_id: ACTOR,
                guild_id: Some(GUILD),
            })
            .expect("actor snapshot")
            .expect("seeded actor")
    }

    fn service(&self) -> DigEventRuntimeService {
        let mut config = DigRuntimeConfig::default();
        config.economy_event.enabled = false;
        DigEventRuntimeService::sqlite_with_config(self.database.path(), config)
    }
}

fn request<'a>(
    event_id: &'a str,
    choice: &'a str,
    event_key: &'a str,
) -> DigRuntimeEventRequest<'a> {
    DigRuntimeEventRequest {
        discord_id: ACTOR,
        guild_id: GUILD,
        event_id,
        choice,
        event_key,
        now: NOW,
        chained: false,
    }
}

#[test]
fn event_service_keeps_live_runtime_config() {
    let fixture = Fixture::new();
    let config = DigRuntimeConfig::default().with_runtime_policy(
        0.5,
        EconomyEventConfig {
            enabled: true,
            normal_annual_rate: 0.12,
            lookback_days: 9,
            max_wallet_burn_pct: 0.1,
            trigger_hour_local: 4,
        },
    );
    let service =
        DigEventRuntimeService::sqlite_with_config(fixture.database.path(), config.clone());
    assert_eq!(service.config.minigame_jc_delta_scale, 0.5);
    assert_eq!(
        service.config.economy_event.normal_annual_rate,
        config.economy_event.normal_annual_rate
    );
    assert_eq!(
        service.config.economy_event.trigger_hour_local,
        config.economy_event.trigger_hour_local
    );
}

fn key_for_outcome(
    snapshot: &DigEventActorSnapshot,
    event_id: &str,
    choice: &str,
    succeeded: bool,
) -> String {
    for index in 0..10_000 {
        let key = format!("event-test:{event_id}:{choice}:{index}");
        let event_request = request(event_id, choice, &key);
        let policy = event_policy(snapshot, false, 1.0);
        let mut entropy = SeededLootEntropy::new(event_seed(event_request, 0));
        let mut rolls = CanonicalEventRolls::default();
        if canonical_event_needs_cruel_echo_roll(event_id, choice, policy) {
            rolls.cruel_echo_roll = Some(entropy.unit());
        }
        rolls.success_roll = entropy.unit();
        let resolution = resolve_canonical_event_with_policy(event_id, choice, rolls, policy)
            .expect("canonical outcome while finding deterministic key");
        if resolution.succeeded == succeeded {
            return key;
        }
    }
    panic!("no deterministic key found for {event_id}:{choice}:{succeeded}");
}

#[test]
fn event_cave_in_loses_depth_once_and_stops_at_zero() {
    for (depth, minimum_loss, maximum_loss, with_delivery) in [
        (30, 6, 14, true),
        (100, 8, 18, true),
        (200, 12, 25, true),
        (500, 16, 32, true),
        (2, 2, 2, true),
        (0, 0, 0, true),
        (2, 2, 2, false),
    ] {
        let fixture = Fixture::new();
        fixture.seed_actor(ACTOR, 100, depth, 0);
        let policy = event_policy(&fixture.snapshot(), false, 1.0);
        let key = (0..10_000)
            .map(|index| format!("event-cave:{depth}:{index}"))
            .find(|key| {
                let mut entropy =
                    SeededLootEntropy::new(event_seed(request("gas_pocket", "risky", key), 0));
                let rolls = CanonicalEventRolls {
                    success_roll: entropy.unit(),
                    ..CanonicalEventRolls::default()
                };
                resolve_canonical_event_with_policy("gas_pocket", "risky", rolls, policy)
                    .expect("preview")
                    .cave_in
            })
            .expect("cave-in seed");
        let service = fixture.service();
        let event_request = request("gas_pocket", "risky", &key);
        let first = if with_delivery {
            service.resolve_event_with_delivery(
                event_request,
                DigEventDeliveryContext::new(ACTOR, GUILD, 77_001, 77_002),
            )
        } else {
            service.resolve_event(event_request)
        }
        .expect("event");
        let resolution = first.resolution.as_ref().expect("resolution");
        assert!(resolution.cave_in);
        let loss = depth - first.depth_after;
        assert!(
            (minimum_loss..=maximum_loss).contains(&loss),
            "loss: {loss}"
        );
        assert_eq!(resolution.advance, -loss);
        assert_eq!(fixture.snapshot().depth, first.depth_after);

        let retry = service.resolve_event(event_request).expect("retry");
        assert!(!retry.applied_now);
        assert_eq!(retry.depth_after, first.depth_after);
        assert_eq!(retry.resolution, first.resolution);
        assert_eq!(fixture.snapshot().depth, first.depth_after);
        assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
    }
}

#[test]
fn event_cave_in_preserves_an_authored_setback() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 500, 0);
    let key = (0..10_000)
        .map(|index| format!("authored-cave:{index}"))
        .find(|key| {
            let mut entropy =
                SeededLootEntropy::new(event_seed(request("creeper_ambush", "desperate", key), 0));
            entropy.unit() >= 0.4
        })
        .expect("failure seed");
    let first = fixture
        .service()
        .resolve_event(request("creeper_ambush", "desperate", &key))
        .expect("event");
    let resolution = first.resolution.expect("resolution");
    assert!(resolution.cave_in);
    // Authored -2, jittered by at most two blocks, then scaled by 1.25.
    assert!((-5..=-2).contains(&resolution.advance));
    assert_eq!(first.depth_after, 500 + resolution.advance);
    assert_eq!(fixture.snapshot().depth, first.depth_after);
}

#[test]
fn migrated_safe_event_commits_full_actor_result_once() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let service = fixture.service();
    let event_request = request("underground_stream", "safe", "event:safe:1");

    let first = service.resolve_event(event_request).expect("first event");
    assert!(first.success);
    assert!(first.applied_now);
    assert_eq!(first.depth_before, 50);
    assert_eq!(first.depth_after, 50);
    let resolution = first.resolution.as_ref().expect("typed resolution");
    assert!(resolution.succeeded);
    assert_eq!(resolution.event_id, "underground_stream");
    assert_eq!(fixture.balance(ACTOR), 100 + resolution.jc);
    assert_eq!(fixture.count_actions(ACTOR, "event"), 1);

    let retry = service.resolve_event(event_request).expect("event retry");
    assert!(retry.success);
    assert!(!retry.applied_now);
    assert_eq!(retry.action_id, first.action_id);
    assert_eq!(retry.balance_after, first.balance_after);
    assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
}

#[test]
fn test_positive_event_reward_is_scaled_once_and_audited() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let service = fixture.service();
    let outcome = service
        .resolve_event(request(
            "underground_stream",
            "safe",
            "reward-policy:positive",
        ))
        .expect("positive event reward");
    let resolution = outcome.resolution.as_ref().expect("typed resolution");
    assert!(outcome.success && outcome.applied_now);
    assert_eq!(resolution.economy_gross_jc, 4);
    assert_eq!(
        resolution.jc,
        cama_domain::dig_economy::scale_positive_dig_jc(4)
    );
    assert_eq!(fixture.balance(ACTOR), 100 + resolution.jc);
    let detail: String = fixture
        .connection()
        .query_row(
            "SELECT detail FROM dig_actions WHERE id=?1",
            params![outcome.action_id.expect("event action")],
            |row| row.get(0),
        )
        .expect("event audit detail");
    let value: serde_json::Value = serde_json::from_str(&detail).expect("event detail JSON");
    assert_eq!(value["gross_jc"], 4);
    assert_eq!(value["reward_multiplier"], 0.65);
    assert_eq!(value["jc"], resolution.jc);
    let retry = service
        .resolve_event(request(
            "underground_stream",
            "safe",
            "reward-policy:positive",
        ))
        .expect("positive event retry");
    assert!(!retry.applied_now);
    assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
}

fn activate_double_reward(fixture: &Fixture) {
    let event_date =
        cama_domain::game_date::game_date_for_timestamp(NOW as f64).expect("event date");
    EconomyEventRepository::new(fixture.database.path())
        .activate_event_atomic(
            Some(GUILD),
            &EventDraft {
                event_date,
                name: "Double legacy reward".to_owned(),
                hero: "Earthshaker".to_owned(),
                direction: EventDirection::Neutral,
                severity: 1,
                target_effect_jc: 0,
                forecast_flow_jc: 0,
                expected_effect_jc: 0,
                monetary_stock_before: 0,
                effects: EventEffects {
                    reward_multiplier: 2.0,
                    ..EventEffects::default()
                },
                announcement: "Double legacy reward".to_owned(),
                starts_at: NOW - 60,
                ends_at: NOW + 60,
                created_at: NOW - 60,
            },
        )
        .expect("persist doubling economy event");
}

#[test]
fn test_economy_event_reward_is_scaled_once_and_audited() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    activate_double_reward(&fixture);
    let mut config = DigRuntimeConfig::default();
    config.economy_event.enabled = true;
    let service = DigEventRuntimeService::sqlite_with_config(fixture.database.path(), config);
    let event_key = key_for_outcome(&fixture.snapshot(), "techies_cache", "safe", true);
    let outcome = service
        .resolve_event(request("techies_cache", "safe", &event_key))
        .expect("legacy event reward");
    let resolution = outcome
        .resolution
        .as_ref()
        .expect("typed legacy resolution");
    assert!(outcome.success && outcome.applied_now);
    assert_eq!(resolution.economy_gross_jc, 4);
    assert_eq!(
        resolution.jc,
        cama_domain::dig_economy::scale_positive_dig_jc(8)
    );
    assert_eq!(fixture.balance(ACTOR), 100 + resolution.jc);
    let detail: String = fixture
        .connection()
        .query_row(
            "SELECT detail FROM dig_actions WHERE id=?1",
            params![outcome.action_id.expect("legacy event action")],
            |row| row.get(0),
        )
        .expect("legacy event audit detail");
    let value: serde_json::Value = serde_json::from_str(&detail).expect("legacy detail JSON");
    assert_eq!(value["gross_jc"], 4);
    assert_eq!(value["reward_multiplier"], 0.65);
    assert_eq!(value["jc"], resolution.jc);
    assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
}

// tests/test_dig_reward_policy.py::test_legacy_event_reward_is_scaled_once_and_audited

#[test]
fn action_identity_drives_presentation_and_idempotent_component_settlement() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let action_id = fixture.seed_event_dig_action("underground_stream");
    let service = fixture.service();

    let presentation = service
        .action_presentation(ACTOR, GUILD, action_id, NOW)
        .expect("presentation lookup")
        .expect("pending event");
    assert_eq!(presentation.event.event_id, "underground_stream");
    assert!(
        service
            .action_presentation(ACTOR + 1, GUILD, action_id, NOW)
            .expect("wrong actor lookup")
            .is_none()
    );

    let request = DigEventActionRequest {
        discord_id: ACTOR,
        guild_id: GUILD,
        dig_action_id: action_id,
        choice: "safe",
        now: NOW,
    };
    let first = service
        .resolve_action_event(request)
        .expect("component settlement");
    assert!(first.success);
    assert!(first.applied_now);
    let retry = service
        .resolve_action_event(request)
        .expect("component retry");
    assert!(retry.success);
    assert!(!retry.applied_now);
    assert_eq!(retry.action_id, first.action_id);

    let copied = service
        .resolve_action_event(DigEventActionRequest {
            discord_id: ACTOR + 1,
            ..request
        })
        .expect("copied component is blocked");
    assert!(!copied.success);

    let expired_action_id = fixture.seed_event_dig_action("gas_pocket");
    let expired = service
        .resolve_action_event(DigEventActionRequest {
            dig_action_id: expired_action_id,
            now: NOW + 59,
            ..request
        })
        .expect("expired component is blocked");
    assert!(!expired.success);
    assert!(
        expired
            .error
            .as_deref()
            .is_some_and(|error| error.contains("expired"))
    );
    assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
}

#[test]
fn event_result_delivery_is_atomic_recoverable_and_exactly_once() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let action_id = fixture.seed_event_dig_action("underground_stream");
    let service = fixture.service();
    let context = DigEventDeliveryContext::new(ACTOR, GUILD, 0x1234_5678, 777);
    let outcome = service
        .resolve_action_event_with_delivery(
            DigEventActionRequest {
                discord_id: ACTOR,
                guild_id: GUILD,
                dig_action_id: action_id,
                choice: "safe",
                now: NOW,
            },
            context,
        )
        .expect("resolve event with durable delivery");
    assert!(outcome.success && outcome.applied_now);
    let resolved_action_id = outcome.action_id.expect("resolved event action");
    let connection = fixture.connection();
    let delivery_json: String = connection
        .query_row(
            "SELECT json_extract(detail, '$.event_delivery.outcome')
               FROM dig_actions WHERE id=?1",
            params![resolved_action_id],
            |row| row.get(0),
        )
        .expect("atomic event delivery projection");
    let persisted: DigEventRuntimeOutcome =
        serde_json::from_str(&delivery_json).expect("typed persisted event result");
    assert_eq!(persisted.resolution, outcome.resolution);
    assert_eq!(persisted.action_id, Some(resolved_action_id));
    let state: String = connection
        .query_row(
            "SELECT json_extract(detail, '$.event_delivery.state')
               FROM dig_actions WHERE id=?1",
            params![resolved_action_id],
            |row| row.get(0),
        )
        .expect("terminal ready state");
    assert_eq!(state, "ready");

    let pending = service
        .pending_event_deliveries(DigEventPendingDeliveryQuery {
            guild_id: Some(GUILD),
            discord_id: Some(ACTOR),
            limit: 10,
        })
        .expect("pending event delivery");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].action_id, resolved_action_id);
    assert_eq!(pending[0].nonce(), "cama-e:12345678");

    let drifted_json = serde_json::json!({
        "success": true,
        "balance_after": outcome.balance_after.saturating_add(999),
        "drift": "recomputed-after-ready"
    })
    .to_string();
    let drifted = DigEventRuntimeRepository::new(fixture.database.path())
        .update_event_delivery_outcome(
            resolved_action_id,
            ACTOR,
            GUILD,
            &pending[0].source_key,
            &drifted_json,
        )
        .expect_err("ready delivery rejects a recomputed drifted outcome");
    assert!(matches!(
        drifted,
        DigEventRuntimeRepositoryError::IdempotencyConflict
    ));
    let persisted_after_drift: String = connection
        .query_row(
            "SELECT json_extract(detail, '$.event_delivery.outcome')
               FROM dig_actions WHERE id=?1",
            params![resolved_action_id],
            |row| row.get(0),
        )
        .expect("frozen delivery after drift rejection");
    assert_eq!(persisted_after_drift, delivery_json);

    let mark = DigEventDeliveryMarkRequest {
        action_id: resolved_action_id,
        discord_id: ACTOR,
        guild_id: GUILD,
        source_key: pending[0].source_key.clone(),
        delivered_at: NOW + 1,
    };
    assert!(
        service
            .mark_event_delivery_delivered(mark.clone())
            .expect("delivery CAS")
    );
    assert!(
        service
            .mark_event_delivery_delivered(mark)
            .expect("idempotent delivery CAS")
    );
    assert!(
        service
            .pending_event_deliveries(DigEventPendingDeliveryQuery {
                guild_id: Some(GUILD),
                discord_id: Some(ACTOR),
                limit: 10,
            })
            .expect("pending delivery after CAS")
            .is_empty()
    );
}

#[test]
fn pending_event_delivery_recovery_replays_and_freezes_full_result() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let action_id = fixture.seed_event_dig_action("underground_stream");
    let context = DigEventDeliveryContext::new(ACTOR, GUILD, 0x1234_5679, 778);
    let service = fixture.service();
    let request = DigEventActionRequest {
        discord_id: ACTOR,
        guild_id: GUILD,
        dig_action_id: action_id,
        choice: "safe",
        now: NOW,
    };
    let first = service
        .resolve_action_event_with_delivery(request, context)
        .expect("initial event settlement");
    let resolved_action_id = first.action_id.expect("resolved action");

    // Simulate the crash point after actor COMMIT by moving the durable row
    // back to its atomic draft. Recovery must make this state explicit rather
    // than allowing the incomplete payload through the READY query.
    fixture
        .connection()
        .execute(
            "UPDATE dig_actions
                SET detail=json_set(detail,
                    '$.event_delivery.state', 'pending',
                    '$.event_delivery.outcome.action_id', NULL,
                    '$.event_delivery.outcome.quest_finale', NULL)
              WHERE id=?1",
            params![resolved_action_id],
        )
        .expect("simulate process stop before finalization");
    assert!(
        service
            .pending_event_deliveries(DigEventPendingDeliveryQuery {
                guild_id: Some(GUILD),
                discord_id: Some(ACTOR),
                limit: 10,
            })
            .expect("ready query excludes pending")
            .is_empty()
    );
    assert_eq!(
        service
            .pending_event_delivery_recoveries(DigEventPendingDeliveryQuery {
                guild_id: Some(GUILD),
                discord_id: Some(ACTOR),
                limit: 10,
            })
            .expect("pending recovery query")
            .len(),
        1
    );

    let recovered = service
        .recover_event_delivery(resolved_action_id)
        .expect("recover pending event")
        .expect("recovery outcome");
    assert!(recovered.success);
    assert_eq!(recovered.action_id, Some(resolved_action_id));
    let ready = service
        .pending_event_deliveries(DigEventPendingDeliveryQuery {
            guild_id: Some(GUILD),
            discord_id: Some(ACTOR),
            limit: 10,
        })
        .expect("ready delivery after recovery");
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].state, DigEventDeliveryState::Ready);
    assert_eq!(ready[0].outcome.action_id, Some(resolved_action_id));
}

#[test]
fn action_presentation_enforces_owner_and_carries_darkness_and_reading_perk() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    fixture
        .connection()
        .execute(
            "UPDATE tunnels SET luminosity=0, prestige_perks=?1
              WHERE discord_id=?2 AND guild_id=?3",
            params![
                serde_json::json!(["reading_the_stone"]).to_string(),
                ACTOR,
                GUILD
            ],
        )
        .expect("seed live prompt policy");
    let action_id = fixture.seed_event_dig_action("underground_stream");
    let service = fixture.service();

    let prompt = service
        .action_presentation(ACTOR, GUILD, action_id, NOW)
        .expect("prompt lookup")
        .expect("owned prompt");
    assert_eq!(prompt.event.event_id, "underground_stream");
    assert_eq!(prompt.luminosity, 0);
    assert!(prompt.safe_disabled);
    let hint = prompt.reading_the_stone_hint.expect("perk hint");
    assert!(!hint.chars().any(|character| character.is_ascii_digit()));
    assert!(
        READING_THE_STONE_SAFE_HINTS.contains(&hint.as_str())
            || READING_THE_STONE_RISKY_HINTS.contains(&hint.as_str())
            || READING_THE_STONE_DESPERATE_HINTS.contains(&hint.as_str())
    );
    assert!(
        service
            .action_presentation(ACTOR + 1, GUILD, action_id, NOW)
            .expect("copied prompt lookup")
            .is_none()
    );
    assert!(
        service
            .action_presentation(ACTOR, GUILD, action_id, NOW + 59)
            .expect("expired prompt lookup")
            .is_none(),
        "the Python view expires exactly 60 seconds after its source action"
    );
}

#[test]
fn reading_the_stone_uses_highest_jc_ev_stable_ties_and_number_free_copy() {
    let mut event = canonical_event("underground_stream")
        .expect("fixture event")
        .clone();
    let safe = event.safe_option.as_mut().expect("safe option");
    safe.success_chance = 1.0;
    safe.success.jc = 10;
    let risky = event.risky_option.as_mut().expect("risky option");
    risky.success_chance = 0.5;
    risky.success.jc = 5;
    risky.failure.as_mut().expect("risky failure").jc = -10;
    assert!(
        READING_THE_STONE_SAFE_HINTS
            .contains(&reading_the_stone_hint(&event, 1).expect("safe hint"))
    );

    event.safe_option.as_mut().expect("safe option").success.jc = 1;
    let risky = event.risky_option.as_mut().expect("risky option");
    risky.success_chance = 0.9;
    risky.success.jc = 20;
    risky.failure.as_mut().expect("risky failure").jc = 0;
    assert!(
        READING_THE_STONE_RISKY_HINTS
            .contains(&reading_the_stone_hint(&event, 2).expect("risky hint"))
    );

    let desperate = event
        .risky_option
        .clone()
        .expect("fixture for desperate option");
    event.safe_option = None;
    event.risky_option = None;
    event.desperate_option = Some(desperate);
    for (variant, expected) in READING_THE_STONE_DESPERATE_HINTS.iter().enumerate() {
        let hint = reading_the_stone_hint(&event, variant).expect("desperate hint");
        assert_eq!(hint, *expected);
        assert!(!hint.chars().any(|character| character.is_ascii_digit()));
    }

    event.desperate_option = None;
    assert_eq!(reading_the_stone_hint(&event, 0), None);
}

#[test]
fn all_authored_events_and_every_visible_choice_settle_on_migrated_sqlite() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 10_000, 50, 10);
    let service = fixture.service();
    let catalog = crate::dig_loot::canonical_event_catalog();
    assert_eq!(catalog.len(), 206);
    let mut settled = 0_usize;

    for event in catalog {
        let choices = [
            event.safe_option.as_ref().map(|_| "safe".to_owned()),
            event.risky_option.as_ref().map(|_| "risky".to_owned()),
            event
                .desperate_option
                .as_ref()
                .map(|_| "desperate".to_owned()),
        ]
        .into_iter()
        .flatten()
        .chain(
            event
                .boon_options
                .iter()
                .enumerate()
                .map(|(index, _)| format!("boon_{index}")),
        )
        .collect::<Vec<_>>();
        assert!(!choices.is_empty(), "{} has no live choice", event.id);

        for choice in choices {
            let mut connection = fixture.connection();
            let transaction = connection
                .transaction()
                .expect("reset authored event transaction");
            transaction
                .execute(
                    "UPDATE players SET jopacoin_balance=10000
                      WHERE discord_id=?1 AND guild_id=?2",
                    params![ACTOR, GUILD],
                )
                .expect("reset event balance");
            transaction
                .execute(
                    "UPDATE tunnels SET depth=50, max_depth=50, luminosity=100,
                         prestige_level=10, prestige_perks='[]', boss_progress='{}',
                         streak_days=40, temp_buffs=NULL, temp_curses=NULL
                      WHERE discord_id=?1 AND guild_id=?2",
                    params![ACTOR, GUILD],
                )
                .expect("reset event tunnel");
            for table in ["dig_inventory", "dig_gear", "dig_artifacts"] {
                transaction
                    .execute(
                        &format!("DELETE FROM {table} WHERE discord_id=?1 AND guild_id=?2"),
                        params![ACTOR, GUILD],
                    )
                    .expect("clear prior event reward");
            }
            transaction.commit().expect("commit authored event reset");
            drop(connection);

            let event_key = format!("catalog:{}:{choice}", event.id);
            let outcome = service
                .resolve_event(request(&event.id, &choice, &event_key))
                .unwrap_or_else(|error| panic!("{}:{choice} failed: {error}", event.id));
            assert!(
                outcome.success,
                "{}:{choice} blocked: {:?}",
                event.id, outcome.error
            );
            let resolution = outcome.resolution.expect("typed catalog resolution");
            assert_eq!(resolution.event_id, event.id);
            assert_eq!(resolution.choice, choice);
            settled += 1;
        }
    }

    assert_eq!(settled, 482, "exact authored option surface changed");
}

#[test]
fn steal_recovery_does_not_double_credit_after_actor_commit_failure() {
    let fixture = Fixture::new();
    let victim = ACTOR + 1;
    fixture.seed_actor(ACTOR, 100, 50, 0);
    fixture.seed_actor(victim, 200, 50, 0);
    let key = key_for_outcome(&fixture.snapshot(), "crow_snipe", "risky", true);
    let event_request = request("crow_snipe", "risky", &key);
    let service = fixture.service();
    fixture
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_event_actor
             BEFORE INSERT ON dig_actions
             WHEN NEW.action_type = 'event'
             BEGIN SELECT RAISE(ABORT, 'forced actor audit failure'); END;",
        )
        .expect("install actor failure");

    assert!(matches!(
        service.resolve_event(event_request),
        Err(DigEventRuntimeError::EventRepository(_))
    ));
    let actor_after_splash = fixture.balance(ACTOR);
    let victim_after_splash = fixture.balance(victim);
    let stolen = actor_after_splash - 100;
    assert!(stolen > 0);
    assert_eq!(200 - victim_after_splash, stolen);
    fixture
        .connection()
        .execute("DROP TRIGGER reject_event_actor", [])
        .expect("remove actor failure");

    let mut config = service.config.clone();
    config.minigame_jc_delta_scale = 2.0;
    let restarted = DigEventRuntimeService::sqlite_with_config(fixture.database.path(), config);
    let recovered = restarted
        .resolve_event(event_request)
        .expect("restart recovery");
    assert!(recovered.success);
    let resolution = recovered.resolution.as_ref().expect("typed resolution");
    assert_eq!(fixture.balance(victim), victim_after_splash);
    assert_eq!(fixture.balance(ACTOR), 100 + stolen + resolution.jc);
    assert_eq!(
        recovered.splash.as_ref().expect("steal splash").total_moved,
        stolen
    );
    assert_eq!(fixture.count_actions(ACTOR, "splash_thief"), 1);
    assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
}

#[test]
fn concurrent_event_choices_only_apply_the_winning_branch() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let key = key_for_outcome(&fixture.snapshot(), "helltide_bell", "risky", true);
    let database = tempfile::NamedTempFile::new().unwrap();
    fixture
        .connection()
        .backup(rusqlite::MAIN_DB, database.path(), None)
        .unwrap();
    let service = DigEventRuntimeService::sqlite_with_config(
        database.path(),
        fixture.service().config.clone(),
    );
    let start = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let handles = ["safe", "risky"].map(|choice| {
            scope.spawn({
                let service = &service;
                let start = &start;
                let key = &key;
                move || {
                    start.wait();
                    service.resolve_event_with_delivery(
                        request("helltide_bell", choice, key),
                        DigEventDeliveryContext::new(ACTOR, GUILD, 98, 77),
                    )
                }
            })
        });
        handles.map(|handle| handle.join().unwrap())
    });
    let mut winners = results.iter().filter_map(|result| result.as_ref().ok());
    let winning_choice = &winners.next().unwrap().resolution.as_ref().unwrap().choice;
    assert!(winners.next().is_none());
    assert!(results.iter().any(|result| matches!(
        result,
        Err(DigEventRuntimeError::EventRepository(
            DigEventRuntimeRepositoryError::IdempotencyConflict
        ))
    )));
    let connection = Connection::open(database.path()).unwrap();
    let taxes: i64 = connection
        .query_row("SELECT COUNT(*) FROM dig_guild_modifiers", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(taxes, i64::from(winning_choice == "risky"));
}

#[test]
fn interrupted_event_keeps_its_choice_before_actor_settlement() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let key = key_for_outcome(&fixture.snapshot(), "helltide_bell", "risky", true);
    let service = fixture.service();
    let risky = request("helltide_bell", "risky", &key);
    let connection = fixture.connection();
    connection
        .execute_batch(
            "CREATE TRIGGER stop_actor BEFORE INSERT ON dig_actions WHEN NEW.action_type='event'
         BEGIN SELECT RAISE(ABORT,'interrupted actor'); END;",
        )
        .unwrap();
    assert!(service.resolve_event(risky).is_err());
    assert_eq!(fixture.count_actions(ACTOR, "event_modifier"), 1);
    connection.execute("DROP TRIGGER stop_actor", []).unwrap();
    assert!(matches!(
        service.resolve_event(request("helltide_bell", "safe", &key)),
        Err(DigEventRuntimeError::EventRepository(
            DigEventRuntimeRepositoryError::IdempotencyConflict
        ))
    ));
    assert_eq!(fixture.count_actions(ACTOR, "event"), 0);
    assert!(service.resolve_event(risky).unwrap().success);
    assert_eq!(fixture.count_actions(ACTOR, "event_modifier"), 1);
}

#[test]
fn legacy_modifier_requires_a_compatible_choice_before_actor_settlement() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let key = key_for_outcome(&fixture.snapshot(), "helltide_bell", "risky", true);
    let connection = fixture.connection();
    connection.execute(
        "INSERT INTO dig_actions(guild_id,actor_id,action_type,depth_before,depth_after,detail,created_at)
         VALUES(?1,?2,'event_modifier',0,0,json_object('event_key',?3,'modifier_id','helltide_active','expires_at',?4),?4)",
        params![GUILD, ACTOR, format!("{key}:modifier"), NOW],
    ).unwrap();
    let service = fixture.service();
    assert!(matches!(
        service.resolve_event(request("helltide_bell", "safe", &key)),
        Err(DigEventRuntimeError::EventRepository(
            DigEventRuntimeRepositoryError::IdempotencyConflict
        ))
    ));
    assert!(
        service
            .resolve_event(request("helltide_bell", "risky", &key))
            .unwrap()
            .success
    );
    assert_eq!(fixture.count_actions(ACTOR, "event_modifier"), 1);
}

#[test]
fn interrupted_event_finishes_the_original_two_grants() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    for target in [ACTOR + 1, ACTOR + 2] {
        fixture.seed_actor(target, 80, 40, 0);
    }
    let connection = fixture.connection();
    connection
        .execute(
            "UPDATE players SET last_match_date=datetime(?1,'unixepoch')",
            [NOW],
        )
        .unwrap();
    connection.execute_batch(
        "CREATE TRIGGER stop_second_grant BEFORE INSERT ON dig_actions
         WHEN NEW.action_type='splash_victim' AND EXISTS(SELECT 1 FROM dig_actions WHERE action_type='splash_victim')
         BEGIN SELECT RAISE(ABORT,'interrupted second grant'); END;",
    ).unwrap();
    let key = key_for_outcome(&fixture.snapshot(), "mapworks_drift", "risky", true);
    let event = request("mapworks_drift", "risky", &key);
    activate_double_reward(&fixture);
    let mut config = fixture.service().config.clone();
    config.economy_event.enabled = true;
    let service =
        DigEventRuntimeService::sqlite_with_config(fixture.database.path(), config.clone());
    assert!(service.resolve_event(event).is_err());
    assert_eq!(
        fixture.count_actions(ACTOR + 1, "splash_victim")
            + fixture.count_actions(ACTOR + 2, "splash_victim"),
        1
    );
    connection
        .execute("DROP TRIGGER stop_second_grant", [])
        .unwrap();
    connection
        .execute("UPDATE players SET last_match_date=NULL", [])
        .unwrap();
    config.economy_event.enabled = false;
    config.minigame_jc_delta_scale = 3.0;
    let restarted = DigEventRuntimeService::sqlite_with_config(fixture.database.path(), config);
    let recovered = restarted.resolve_event(event).unwrap();
    let resolution = recovered.resolution.unwrap();
    assert!(resolution.economy_gross_jc > 0);
    assert_eq!(
        resolution.jc,
        scale_positive_dig_jc(2 * resolution.economy_gross_jc)
    );
    let victims = recovered.splash.unwrap().victims;
    assert_eq!(victims.len(), 2);
    assert!(victims.iter().all(|(_, amount)| *amount == 10));
    for target in [ACTOR + 1, ACTOR + 2] {
        assert_eq!(fixture.count_actions(target, "splash_victim"), 1);
        assert_eq!(fixture.balance(target), 90);
    }
    assert!(!fixture.service().resolve_event(event).unwrap().applied_now);
}

#[test]
fn partial_legacy_splash_only_replays_the_recorded_recipient() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    fixture.seed_actor(ACTOR + 1, 80, 40, 0);
    fixture.seed_actor(ACTOR + 2, 80, 40, 0);
    let key = key_for_outcome(&fixture.snapshot(), "mapworks_drift", "risky", true);
    let connection = fixture.connection();
    connection
        .execute(
            "UPDATE players SET last_match_date=datetime(?1,'unixepoch')",
            [NOW],
        )
        .unwrap();
    connection.execute(
        "INSERT INTO dig_actions(guild_id, actor_id, action_type, depth_before, depth_after, jc_delta, detail, created_at)
         VALUES(?1,?2,'splash_victim',0,0,8,json_object('event_key',?3),?4)",
        params![GUILD, ACTOR+1, format!("{key}:splash:{}", ACTOR+1), NOW],
    ).unwrap();
    assert!(matches!(
        fixture
            .service()
            .resolve_event(request("mapworks_drift", "safe", &key)),
        Err(DigEventRuntimeError::EventRepository(
            DigEventRuntimeRepositoryError::IdempotencyConflict
        ))
    ));
    let replay = fixture
        .service()
        .resolve_event(request("mapworks_drift", "risky", &key))
        .unwrap();
    assert_eq!(replay.splash.unwrap().victims, [(ACTOR + 1, 8)]);
    assert_eq!(fixture.count_actions(ACTOR + 2, "splash_victim"), 0);
    assert_eq!(fixture.balance(ACTOR + 1), 80);
    assert_eq!(fixture.balance(ACTOR + 2), 80);
}

#[test]
fn completed_legacy_splash_cannot_acquire_a_new_recipient() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let service = fixture.service();
    let key = key_for_outcome(&fixture.snapshot(), "io_tether_pact", "risky", true);
    let event = request("io_tether_pact", "risky", &key);
    let first = service.resolve_event(event).unwrap();
    assert!(first.splash.unwrap().victims.is_empty());
    fixture
        .connection()
        .execute(
            "UPDATE dig_actions SET detail=json_remove(detail,'$.effect_plan') WHERE id=?1",
            [first.action_id.unwrap()],
        )
        .unwrap();
    fixture.seed_actor(ACTOR + 1, 80, 40, 0);
    fixture.mark_active_digger(ACTOR + 1);
    let replay = service.resolve_event(event).unwrap();
    assert!(!replay.applied_now);
    assert!(replay.splash.unwrap().victims.is_empty());
    assert_eq!(fixture.balance(ACTOR + 1), 80);
}

#[test]
fn discord_event_recovery_finishes_an_accepted_choice_after_its_prompt_expires() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let service = fixture.service();
    let action_id = fixture.seed_event_dig_action("helltide_bell");
    let context = DigEventDeliveryContext::new(ACTOR, GUILD, 42, 77);
    let action = DigEventActionRequest {
        discord_id: ACTOR,
        guild_id: GUILD,
        dig_action_id: action_id,
        choice: "safe",
        now: NOW,
    };
    let connection = fixture.connection();
    connection
        .execute_batch(
            "CREATE TRIGGER stop_actor BEFORE INSERT ON dig_actions WHEN NEW.action_type='event'
         BEGIN SELECT RAISE(ABORT,'interrupted actor'); END;",
        )
        .unwrap();
    assert!(
        service
            .resolve_action_event_with_delivery(action, context.clone())
            .is_err()
    );
    connection.execute("DROP TRIGGER stop_actor", []).unwrap();
    assert!(
        service
            .action_presentation(
                ACTOR,
                GUILD,
                action_id,
                NOW + DIG_EVENT_VIEW_TIMEOUT_SECONDS
            )
            .unwrap()
            .is_none()
    );
    let restarted = DigEventRuntimeService::sqlite_with_config(
        fixture.database.path(),
        service.config.clone().with_entropy_secret(82),
    );
    restarted
        .recover_pending_event_effects(GUILD, Some(ACTOR + 1), 10)
        .unwrap();
    assert_eq!(fixture.count_actions(ACTOR, "event"), 0);
    restarted
        .recover_pending_event_effects(GUILD, None, 10)
        .unwrap();
    restarted
        .recover_pending_event_effects(GUILD, None, 10)
        .unwrap();
    let deliveries = restarted
        .pending_event_deliveries(DigEventPendingDeliveryQuery {
            guild_id: Some(GUILD),
            discord_id: Some(ACTOR),
            limit: 10,
        })
        .unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].context, context);
    assert_eq!(
        deliveries[0].outcome.resolution.as_ref().unwrap().choice,
        "safe"
    );
    assert_eq!(fixture.count_actions(ACTOR, "event_modifier"), 0);
    assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM app_kv WHERE key GLOB 'dig:event-effects:*'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}

#[test]
fn event_effect_recovery_walks_past_a_retained_first_page() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let service = fixture.service();
    let connection = fixture.connection();
    connection
        .execute_batch(
            "CREATE TRIGGER stop_actor BEFORE INSERT ON dig_actions WHEN NEW.action_type='event'
         BEGIN SELECT RAISE(ABORT,'interrupted actor'); END;",
        )
        .unwrap();
    for (key, interaction_id) in [("a", 100), ("b", 101), ("c", 102)] {
        assert!(
            service
                .resolve_event_with_delivery(
                    request("helltide_bell", "safe", key),
                    DigEventDeliveryContext::new(ACTOR, GUILD, interaction_id, 77)
                )
                .is_err()
        );
    }
    connection.execute_batch(
        "DROP TRIGGER stop_actor;
         CREATE TRIGGER retain_first BEFORE INSERT ON dig_actions WHEN NEW.action_type='event' AND json_extract(NEW.detail,'$.event_key')='a'
         BEGIN SELECT RAISE(ABORT,'first claim unavailable'); END;",
    ).unwrap();
    assert!(
        service
            .recover_pending_event_effects(GUILD, None, 1)
            .is_err()
    );
    assert_eq!(fixture.count_actions(ACTOR, "event"), 2);
    connection.execute("DROP TRIGGER retain_first", []).unwrap();
    service
        .recover_pending_event_effects(GUILD, None, 1)
        .unwrap();
    assert_eq!(fixture.count_actions(ACTOR, "event"), 3);
}

#[test]
fn missing_actor_retires_pending_event_after_wallet_reset() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let service = fixture.service();
    let repository = DigEventRuntimeRepository::new(fixture.database.path());
    let connection = fixture.connection();
    connection
        .execute_batch(
            "CREATE TRIGGER stop_actor BEFORE INSERT ON dig_actions WHEN NEW.action_type='event'
         BEGIN SELECT RAISE(ABORT,'interrupted actor'); END;",
        )
        .unwrap();
    assert!(
        service
            .resolve_event_with_delivery(
                request("helltide_bell", "safe", "reset"),
                DigEventDeliveryContext::new(ACTOR, GUILD, 42, 77)
            )
            .is_err()
    );
    assert!(
        service
            .recover_pending_event_effects(GUILD, None, 10)
            .is_err()
    );
    assert_eq!(
        repository
            .pending_event_effects(GUILD, None, "", 10)
            .unwrap()
            .len(),
        1
    );
    connection
        .execute(
            "DELETE FROM players WHERE guild_id=?1 AND discord_id=?2",
            params![GUILD, ACTOR],
        )
        .unwrap();
    service
        .recover_pending_event_effects(GUILD, None, 10)
        .unwrap();
    assert!(
        repository
            .pending_event_effects(GUILD, None, "", 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(fixture.count_actions(ACTOR, "event"), 0);
}

#[test]
fn cooperative_splash_grant_is_durable_and_retry_safe() {
    let fixture = Fixture::new();
    let partner = ACTOR + 1;
    fixture.seed_actor(ACTOR, 100, 60, 0);
    fixture.seed_actor(partner, 80, 40, 0);
    fixture.mark_active_digger(partner);
    let key = key_for_outcome(&fixture.snapshot(), "io_tether_pact", "risky", true);
    let event_request = request("io_tether_pact", "risky", &key);
    let service = fixture.service();

    let first = service.resolve_event(event_request).expect("grant event");
    let splash = first.splash.as_ref().expect("grant splash");
    assert_eq!(splash.mode, "grant");
    assert_eq!(splash.victims.len(), 1);
    assert_eq!(splash.victims[0].0, partner);
    assert_eq!(fixture.balance(partner), 80 + splash.victims[0].1);
    let partner_after = fixture.balance(partner);

    let retry = service.resolve_event(event_request).expect("grant retry");
    assert!(!retry.applied_now);
    assert_eq!(fixture.balance(partner), partner_after);
    assert_eq!(fixture.count_actions(partner, "splash_victim"), 1);
}

#[test]
fn resolve_helltide_event_sets_modifier() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let key = key_for_outcome(&fixture.snapshot(), "helltide_bell", "risky", true);
    let event_request = request("helltide_bell", "risky", &key);
    let service = fixture.service();
    fixture
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_event_actor
             BEFORE INSERT ON dig_actions
             WHEN NEW.action_type = 'event'
             BEGIN SELECT RAISE(ABORT, 'forced actor audit failure'); END;",
        )
        .expect("install actor failure");

    assert!(matches!(
        service.resolve_event(event_request),
        Err(DigEventRuntimeError::EventRepository(_))
    ));
    let expires_at = fixture
        .connection()
        .query_row(
            "SELECT expires_at FROM dig_guild_modifiers
              WHERE guild_id=?1 AND modifier_id='helltide_active'",
            params![GUILD],
            |row| row.get::<_, i64>(0),
        )
        .expect("modifier committed before actor");
    assert_eq!(expires_at, NOW + 1_800);
    fixture
        .connection()
        .execute("DROP TRIGGER reject_event_actor", [])
        .expect("remove actor failure");

    let recovered = service
        .resolve_event(event_request)
        .expect("modifier retry");
    let modifier = recovered.guild_modifier.expect("typed modifier outcome");
    assert!(!modifier.applied_now);
    assert_eq!(modifier.expires_at, expires_at);
    assert_eq!(fixture.count_actions(ACTOR, "event_modifier"), 1);
}

#[test]
fn burn_splash_scales_actor_payout_from_actual_destroyed_jc() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 70, 0);
    fixture.seed_actor(ACTOR + 1, 200, 20, 0);
    fixture.seed_actor(ACTOR + 2, 40, 20, 0);
    fixture.seed_actor(ACTOR + 3, 1, 20, 0);
    let key = key_for_outcome(&fixture.snapshot(), "wealth_siphon", "risky", true);
    let event_request = request("wealth_siphon", "risky", &key);
    let service = fixture.service();

    let outcome = service.resolve_event(event_request).expect("burn event");
    let splash = outcome.splash.as_ref().expect("burn splash");
    let resolution = outcome.resolution.as_ref().expect("typed resolution");
    assert_eq!(splash.mode, "burn");
    assert_eq!(splash.victims.len(), 1);
    assert!(splash.total_moved > 0);
    let ratio = resolution
        .splash_payout_ratio
        .expect("actual burn payout ratio");
    assert!((ratio - (1.0 / 3.0)).abs() < 1e-9);
    assert!(resolution.economy_gross_jc < 59);
    let victim_balance = fixture.balance(ACTOR + 1);
    let reserve =
        || {
            fixture.connection().query_row(
            "SELECT COALESCE(SUM(total_collected), 0) FROM nonprofit_fund WHERE guild_id=?1",
            [GUILD],
            |row| row.get::<_, i64>(0),
        ).unwrap()
        };
    let retained = (splash.total_moved - resolution.jc).max(0);
    assert_eq!(reserve(), retained);

    let mut config = service.config.clone();
    config.minigame_jc_delta_scale = 2.0;
    let restarted = DigEventRuntimeService::sqlite_with_config(fixture.database.path(), config);
    let retry = restarted.resolve_event(event_request).expect("burn retry");
    assert!(!retry.applied_now);
    let replayed = retry.resolution.unwrap();
    assert_eq!(replayed.splash_payout_ratio, resolution.splash_payout_ratio);
    assert_eq!(replayed.jc, resolution.jc);
    assert_eq!(fixture.balance(ACTOR + 1), victim_balance);
    assert_eq!(reserve(), retained);
}

#[test]
fn protected_burn_reports_absorption_and_uses_post_shield_loss() {
    let fixture = Fixture::new();
    let victim = ACTOR + 1;
    fixture.seed_actor(ACTOR, 100, 70, 0);
    fixture.seed_actor(victim, 200, 20, 0);
    fixture
        .connection()
        .execute(
            "INSERT INTO manashop_buffs (
                 discord_id, guild_id, buff_type, granted_at, expires_at,
                 triggered, data
             ) VALUES (?1, ?2, 'aegis', ?3, ?4, 0, ?5)",
            params![
                victim,
                GUILD,
                NOW - 1,
                NOW + 100,
                r#"{"capacity":10,"capacity_remaining":10,"rate":1.0}"#
            ],
        )
        .expect("seed Aegis protection");
    let key = key_for_outcome(&fixture.snapshot(), "wealth_siphon", "risky", true);
    let outcome = fixture
        .service()
        .resolve_event(request("wealth_siphon", "risky", &key))
        .expect("protected burn event");

    let splash = outcome.splash.as_ref().expect("protected splash");
    let nominal_penalty =
        scale_deflationary_minigame_jc_delta(strengthen_dig_event_penalty(10) as f64, 1.0);
    assert_eq!(splash.absorbed_total, 10);
    assert_eq!(splash.shielded_count, 1);
    assert_eq!(splash.total_moved, nominal_penalty - 10);
    assert_eq!(fixture.balance(victim), 200 - splash.total_moved);
    let ratio = outcome
        .resolution
        .as_ref()
        .and_then(|resolution| resolution.splash_payout_ratio)
        .expect("protected payout ratio");
    let expected_ratio = splash.total_moved as f64 / (nominal_penalty * 3) as f64;
    assert!((ratio - expected_ratio).abs() < 1e-9);
    assert_eq!(
        fixture
            .connection()
            .query_row("SELECT COUNT(*) FROM mana_protection_events", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("protection audit count"),
        1
    );
}

#[test]
fn resolve_event_grants_and_returns_unique_gear_atomically() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 100, 0);
    let key = key_for_outcome(&fixture.snapshot(), "collapsed_armory", "risky", true);
    let event_request = request("collapsed_armory", "risky", &key);
    let service = fixture.service();

    let first = service.resolve_event(event_request).expect("gear event");
    let reward_id = match &first.resolution.as_ref().expect("resolution").reward {
        Some(CanonicalReward::Gear(item_id)) => item_id,
        reward => panic!("expected gear reward, got {reward:?}"),
    };
    let row = fixture
        .connection()
        .query_row(
            "SELECT item_id, source FROM dig_gear WHERE id=?1",
            params![first.reward_row_id.expect("reward row")],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .expect("persisted gear reward");
    assert_eq!(row.0, *reward_id);
    assert_eq!(row.1, "event:collapsed_armory");

    let retry = service
        .resolve_event(event_request)
        .expect("gear event retry");
    assert!(!retry.applied_now);
    assert_eq!(retry.reward_row_id, first.reward_row_id);
    assert_eq!(
        fixture
            .connection()
            .query_row("SELECT COUNT(*) FROM dig_gear", [], |row| row
                .get::<_, i64>(0))
            .expect("gear count"),
        1
    );
}

#[test]
fn resolve_event_gear_grant_rolls_back_with_event_log_failure() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 100, 0);
    let key = key_for_outcome(&fixture.snapshot(), "collapsed_armory", "risky", true);
    fixture
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_event_log
             BEFORE INSERT ON dig_actions
             WHEN NEW.action_type = 'event'
             BEGIN SELECT RAISE(ABORT, 'forced event log failure'); END;",
        )
        .expect("install event-log failure");

    let result = fixture
        .service()
        .resolve_event(request("collapsed_armory", "risky", &key));
    assert!(
        result.is_err(),
        "event log failure must abort gear settlement"
    );
    assert_eq!(
        fixture
            .connection()
            .query_row("SELECT COUNT(*) FROM dig_gear", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("gear count"),
        0
    );
    assert_eq!(fixture.balance(ACTOR), 100);
}

#[test]
fn event_result_embed_surfaces_gear_drop_details() {
    let presentation = gear_drop_presentation(
        "Glassbreaker Pick",
        "weapon",
        8,
        "Diamond dig bonuses; +2 boss damage; -8% hit chance.",
    );
    assert_eq!(presentation.field_name, "Gear Drop");
    assert!(presentation.field_value.contains("**Glassbreaker Pick**"));
    assert!(presentation.field_value.contains("Weapon"));
    assert!(presentation.field_value.contains("Durability: 8"));
    assert!(
        presentation
            .field_value
            .contains("Diamond dig bonuses; +2 boss damage; -8% hit chance.")
    );
    assert!(
        presentation
            .field_value
            .contains("Stored in your gear inventory. View with `/dig gear`.")
    );
}

#[test]
fn migrated_artifact_reward_pool_loads_owned_set_once_before_settlement() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 100, 0);
    for index in 0..8 {
        fixture
            .connection()
            .execute(
                "INSERT INTO dig_inventory (
                     discord_id, guild_id, item_type, queued, created_at
                 ) VALUES (?1, ?2, 'lantern', 0, ?3)",
                params![ACTOR, GUILD, index],
            )
            .expect("fill inventory before artifact reward");
    }
    let key = key_for_outcome(&fixture.snapshot(), "song_below_stone", "risky", true);
    let outcome = fixture
        .service()
        .resolve_event(request("song_below_stone", "risky", &key))
        .expect("artifact reward event");

    assert!(outcome.success);
    assert!(matches!(
        outcome.resolution.as_ref().expect("resolution").reward,
        Some(CanonicalReward::Artifact(_))
    ));
    assert_eq!(
        fixture
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM dig_artifacts
                  WHERE discord_id=?1 AND guild_id=?2",
                params![ACTOR, GUILD],
                |row| row.get::<_, i64>(0),
            )
            .expect("artifact reward row count"),
        1,
    );
}

#[test]
fn tunnel_findings_lock_only_opens_for_the_waterline_tune() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 55, 7);
    let service = fixture.service();
    let prompt =
        canonical_event_action_presentation("drowned_lock", 0, r#"["reading_the_stone"]"#, 0)
            .unwrap();
    assert!(!prompt.safe_disabled);
    assert_eq!(
        prompt.reading_the_stone_hint.as_deref(),
        Some(READING_THE_STONE_RISKY_HINTS[0])
    );
    for (choice, solved) in [("safe", false), ("risky", true), ("desperate", false)] {
        let action_id = fixture.seed_event_dig_action("drowned_lock");
        let result = service
            .resolve_action_event(DigEventActionRequest {
                discord_id: ACTOR,
                guild_id: GUILD,
                dig_action_id: action_id,
                choice,
                now: NOW,
            })
            .unwrap();
        assert_eq!(
            result.resolution.as_ref().expect("playable lock").succeeded,
            solved
        );
        assert_eq!(
            result
                .chain_event
                .as_ref()
                .map(|event| event.event_id.as_str()),
            solved.then_some("lockkeepers_strongbox")
        );
        if solved {
            let open = DigEventActionRequest {
                discord_id: ACTOR,
                guild_id: GUILD,
                dig_action_id: result.action_id.unwrap(),
                choice: "safe",
                now: NOW,
            };
            let box_result = service.resolve_action_event(open).unwrap();
            assert_eq!(
                box_result.resolution.unwrap().reward,
                Some(CanonicalReward::Consumable("rescue_line".into()))
            );
            assert!(!service.resolve_action_event(open).unwrap().applied_now);
        }
    }
}

#[test]
fn deterministic_authored_chain_is_preserved_in_typed_outcome() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 200, 6);
    let outcome = fixture
        .service()
        .resolve_event(request(
            "hollow_court_overture",
            "safe",
            "event:authored-chain:1",
        ))
        .expect("authored chain event");

    let chain = outcome.chain_event.expect("authored follow-up");
    assert_eq!(chain.event_id, "hollow_court_audience");
    assert_eq!(
        outcome
            .resolution
            .as_ref()
            .and_then(|resolution| resolution.chained_event_id.as_deref()),
        Some("hollow_court_audience")
    );
}

#[test]
fn chained_event_is_playable_owned_durable_and_finishes_authored_story() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 200, 9);
    let action_id = fixture.seed_event_dig_action("hollow_court_overture");
    let first = fixture
        .service()
        .resolve_action_event(DigEventActionRequest {
            discord_id: ACTOR,
            guild_id: GUILD,
            dig_action_id: action_id,
            choice: "safe",
            now: NOW,
        })
        .expect("first event");
    let followup_id = first.action_id.expect("settled parent");
    let prompt = fixture
        .service()
        .action_presentation(ACTOR, GUILD, followup_id, NOW)
        .expect("reload chain after restart")
        .expect("playable chain");
    assert_eq!(prompt.event.event_id, "hollow_court_audience");
    assert!(
        fixture
            .service()
            .action_presentation(ACTOR + 1, GUILD, followup_id, NOW)
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .service()
            .action_presentation(ACTOR, GUILD + 1, followup_id, NOW)
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .service()
            .action_presentation(ACTOR, GUILD, followup_id, NOW + 60)
            .unwrap()
            .is_none()
    );
    let request = DigEventActionRequest {
        discord_id: ACTOR,
        guild_id: GUILD,
        dig_action_id: followup_id,
        choice: "safe",
        now: NOW,
    };
    let second = fixture
        .service()
        .resolve_action_event(request)
        .expect("play chain");
    assert!(second.success);
    assert_eq!(
        second.chain_event.as_ref().unwrap().event_id,
        "hollow_court_recess"
    );
    let balance = fixture.balance(ACTOR);
    let replay = fixture
        .service()
        .resolve_action_event(request)
        .expect("retry chain");
    assert!(!replay.applied_now);
    assert_eq!(fixture.balance(ACTOR), balance);
    assert_eq!(fixture.count_actions(ACTOR, "event"), 2);
    let finale = fixture
        .service()
        .resolve_action_event(DigEventActionRequest {
            dig_action_id: second.action_id.unwrap(),
            ..request
        })
        .expect("finish authored story");
    assert!(finale.success);
    assert!(
        finale.chain_event.is_none(),
        "authored stories cannot restart random chains"
    );
}

#[test]
fn only_a_desperate_win_starts_a_quest() {
    for (choice, succeeded, next_step) in [
        ("safe", true, None),
        ("risky", true, None),
        ("desperate", false, None),
        ("desperate", true, Some(2)),
    ] {
        let fixture = Fixture::new();
        fixture.seed_actor(ACTOR, 100, 25, 0);
        let key = key_for_outcome(&fixture.snapshot(), "agh_s1", choice, succeeded);
        let outcome = fixture
            .service()
            .resolve_event(request("agh_s1", choice, &key))
            .expect("quest starter");
        assert_eq!(outcome.resolution.expect("resolution").succeeded, succeeded);
        let quest = DigEventRuntimeRepository::new(fixture.database.path())
            .quest_snapshot(
                DigEventActorKey {
                    discord_id: ACTOR,
                    guild_id: Some(GUILD),
                },
                NOW,
            )
            .expect("quest state");
        assert_eq!(quest.active_quest_step, next_step, "{choice}: {succeeded}");
    }
}

#[test]
fn random_chains_never_reach_a_quest_event() {
    for index in 0..1_000 {
        let chained = canonical_chain_event(
            "enchanting_table",
            50,
            7,
            Some(0.0),
            Some(f64::from(index) / 1_000.0),
        )
        .expect("a winning chain roll picks an event");
        assert_eq!(chained.quest_id, None, "{}", chained.id);
    }
}

#[test]
fn completed_quest_finale_resumes_after_complete_first_failure() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 100, 0);
    fixture
        .connection()
        .execute(
            "INSERT INTO dig_quests (
                 discord_id, guild_id, active_quest_id, active_quest_step,
                 completed_quests, last_updated_at
             ) VALUES (?1, ?2, 'agh_lost_trial', 5, '[]', ?3)",
            params![ACTOR, GUILD, NOW - 1],
        )
        .expect("seed final quest step");
    let key = key_for_outcome(&fixture.snapshot(), "agh_s5", "desperate", true);
    let event_request = request("agh_s5", "desperate", &key);
    let service = fixture.service();
    fixture
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_quest_finale
             BEFORE INSERT ON dig_actions
             WHEN NEW.action_type = 'quest_finale_jc'
             BEGIN SELECT RAISE(ABORT, 'forced finale failure'); END;",
        )
        .expect("install finale failure");

    let first = service
        .resolve_event(event_request)
        .expect("complete quest");
    assert!(first.success);
    assert!(first.quest_finale.is_none());
    let completed: String = fixture
        .connection()
        .query_row(
            "SELECT completed_quests FROM dig_quests
              WHERE discord_id=?1 AND guild_id=?2",
            params![ACTOR, GUILD],
            |row| row.get(0),
        )
        .expect("completed quest state");
    assert!(completed.contains("agh_lost_trial"));
    fixture
        .connection()
        .execute("DROP TRIGGER reject_quest_finale", [])
        .expect("remove finale failure");

    let recovered = service.resolve_event(event_request).expect("resume finale");
    assert!(!recovered.applied_now);
    let DigEventQuestFinale::JcAndModifier {
        quest_id,
        gross_jc,
        net_jc,
        modifier,
        ..
    } = recovered.quest_finale.expect("resumed finale")
    else {
        panic!("expected JC quest finale");
    };
    assert_eq!(quest_id, "agh_lost_trial");
    assert_eq!((gross_jc, net_jc), (75, 49));
    assert_eq!(
        fixture.balance(ACTOR),
        100 + first.resolution.expect("final stage").jc + net_jc
    );
    assert_eq!(
        modifier.expect("finale modifier").modifier_id,
        "reagent_spill"
    );
    assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
    assert_eq!(fixture.count_actions(ACTOR, "quest_finale_jc"), 1);
}

#[test]
fn splash_replay_reuses_the_original_victims_instead_of_the_new_richest() {
    // richest_n victims are chosen by live balance, and the first execution's
    // own steal reorders that ranking. A replay -- duplicate delivery, the
    // crash-recovery worker, or a Conflict retry -- must target the victims it
    // already committed against; re-selecting would debit a fresh player who
    // has no exact-once key, creating money for the digger.
    let fixture = Fixture::new();
    let first_richest = ACTOR + 1;
    let runner_up = ACTOR + 2;
    fixture.seed_actor(ACTOR, 100, 50, 0);
    fixture.seed_actor(first_richest, 200, 50, 0);
    fixture.seed_actor(runner_up, 195, 50, 0);
    let key = key_for_outcome(&fixture.snapshot(), "crow_snipe", "risky", true);
    let event_request = request("crow_snipe", "risky", &key);
    let service = fixture.service();
    fixture
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_event_actor
             BEFORE INSERT ON dig_actions
             WHEN NEW.action_type = 'event'
             BEGIN SELECT RAISE(ABORT, 'forced actor audit failure'); END;",
        )
        .expect("install actor failure");

    assert!(matches!(
        service.resolve_event(event_request),
        Err(DigEventRuntimeError::EventRepository(_))
    ));
    let stolen = 200 - fixture.balance(first_richest);
    assert!(stolen > 0, "the richest player was robbed first");
    assert!(
        fixture.balance(first_richest) < 195,
        "the steal must leave the runner-up as the new richest, \
         which is what a replay would re-select"
    );
    assert_eq!(fixture.balance(runner_up), 195);
    fixture
        .connection()
        .execute("DROP TRIGGER reject_event_actor", [])
        .expect("remove actor failure");

    let recovered = service
        .resolve_event(event_request)
        .expect("restart recovery");
    assert!(recovered.success);

    assert_eq!(
        fixture.balance(runner_up),
        195,
        "the replay must not rob a victim the first execution never touched"
    );
    assert_eq!(fixture.count_actions(runner_up, "splash_victim"), 0);
    assert_eq!(fixture.count_actions(first_richest, "splash_victim"), 1);
    assert_eq!(fixture.count_actions(ACTOR, "splash_thief"), 1);
    assert_eq!(
        fixture.balance(ACTOR),
        100 + stolen + recovered.resolution.as_ref().expect("resolution").jc,
        "the digger is credited exactly once"
    );
}

#[test]
fn event_seeds_are_not_computable_from_the_button_the_player_clicks() {
    // The event key carries the action id that is printed verbatim in the
    // button, and the choice is one of the hashed fields, so without a
    // server-side secret a player could compute the outcome of both branches
    // offline and always take the winning one.
    let key = "dig-action:4242";
    let safe = request("underground_stream", "safe", key);
    let secret = super::super::dig_runtime::DigRuntimeConfig::production().entropy_secret;
    assert_ne!(secret, 0, "production draws a real secret");

    assert_ne!(
        event_seed(safe, secret),
        event_seed(safe, 0),
        "the public-field seed must not survive into production"
    );
    // Deterministic replay inside one process still holds, which the CAS
    // retries depend on.
    assert_eq!(event_seed(safe, secret), event_seed(safe, secret));
    // The default config keeps the legacy seed so tests stay deterministic.
    assert_eq!(
        super::super::dig_runtime::DigRuntimeConfig::default().entropy_secret,
        0
    );
}

#[test]
fn splash_replay_reuses_victims_debited_before_their_audit_row_was_written() {
    // A hostile splash moves money and writes hostile_loss_events in one
    // transaction, then appends its dig_actions audit row in another. A stop in
    // that window must not let the replay re-select against the post-burn
    // ranking and debit somebody new.
    let fixture = Fixture::new();
    let first_richest = ACTOR + 1;
    let runner_up = ACTOR + 2;
    fixture.seed_actor(ACTOR, 100, 50, 0);
    fixture.seed_actor(first_richest, 200, 50, 0);
    fixture.seed_actor(runner_up, 195, 50, 0);
    let key = key_for_outcome(&fixture.snapshot(), "crow_snipe", "risky", true);
    let event_request = request("crow_snipe", "risky", &key);
    let service = fixture.service();
    fixture
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_event_actor
             BEFORE INSERT ON dig_actions
             WHEN NEW.action_type = 'event'
             BEGIN SELECT RAISE(ABORT, 'forced actor audit failure'); END;",
        )
        .expect("install actor failure");
    assert!(matches!(
        service.resolve_event(event_request),
        Err(DigEventRuntimeError::EventRepository(_))
    ));
    let stolen = 200 - fixture.balance(first_richest);
    assert!(stolen > 0);

    // A legacy transfer could commit before the victim and thief audits,
    // before plans existed to record the selected branch.
    fixture
        .connection()
        .execute_batch(
            "DELETE FROM dig_actions WHERE action_type IN ('splash_victim','splash_thief');
                        DELETE FROM app_kv WHERE key GLOB 'dig:event-effects:*';
                        DROP TRIGGER reject_event_actor;",
        )
        .unwrap();
    let mut config = service.config.clone();
    config.minigame_jc_delta_scale = 2.0;
    let restarted = DigEventRuntimeService::sqlite_with_config(fixture.database.path(), config);
    assert!(matches!(
        restarted.resolve_event(request("crow_snipe", "safe", &key)),
        Err(DigEventRuntimeError::EventRepository(
            DigEventRuntimeRepositoryError::IdempotencyConflict
        ))
    ));
    let recovered = restarted
        .resolve_event(event_request)
        .expect("restart recovery");
    assert_eq!(recovered.splash.unwrap().victims, [(first_richest, stolen)]);
    assert_eq!(fixture.balance(first_richest), 200 - stolen);
    assert_eq!(
        fixture.balance(runner_up),
        195,
        "the replay must not rob a victim the first execution never touched"
    );
    assert_eq!(fixture.count_actions(runner_up, "splash_victim"), 0);
}

#[test]
fn event_loss_takes_the_balance_but_never_pushes_into_debt() {
    for (balance, expected_jc) in [(3, -3), (0, 0), (-20, 0)] {
        let fixture = Fixture::new();
        fixture.seed_actor(ACTOR, balance, 50, 0);
        let outcome = fixture
            .service()
            .resolve_event(request("grenths_tithe", "safe", "event:tithe:debt"))
            .expect("tithe resolves");
        let resolution = outcome.resolution.as_ref().expect("typed resolution");
        assert!(outcome.success && outcome.applied_now);
        assert_eq!(resolution.jc, expected_jc, "balance {balance}");
        assert_eq!(fixture.balance(ACTOR), balance + expected_jc);
        let event = request("grenths_tithe", "safe", "event:tithe:debt");
        let duplicate = fixture.service().resolve_event(event).unwrap();
        assert_eq!(duplicate.resolution.unwrap().jc, expected_jc);
        fixture
            .connection()
            .execute(
                "UPDATE players SET jopacoin_balance=100 WHERE discord_id=?1 AND guild_id=?2",
                params![ACTOR, GUILD],
            )
            .unwrap();
        let delivered = fixture
            .service()
            .resolve_event_with_delivery(
                event,
                DigEventDeliveryContext::new(ACTOR, GUILD, 512, 801),
            )
            .unwrap();
        assert_eq!(delivered.resolution.unwrap().jc, expected_jc);
        assert_eq!(delivered.balance_after, balance + expected_jc);
        assert_eq!(fixture.balance(ACTOR), 100);
    }
}

#[test]
fn durable_chain_retries_and_recovery_preserve_the_committed_prompt_after_actor_drift() {
    for pending in [false, true] {
        let fixture = Fixture::new();
        fixture.seed_actor(ACTOR, 100, 200, 9);
        let service = fixture.service();
        let event_request = request("hollow_court_overture", "safe", "event:immutable-chain");
        let first = service
            .resolve_event_with_delivery(
                event_request,
                DigEventDeliveryContext::new(ACTOR, GUILD, 501, 601),
            )
            .expect("commit chain");
        let resolved_id = first.action_id.expect("settled action");
        assert_eq!(
            first.chain_prompt.as_ref().unwrap().event.event_id,
            "hollow_court_audience"
        );
        if pending {
            fixture
                .connection()
                .execute(
                    "UPDATE dig_actions SET detail=json_set(detail,
                   '$.event_delivery.state','pending',
                   '$.event_delivery.outcome.action_id',NULL) WHERE id=?1",
                    [resolved_id],
                )
                .unwrap();
        }
        fixture
            .connection()
            .execute(
                "UPDATE tunnels SET depth=5, luminosity=0, prestige_level=0, prestige_perks='[]'
              WHERE discord_id=?1 AND guild_id=?2",
                params![ACTOR, GUILD],
            )
            .unwrap();
        let balance = fixture.balance(ACTOR);
        let outcome = if pending {
            service
                .recover_event_delivery(resolved_id)
                .expect("recover frozen result")
                .unwrap()
        } else {
            service
                .resolve_event_with_delivery(
                    event_request,
                    DigEventDeliveryContext::new(ACTOR, GUILD, 502, 601),
                )
                .expect("retry frozen result")
        };
        assert!(!outcome.applied_now);
        assert_eq!(outcome.chain_event, first.chain_event);
        assert_eq!(outcome.chain_prompt, first.chain_prompt);
        assert_eq!(outcome.resolution, first.resolution);
        assert_eq!(outcome.depth_after, first.depth_after);
        assert_eq!(outcome.action_id, first.action_id);
        assert_eq!(fixture.balance(ACTOR), balance);
        assert_eq!(fixture.snapshot().depth, 5);
        assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
        assert!(
            service
                .recover_event_delivery(resolved_id)
                .unwrap()
                .is_none()
        );
        let duplicate = service
            .resolve_event_with_delivery(
                event_request,
                DigEventDeliveryContext::new(ACTOR, GUILD, 503, 601),
            )
            .expect("second retry");
        assert_eq!(duplicate.chain_prompt, first.chain_prompt);
        assert!(!duplicate.applied_now);
        assert_eq!(fixture.balance(ACTOR), balance);
    }
}

#[test]
fn durable_event_retry_rejects_another_choice_and_keeps_owner_scope() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    let service = fixture.service();
    let event_request = request("underground_stream", "safe", "event:scoped-retry");
    service
        .resolve_event_with_delivery(
            event_request,
            DigEventDeliveryContext::new(ACTOR, GUILD, 504, 601),
        )
        .unwrap();
    let balance = fixture.balance(ACTOR);
    assert!(matches!(
        service.resolve_event(DigRuntimeEventRequest {
            choice: "risky",
            ..event_request
        }),
        Err(DigEventRuntimeError::EventRepository(
            DigEventRuntimeRepositoryError::IdempotencyConflict
        ))
    ));
    let repository = DigEventRuntimeRepository::new(fixture.database.path());
    for key in [
        DigEventActorKey {
            discord_id: ACTOR + 1,
            guild_id: Some(GUILD),
        },
        DigEventActorKey {
            discord_id: ACTOR,
            guild_id: Some(GUILD + 1),
        },
    ] {
        assert!(
            repository
                .event_delivery_by_key(
                    key,
                    event_request.event_key,
                    event_request.event_id,
                    event_request.choice
                )
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(fixture.balance(ACTOR), balance);
    assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
}

#[test]
fn pending_gear_event_recovers_original_reward_row_without_another_drop() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 100, 0);
    let key = key_for_outcome(&fixture.snapshot(), "collapsed_armory", "risky", true);
    let service = fixture.service();
    let first = service
        .resolve_event_with_delivery(
            request("collapsed_armory", "risky", &key),
            DigEventDeliveryContext::new(ACTOR, GUILD, 505, 601),
        )
        .unwrap();
    assert!(first.reward_row_id.is_some());
    fixture
        .connection()
        .execute(
            "UPDATE dig_actions SET detail=json_set(detail,
        '$.event_delivery.state','pending', '$.event_delivery.outcome.action_id',NULL,
        '$.event_delivery.outcome.reward_row_id',NULL) WHERE id=?1",
            [first.action_id.unwrap()],
        )
        .unwrap();
    let recovered = service
        .recover_event_delivery(first.action_id.unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(recovered.reward_row_id, first.reward_row_id);
    assert_eq!(recovered.resolution, first.resolution);
    assert_eq!(
        fixture
            .connection()
            .query_row("SELECT COUNT(*) FROM dig_gear", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn pending_quest_finale_uses_stable_relic_rolls_and_grants_exactly_once() {
    let mut expected_finale = None;
    for interrupted in [false, true] {
        let fixture = Fixture::new();
        fixture.seed_actor(ACTOR, 100, 100, 2);
        fixture
            .connection()
            .execute(
                "INSERT INTO dig_quests
            (discord_id,guild_id,active_quest_id,active_quest_step,completed_quests,last_updated_at)
            VALUES (?1,?2,'necropolis_below',5,'[]',?3)",
                params![ACTOR, GUILD, NOW - 1],
            )
            .unwrap();
        let key = key_for_outcome(&fixture.snapshot(), "necro_s5", "desperate", true);
        if interrupted {
            fixture
                .connection()
                .execute_batch(
                    "CREATE TRIGGER reject_relic_finale
                BEFORE INSERT ON dig_actions WHEN NEW.action_type='quest_finale_relic'
                BEGIN SELECT RAISE(ABORT, 'stop before relic commit'); END;",
                )
                .unwrap();
        }
        let service = fixture.service();
        let first = service
            .resolve_event_with_delivery(
                request("necro_s5", "desperate", &key),
                DigEventDeliveryContext::new(ACTOR, GUILD, 506, 601),
            )
            .unwrap();
        if !interrupted {
            expected_finale = first.quest_finale;
            assert!(expected_finale.is_some());
            continue;
        }
        assert!(first.quest_finale.is_none());
        let action_id = first.action_id.unwrap();
        assert_eq!(
            service
                .pending_event_delivery_recoveries(DigEventPendingDeliveryQuery {
                    guild_id: Some(GUILD),
                    discord_id: Some(ACTOR),
                    limit: 10,
                })
                .unwrap()
                .len(),
            1,
            "failed finale stays pending without rewriting delivery state"
        );
        fixture
            .connection()
            .execute_batch(
                "DROP TRIGGER reject_relic_finale;
            UPDATE tunnels SET depth=0,prestige_level=0,luminosity=0;",
            )
            .unwrap();
        let balance = fixture.balance(ACTOR);
        let recovered = service.recover_event_delivery(action_id).unwrap().unwrap();
        assert_eq!(recovered.quest_finale, expected_finale);
        assert_eq!(fixture.count_actions(ACTOR, "quest_finale_relic"), 1);
        assert_eq!(fixture.balance(ACTOR), balance);
        assert!(service.recover_event_delivery(action_id).unwrap().is_none());
        let retry = service
            .resolve_event(request("necro_s5", "desperate", &key))
            .unwrap();
        assert_eq!(retry.quest_finale, expected_finale);
        assert_eq!(fixture.count_actions(ACTOR, "quest_finale_relic"), 1);
    }
}

#[test]
fn frozen_retry_preserves_pitch_black_safe_choice_normalization() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    fixture
        .connection()
        .execute("UPDATE tunnels SET luminosity=0", [])
        .unwrap();
    let service = fixture.service();
    let event_request = request("underground_stream", "safe", "event:black-retry");
    let first = service
        .resolve_event_with_delivery(
            event_request,
            DigEventDeliveryContext::new(ACTOR, GUILD, 507, 601),
        )
        .unwrap();
    assert_eq!(first.resolution.as_ref().unwrap().choice, "risky");
    fixture
        .connection()
        .execute("UPDATE tunnels SET luminosity=100", [])
        .unwrap();
    let retry = service
        .resolve_event_with_delivery(
            event_request,
            DigEventDeliveryContext::new(ACTOR, GUILD, 508, 601),
        )
        .unwrap();
    assert_eq!(retry.resolution, first.resolution);
    assert!(!retry.applied_now);
    assert!(matches!(
        service.resolve_event(DigRuntimeEventRequest {
            choice: "risky",
            ..event_request
        }),
        Err(DigEventRuntimeError::EventRepository(
            DigEventRuntimeRepositoryError::IdempotencyConflict
        ))
    ));
    assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
}

#[test]
fn pending_quest_start_recovers_failed_mutation_and_legacy_missing_prestige() {
    for stored_prestige in [None, Some(0), Some(2)] {
        let fixture = Fixture::new();
        fixture.seed_actor(ACTOR, 100, 100, 2);
        fixture
            .connection()
            .execute_batch(
                "CREATE TRIGGER reject_quest_start
            BEFORE INSERT ON dig_quests BEGIN SELECT RAISE(ABORT,'quest write unavailable'); END;",
            )
            .unwrap();
        let key = key_for_outcome(&fixture.snapshot(), "necro_s1", "desperate", true);
        let service = fixture.service();
        let first = service
            .resolve_event_with_delivery(
                request("necro_s1", "desperate", &key),
                DigEventDeliveryContext::new(ACTOR, GUILD, 509, 601),
            )
            .unwrap();
        let action_id = first.action_id.unwrap();
        assert_eq!(
            service
                .pending_event_delivery_recoveries(DigEventPendingDeliveryQuery {
                    guild_id: Some(GUILD),
                    discord_id: Some(ACTOR),
                    limit: 10,
                })
                .unwrap()
                .len(),
            1,
            "failed quest mutation stays pending"
        );
        match stored_prestige {
            None => {
                fixture.connection().execute("UPDATE dig_actions SET detail=json_remove(detail,'$.prestige_level') WHERE id=?1",[action_id]).unwrap();
            }
            Some(prestige) => {
                fixture.connection().execute("UPDATE dig_actions SET detail=json_set(detail,'$.prestige_level',?2) WHERE id=?1",params![action_id,prestige]).unwrap();
            }
        }
        fixture
            .connection()
            .execute_batch("DROP TRIGGER reject_quest_start;")
            .unwrap();
        let balance = fixture.balance(ACTOR);
        service.recover_event_delivery(action_id).unwrap().unwrap();
        let active: i64 = fixture
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM dig_quests WHERE active_quest_id='necropolis_below'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(active, i64::from(stored_prestige != Some(0)));
        assert_eq!(fixture.balance(ACTOR), balance);
        assert_eq!(fixture.count_actions(ACTOR, "event"), 1);
        assert!(service.recover_event_delivery(action_id).unwrap().is_none());
    }
}

#[test]
fn pending_legacy_relic_finale_uses_already_granted_artifact_metadata() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 100, 2);
    fixture
        .connection()
        .execute(
            "INSERT INTO dig_quests
        (discord_id,guild_id,active_quest_id,active_quest_step,completed_quests,last_updated_at)
        VALUES (?1,?2,'necropolis_below',5,'[]',?3)",
            params![ACTOR, GUILD, NOW - 1],
        )
        .unwrap();
    let key = key_for_outcome(&fixture.snapshot(), "necro_s5", "desperate", true);
    let service = fixture.service();
    let first = service
        .resolve_event_with_delivery(
            request("necro_s5", "desperate", &key),
            DigEventDeliveryContext::new(ACTOR, GUILD, 510, 601),
        )
        .unwrap();
    let DigEventQuestFinale::Relic {
        reward_row_id: Some(relic_row),
        ..
    } = first.quest_finale.unwrap()
    else {
        panic!("relic finale");
    };
    let old_stats = vec!["streak_immunity".to_owned(), "boss_hp_minus_10".to_owned()];
    let old_artifact =
        "pinnacle:Cloak of the Necropolis:Long Silence:streak_immunity:boss_hp_minus_10";
    fixture
        .connection()
        .execute(
            "UPDATE dig_artifacts SET artifact_id=?2 WHERE id=?1",
            params![relic_row, old_artifact],
        )
        .unwrap();
    fixture
        .connection()
        .execute(
            "UPDATE dig_actions SET detail=json_set(json_remove(detail,'$.artifact_id'),
        '$.relic_stat_ids',json(?1)) WHERE action_type='quest_finale_relic'",
            [serde_json::to_string(&old_stats).unwrap()],
        )
        .unwrap();
    fixture
        .connection()
        .execute(
            "UPDATE dig_actions SET detail=json_set(json_remove(detail,'$.prestige_level'),
        '$.event_delivery.state','pending','$.event_delivery.outcome.quest_finale',NULL)
        WHERE id=?1",
            [first.action_id.unwrap()],
        )
        .unwrap();
    let recovered = service
        .recover_event_delivery(first.action_id.unwrap())
        .unwrap()
        .unwrap();
    let DigEventQuestFinale::Relic {
        artifact_id,
        relic_stat_ids,
        reward_row_id,
        ..
    } = recovered.quest_finale.unwrap()
    else {
        panic!("recovered relic");
    };
    assert_eq!(artifact_id, old_artifact);
    assert_eq!(relic_stat_ids, old_stats);
    assert_eq!(reward_row_id, Some(relic_row));
    assert_eq!(fixture.count_actions(ACTOR, "quest_finale_relic"), 1);
}

/// The first authored, non-splash event whose `choice` failure satisfies
/// `wanted` while its success neither costs streak days nor curses.
fn authored_failure(
    choice: &str,
    wanted: impl Fn(&crate::dig_loot::CanonicalEventOutcome) -> bool,
) -> (String, crate::dig_loot::CanonicalEventOutcome) {
    crate::dig_loot::canonical_event_catalog()
        .iter()
        .filter(|event| event.splash.is_none())
        .find_map(|event| {
            let option = match choice {
                "risky" => event.risky_option.as_ref(),
                "desperate" => event.desperate_option.as_ref(),
                _ => None,
            }?;
            let failure = option.failure.as_ref()?;
            (wanted(failure)
                && !failure.cave_in
                && option.success.streak_loss == 0
                && option.success.curse.is_none())
            .then(|| (event.id.clone(), failure.clone()))
        })
        .unwrap_or_else(|| panic!("an authored {choice} failure"))
}

fn set_streak(fixture: &Fixture, streak_days: i64) {
    fixture
        .connection()
        .execute(
            "UPDATE tunnels SET streak_days=?1 WHERE discord_id=?2 AND guild_id=?3",
            params![streak_days, ACTOR, GUILD],
        )
        .expect("seed streak");
}

#[test]
fn event_streak_setback_is_partial_grows_with_the_streak_and_stops_at_zero() {
    let (event_id, failure) = authored_failure("risky", |outcome| {
        outcome.streak_loss > 0 && outcome.curse.is_none()
    });
    let loss = failure.streak_loss;
    for streak in [10, 45, 60, 1] {
        let fixture = Fixture::new();
        fixture.seed_actor(ACTOR, 100, 50, 0);
        set_streak(&fixture, streak);
        let key = key_for_outcome(&fixture.snapshot(), &event_id, "risky", false);

        let outcome = fixture
            .service()
            .resolve_event(request(&event_id, "risky", &key))
            .expect("streak failure");

        // One extra day of setback per twenty days already banked.
        let expected_after = (streak - (loss + streak / 20)).max(0);
        let resolution = outcome.resolution.as_ref().expect("resolution");
        assert!(!resolution.succeeded);
        assert_eq!(
            fixture.snapshot().streak_days,
            expected_after,
            "streak {streak}"
        );
        assert_eq!(
            resolution.streak_loss,
            streak - expected_after,
            "streak {streak}"
        );
    }

    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 100, 50, 0);
    set_streak(&fixture, 10);
    let key = key_for_outcome(&fixture.snapshot(), &event_id, "risky", true);
    let outcome = fixture
        .service()
        .resolve_event(request(&event_id, "risky", &key))
        .expect("streak success");
    assert_eq!(
        outcome.resolution.as_ref().expect("resolution").streak_loss,
        0
    );
    assert_eq!(fixture.snapshot().streak_days, 10);
}

#[test]
fn event_curse_is_strengthened_replaces_the_old_curse_and_keeps_the_buff() {
    const BUFF: &str = r#"{"id":"power","digs_remaining":3}"#;
    for choice in ["risky", "desperate"] {
        let (event_id, failure) = authored_failure(choice, |outcome| {
            outcome.curse.is_some() && outcome.streak_loss == 0
        });
        let curse = failure.curse.expect("authored curse");
        let fixture = Fixture::new();
        fixture.seed_actor(ACTOR, 100, 50, 0);
        fixture
            .connection()
            .execute(
                "UPDATE tunnels SET temp_buffs=?1, temp_curses=?2
                     WHERE discord_id=?3 AND guild_id=?4",
                params![
                    BUFF,
                    r#"{"id":"old_hex","name":"Old Hex","digs_remaining":9,"effect":{"advance_bonus":-1}}"#,
                    ACTOR,
                    GUILD
                ],
            )
            .expect("seed buff and old curse");
        let key = key_for_outcome(&fixture.snapshot(), &event_id, choice, false);

        let outcome = fixture
            .service()
            .resolve_event(request(&event_id, choice, &key))
            .expect("curse failure");

        // The result names the authored curse; the stored one runs two digs
        // longer at one and a half times the strength.
        let resolution = outcome.resolution.as_ref().expect("resolution");
        assert_eq!(resolution.curse.as_ref(), Some(&curse), "{event_id}");
        let snapshot = fixture.snapshot();
        assert_eq!(snapshot.temp_buff_json.as_deref(), Some(BUFF), "{event_id}");
        let stored: serde_json::Value =
            serde_json::from_str(snapshot.temp_curse_json.as_deref().expect("stored curse"))
                .expect("curse JSON");
        assert_eq!(stored["id"], curse.id.as_str(), "{event_id}");
        assert_eq!(
            stored["digs_remaining"],
            curse.duration_digs + 2,
            "{event_id}"
        );
        let authored = curse.effect.as_object().expect("authored effect");
        let strengthened = stored["effect"].as_object().expect("stored effect");
        assert_eq!(
            strengthened.keys().collect::<Vec<_>>(),
            authored.keys().collect::<Vec<_>>()
        );
        for (name, value) in authored {
            let scaled = value.as_f64().expect("numeric effect") * 1.5;
            if matches!(name.as_str(), "cave_in_bonus" | "cooldown_penalty") {
                let stored = strengthened[name].as_f64().expect("fractional effect");
                assert!((stored - scaled).abs() < 1e-9, "{event_id} {name}");
            } else {
                assert_eq!(
                    strengthened[name].as_i64(),
                    Some(scaled.round_ties_even() as i64),
                    "{event_id} {name}"
                );
            }
        }
    }
}

/// The live burn for one authored splash victim at the runtime's scale.
fn live_burn(penalty_jc: i64) -> i64 {
    scale_deflationary_minigame_jc_delta(
        strengthen_dig_event_penalty(penalty_jc) as f64,
        DigRuntimeConfig::default().minigame_jc_delta_scale,
    )
}

fn authored_splash(event_id: &str) -> crate::dig_loot::CanonicalSplash {
    crate::dig_loot::canonical_event_catalog()
        .iter()
        .find(|event| event.id == event_id)
        .and_then(|event| event.splash.clone())
        .unwrap_or_else(|| panic!("{event_id} splash"))
}

#[test]
fn themed_burn_events_hit_only_the_richest_and_destroy_more_than_they_pay() {
    for (event_id, actor_balance, depth, others, victims) in [
        (
            "underworld_reclaims",
            500,
            80,
            vec![(1, 1_300), (2, 1_200), (3, 1_100), (4, 900)],
            vec![1, 2, 3],
        ),
        (
            "ember_clearinghouse",
            500,
            80,
            vec![(1, 1_300), (2, 1_200), (3, 1_100), (4, 1_000)],
            vec![1, 2, 3],
        ),
        (
            "hungering_dark",
            10_000,
            120,
            vec![(1, 1_000), (2, 1_000), (3, 1_000)],
            vec![1, 2],
        ),
    ] {
        let fixture = Fixture::new();
        fixture.seed_actor(ACTOR, actor_balance, depth, 0);
        for (offset, balance) in &others {
            fixture.seed_actor(ACTOR + offset, *balance, 10, 0);
        }
        let splash = authored_splash(event_id);
        assert_eq!(
            (splash.mode.as_str(), splash.strategy.as_str()),
            ("burn", "richest_n")
        );
        let key = key_for_outcome(&fixture.snapshot(), event_id, "risky", true);

        let outcome = fixture
            .service()
            .resolve_event(request(event_id, "risky", &key))
            .expect("themed burn");

        let burn = live_burn(splash.penalty_jc);
        let burned = outcome.splash.as_ref().expect("burn splash");
        assert_eq!(
            burned.victims,
            victims
                .iter()
                .map(|offset| (ACTOR + offset, burn))
                .collect::<Vec<_>>(),
            "{event_id}"
        );
        for (offset, balance) in &others {
            let expected = if victims.contains(offset) {
                balance - burn
            } else {
                *balance
            };
            assert_eq!(fixture.balance(ACTOR + offset), expected, "{event_id}");
        }
        let actor_gain = fixture.balance(ACTOR) - actor_balance;
        let resolution = outcome.resolution.as_ref().expect("resolution");
        assert_eq!(actor_gain, resolution.jc, "{event_id}");
        assert!(actor_gain > 0, "{event_id}");
        assert!(
            burned.total_moved > actor_gain,
            "{event_id} stays deflationary"
        );
    }
}

#[test]
fn burn_event_pays_nothing_when_no_one_can_be_burned() {
    // No other miners, or only miners under the hostile-loss floor.
    for others in [vec![], vec![(1, 3), (2, 3)]] {
        let fixture = Fixture::new();
        fixture.seed_actor(ACTOR, 500, 80, 0);
        for (offset, balance) in &others {
            fixture.seed_actor(ACTOR + offset, *balance, 10, 0);
        }
        let key = key_for_outcome(&fixture.snapshot(), "wealth_siphon", "risky", true);

        let outcome = fixture
            .service()
            .resolve_event(request("wealth_siphon", "risky", &key))
            .expect("unfunded burn");

        assert!(outcome.resolution.as_ref().expect("resolution").succeeded);
        assert_eq!(outcome.resolution.as_ref().expect("resolution").jc, 0);
        assert!(
            outcome
                .splash
                .as_ref()
                .is_none_or(|splash| splash.victims.is_empty() && splash.total_moved == 0)
        );
        assert_eq!(fixture.balance(ACTOR), 500);
        for (offset, balance) in &others {
            assert_eq!(fixture.balance(ACTOR + offset), *balance);
        }
    }
}

#[test]
fn failed_burn_event_burns_no_one() {
    let fixture = Fixture::new();
    fixture.seed_actor(ACTOR, 500, 80, 0);
    fixture.seed_actor(ACTOR + 1, 1_000, 10, 0);
    let key = key_for_outcome(&fixture.snapshot(), "wealth_siphon", "risky", false);

    let outcome = fixture
        .service()
        .resolve_event(request("wealth_siphon", "risky", &key))
        .expect("failed burn");

    let resolution = outcome.resolution.as_ref().expect("resolution");
    assert!(!resolution.succeeded);
    assert!(
        outcome
            .splash
            .as_ref()
            .is_none_or(|splash| splash.victims.is_empty())
    );
    assert_eq!(fixture.balance(ACTOR + 1), 1_000);
    assert_eq!(fixture.balance(ACTOR), 500 + resolution.jc);
}
