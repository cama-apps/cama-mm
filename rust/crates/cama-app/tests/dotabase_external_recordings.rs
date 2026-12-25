//! Offline replay of the read-only Dotabase contract.
//!
//! The checked-in SQL is intentionally a small, sanitized catalog. It keeps
//! production table/column/relationship shapes while avoiding a copy of the
//! large upstream asset. The live_network_used flag is false, so this
//! evidence does not close the external-service readiness gate.

use std::path::PathBuf;

use cama_app::dota_info::DotaInfoSource;
use cama_app::dotabase_sqlite::DotabaseSqliteSource;
use cama_app::hero_lookup::{HeroImageSize, HeroLookup};
use cama_app::trivia_data::{TriviaDataRegistry, TriviaDataSource};
use rusqlite::Connection;
use tempfile::TempDir;

const CATALOG_SQL: &str = include_str!("fixtures/dotabase/sanitized_catalog.sql");

fn materialize_catalog() -> (TempDir, PathBuf) {
    let directory = tempfile::tempdir().expect("create Dotabase replay directory");
    let path = directory.path().join("dotabase.db");
    let connection = Connection::open(&path).expect("create Dotabase replay database");
    connection
        .execute_batch(CATALOG_SQL)
        .expect("materialize sanitized Dotabase catalog");
    drop(connection);
    (directory, path)
}

#[test]
fn dotabase_8_without_facets_preserves_hero_and_trivia_readers() {
    let (_directory, path) = materialize_catalog();
    Connection::open(&path)
        .unwrap()
        .execute("DROP TABLE facets", [])
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let source = DotabaseSqliteSource::new(&path);
    let hero = source.hero_by_name("Anti-Mage").unwrap().unwrap();
    assert!(hero.facets.is_empty());
    assert!(!hero.abilities.is_empty());
    assert!(!hero.talents.is_empty());
    let registry = TriviaDataRegistry::new(source.clone());
    assert!(registry.load_facets().unwrap().is_empty());
    let catalog = registry.question_catalog().unwrap();
    assert!(!catalog.heroes.is_empty());
    assert!(!catalog.abilities.is_empty());
    assert!(!catalog.items.is_empty());
    assert!(!catalog.voicelines.is_empty());
    let embed = cama_app::dota_info::DotaInfoService::new(source)
        .hero("Anti-Mage")
        .unwrap()
        .unwrap();
    assert!(!embed.fields.iter().any(|field| field.name == "Facets"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn malformed_facets_still_fail_instead_of_being_treated_as_dotabase_8() {
    let (_directory, path) = materialize_catalog();
    Connection::open(&path)
        .unwrap()
        .execute("ALTER TABLE facets DROP COLUMN description", [])
        .unwrap();
    let source = DotabaseSqliteSource::new(&path);
    assert!(source.facets().is_err());
    assert!(source.hero_by_name("Anti-Mage").is_err());
}

#[test]
fn dotabase_success_recording_replays_through_public_adapters() {
    let (_directory, path) = materialize_catalog();
    let original = std::fs::read(&path).expect("read replay database before adapter calls");
    let source = DotabaseSqliteSource::new(&path);

    let registry = TriviaDataRegistry::new(source.clone());
    let heroes = registry.load_heroes().expect("recorded heroes");
    assert_eq!(heroes.len(), 2);
    assert_eq!(heroes[0].localized_name, "Anti-Mage");
    assert_eq!(heroes[0].damage_min_at_level_one, Some(53));

    let abilities = registry.load_abilities().expect("recorded abilities");
    assert_eq!(abilities.len(), 2);
    let blink = abilities
        .iter()
        .find(|ability| ability.localized_name == "Blink")
        .expect("Blink ability");
    assert_eq!(blink.hero_name.as_deref(), Some("Anti-Mage"));
    assert_eq!(
        blink.icon_url.as_deref(),
        Some(
            "https://cdn.cloudflare.steamstatic.com/apps/dota2/images/dota_react/abilities/antimage_blink.png",
        )
    );
    assert_eq!(registry.load_items().expect("recorded items").len(), 2);
    assert_eq!(
        registry
            .load_voicelines()
            .expect("recorded voicelines")
            .len(),
        2
    );
    assert_eq!(registry.load_facets().expect("recorded facets").len(), 3);

    assert_eq!(source.all_heroes().expect("hero choices").len(), 2);
    assert_eq!(source.all_abilities().expect("ability choices").len(), 2);
    let anti_mage = source
        .hero_by_name("am")
        .expect("hero alias lookup")
        .expect("Anti-Mage alias");
    assert_eq!(anti_mage.localized_name, "Anti-Mage");
    assert_eq!(anti_mage.abilities, ["Blink"]);
    assert_eq!(anti_mage.talents, ["Hidden Talent"]);
    let pudge = source
        .hero_by_name("Pudge")
        .expect("hero lookup")
        .expect("Pudge");
    assert_eq!(pudge.talents.len(), 8);
    assert_eq!(pudge.facets.len(), 2);
    let meat_hook = source
        .ability_by_name("meat hook")
        .expect("ability lookup")
        .expect("Meat Hook");
    assert_eq!(meat_hook.localized_name, "Meat Hook");
    assert_eq!(meat_hook.damage_type.as_deref(), Some("Pure"));

    let lookup = HeroLookup::new(&path);
    assert_eq!(
        lookup.image_url(1, HeroImageSize::Full).as_deref(),
        Some(
            "https://cdn.cloudflare.steamstatic.com/apps/dota2/images/dota_react/heroes/antimage.png",
        )
    );
    assert_eq!(
        std::fs::read(&path).expect("read replay database after adapter calls"),
        original,
        "read-only Dotabase adapters must not mutate the fixture",
    );
}

#[test]
fn dotabase_schema_mismatch_recording_fails_at_first_required_query() {
    let directory = tempfile::tempdir().expect("create schema-mismatch directory");
    let path = directory.path().join("incomplete-dotabase.db");
    let connection = Connection::open(&path).expect("create incomplete catalog");
    connection
        .execute_batch(
            "PRAGMA user_version = 70000;
             CREATE TABLE heroes (id INTEGER PRIMARY KEY, localized_name TEXT);",
        )
        .expect("materialize incomplete schema");
    drop(connection);

    let source = DotabaseSqliteSource::new(&path);
    let error = source
        .heroes()
        .expect_err("incomplete schema must fail closed");
    assert!(error.to_string().contains("no such column"));
    assert!(path.exists(), "schema mismatch must not delete the asset");
}
