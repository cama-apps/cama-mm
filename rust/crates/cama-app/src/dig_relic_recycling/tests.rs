use std::cell::{Cell, RefCell};

use thiserror::Error;

use super::*;
use crate::dig_prestige4_content;

const ACTOR: i64 = 501;
const GUILD: i64 = 9;

#[derive(Clone, Debug, Error, Eq, PartialEq)]
#[error("{0}")]
struct FakePortError(String);

#[derive(Debug)]
struct FakePort {
    rows: RefCell<Vec<OwnedRelicRow>>,
    fail_atomic: Cell<bool>,
    next_row_id: Cell<i64>,
}

impl Default for FakePort {
    fn default() -> Self {
        Self {
            rows: RefCell::new(Vec::new()),
            fail_atomic: Cell::new(false),
            next_row_id: Cell::new(1),
        }
    }
}

struct FirstRelic;

impl RelicEntropy for FirstRelic {
    fn choose_index(&mut self, _length: usize) -> usize {
        0
    }
}

/// Entropy for the live Dig artifact-roll stage.
struct StageEntropy(std::collections::VecDeque<f64>);

impl dig_prestige4_content::Prestige4Entropy for StageEntropy {
    fn unit(&mut self) -> f64 {
        self.0.pop_front().unwrap_or(1.0)
    }

    fn choose_index(&mut self, _upper_bound: usize) -> usize {
        0
    }
}

fn live_artifact_roll(
    depth: i64,
    owned: &BTreeSet<String>,
    units: impl IntoIterator<Item = f64>,
) -> Option<dig_prestige4_content::ArtifactStagePlan> {
    dig_prestige4_content::roll_artifact_stage(
        dig_prestige4_content::ArtifactRollPlan {
            depth,
            rate_modifier: 1.0,
            skip_artifact: false,
        },
        owned,
        &mut StageEntropy(units.into_iter().collect()),
    )
}

impl FakePort {
    fn add(&self, artifact_id: &str) -> i64 {
        self.add_with_state(artifact_id, true, false)
    }

    fn add_with_state(&self, artifact_id: &str, is_relic: bool, equipped: bool) -> i64 {
        let row_id = self.next_row_id.get();
        self.next_row_id.set(row_id + 1);
        self.rows.borrow_mut().push(OwnedRelicRow {
            row_id,
            artifact_id: artifact_id.to_owned(),
            is_relic,
            equipped,
        });
        row_id
    }

    fn artifact_ids(&self) -> Vec<String> {
        self.rows
            .borrow()
            .iter()
            .map(|row| row.artifact_id.clone())
            .collect()
    }
}

impl RelicRecyclePort for FakePort {
    type Error = FakePortError;

    fn owned_relic_rows(
        &self,
        _discord_id: i64,
        _guild_id: i64,
    ) -> Result<Vec<OwnedRelicRow>, Self::Error> {
        Ok(self.rows.borrow().clone())
    }

    fn atomic_recycle(
        &self,
        _discord_id: i64,
        _guild_id: i64,
        selected_row_ids: &[i64],
        output_artifact_id: &str,
        _found_at: i64,
    ) -> Result<i64, Self::Error> {
        if self.fail_atomic.get() {
            return Err(FakePortError(
                "Expected exactly three eligible relic rows.".to_owned(),
            ));
        }
        let selected = selected_row_ids.iter().copied().collect::<BTreeSet<_>>();
        let eligible_count = self
            .rows
            .borrow()
            .iter()
            .filter(|row| selected.contains(&row.row_id) && row.is_relic && !row.equipped)
            .count();
        if selected.len() != 3 || eligible_count != 3 {
            return Err(FakePortError(
                "Expected exactly three eligible relic rows.".to_owned(),
            ));
        }
        self.rows
            .borrow_mut()
            .retain(|row| !selected.contains(&row.row_id));
        Ok(self.add(output_artifact_id))
    }
}

fn common_rows(port: &FakePort) -> Vec<i64> {
    ["crystal_compass", "obsidian_shield", "mycelium_link"]
        .into_iter()
        .map(|artifact_id| port.add(artifact_id))
        .collect()
}

#[test]
fn test_ordinary_relic_excludes_progression_and_boss_exclusives() {
    let catalog = artifact_catalog();
    let by_id = |artifact_id: &str| {
        catalog
            .iter()
            .find(|artifact| artifact.id == artifact_id)
            .copied()
            .expect("catalog artifact")
    };
    assert!(is_ordinary_relic(by_id("crystal_compass")));
    assert!(!is_ordinary_relic(by_id("first_light")));
    assert!(!is_ordinary_relic(by_id("weeping_fang")));
    assert!(!is_ordinary_relic(by_id("aegis_fragment")));
}

#[test]
fn test_recycle_three_common_relics_into_random_uncommon() {
    let port = FakePort::default();
    let rows = common_rows(&port);
    let service = DigRelicRecyclingService::new(port);
    let result = service.recycle_relics(ACTOR, GUILD, &rows, 123, &mut FirstRelic);
    assert!(result.success);
    assert_eq!(result.source_rarity, Some(Rarity::Common));
    assert_eq!(result.output_rarity, Some(Rarity::Uncommon));
    assert_eq!(result.relic_id, Some("mole_claws"));
    assert_eq!(service.port.artifact_ids(), ["mole_claws"]);
}

#[test]
fn test_recycle_allows_duplicate_random_output() {
    let port = FakePort::default();
    port.add("mole_claws");
    let rows = common_rows(&port);
    let service = DigRelicRecyclingService::new(port);
    let result = service.recycle_relics(ACTOR, GUILD, &rows, 123, &mut FirstRelic);
    assert!(result.success);
    assert_eq!(
        service
            .port
            .artifact_ids()
            .iter()
            .filter(|artifact_id| artifact_id.as_str() == "mole_claws")
            .count(),
        2
    );
}

#[test]
fn test_recycle_rejects_invalid_sets_artifact_ids0_exactly_three() {
    let port = FakePort::default();
    let rows = [port.add("crystal_compass"), port.add("obsidian_shield")];
    let service = DigRelicRecyclingService::new(port);
    let result = service.recycle_relics(ACTOR, GUILD, &rows, 123, &mut FirstRelic);
    assert!(!result.success);
    assert!(
        result
            .error
            .unwrap()
            .to_ascii_lowercase()
            .contains("exactly three")
    );
    assert_eq!(service.port.artifact_ids().len(), 2);
}

#[test]
fn test_recycle_rejects_invalid_sets_artifact_ids1_same_rarity() {
    let port = FakePort::default();
    let rows = [
        port.add("crystal_compass"),
        port.add("obsidian_shield"),
        port.add("mole_claws"),
    ];
    let service = DigRelicRecyclingService::new(port);
    let result = service.recycle_relics(ACTOR, GUILD, &rows, 123, &mut FirstRelic);
    assert!(!result.success);
    assert!(
        result
            .error
            .unwrap()
            .to_ascii_lowercase()
            .contains("same rarity")
    );
    assert_eq!(service.port.artifact_ids().len(), 3);
}

#[test]
fn test_recycle_rejects_invalid_sets_artifact_ids2_legendary() {
    let port = FakePort::default();
    let rows = [
        port.add("hollow_eye"),
        port.add("prism_heart"),
        port.add("bloodstone"),
    ];
    let service = DigRelicRecyclingService::new(port);
    let result = service.recycle_relics(ACTOR, GUILD, &rows, 123, &mut FirstRelic);
    assert!(!result.success);
    assert!(result.error.unwrap().contains("Legendary"));
    assert_eq!(service.port.artifact_ids().len(), 3);
}

#[test]
fn test_recycle_rejects_invalid_sets_artifact_ids3_progression() {
    let port = FakePort::default();
    let rows = [
        port.add("first_light"),
        port.add("berserkers_mark"),
        port.add("gamblers_edge"),
    ];
    let service = DigRelicRecyclingService::new(port);
    let result = service.recycle_relics(ACTOR, GUILD, &rows, 123, &mut FirstRelic);
    assert!(!result.success);
    assert!(
        result
            .error
            .unwrap()
            .to_ascii_lowercase()
            .contains("progression")
    );
    assert_eq!(service.port.artifact_ids().len(), 3);
}

#[test]
fn test_recycle_rejects_equipped_input_without_consuming_anything() {
    let port = FakePort::default();
    let rows = [
        port.add_with_state("crystal_compass", true, true),
        port.add("obsidian_shield"),
        port.add("mycelium_link"),
    ];
    let service = DigRelicRecyclingService::new(port);
    let result = service.recycle_relics(ACTOR, GUILD, &rows, 123, &mut FirstRelic);
    assert!(!result.success);
    assert!(
        result
            .error
            .unwrap()
            .to_ascii_lowercase()
            .contains("unequipped")
    );
    assert_eq!(service.port.artifact_ids().len(), 3);
}

#[test]
fn raw_find_excludes_owned_relics_and_returns_none_when_rarity_pool_is_exhausted() {
    let owned = artifact_catalog()
        .into_iter()
        .filter(|artifact| is_ordinary_relic(*artifact) && artifact.rarity == Rarity::Common)
        .map(|artifact| artifact.id.to_owned())
        .collect::<BTreeSet<_>>();
    assert_eq!(live_artifact_roll(10, &owned, [0.0, 0.1]), None);
}

#[test]
fn stale_between_policy_read_and_atomic_commit_is_reported_without_fake_consumption() {
    let port = FakePort::default();
    let rows = common_rows(&port);
    port.fail_atomic.set(true);
    let service = DigRelicRecyclingService::new(port);
    let result = service.recycle_relics(ACTOR, GUILD, &rows, 123, &mut FirstRelic);
    assert!(!result.success);
    assert!(result.error.unwrap().contains("eligible relic rows"));
    assert_eq!(service.port.artifact_ids().len(), 3);
}
