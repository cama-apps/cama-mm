//! Dota hero names and picture links.
//!
//! Names come from the bundled catalog in [`cama_domain::hero_catalog`]. The
//! slugs in Steam's picture links are read once from the Dotabase catalog.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use rusqlite::{Connection, OpenFlags};

use crate::dotabase_sqlite::PRODUCTION_DOTABASE_PATH;

pub use cama_domain::hero_catalog::hero_name;

const STEAM_CDN_BASE: &str =
    "https://cdn.cloudflare.steamstatic.com/apps/dota2/images/dota_react/heroes";
const STEAM_RENDER_BASE: &str =
    "https://cdn.cloudflare.steamstatic.com/apps/dota2/videos/dota_react/heroes/renders";

/// Full-size hero render for a Dotabase hero slug.
#[must_use]
pub fn hero_render_url(slug: &str) -> String {
    format!("{STEAM_RENDER_BASE}/{slug}.png")
}

#[derive(Debug)]
pub struct HeroLookup {
    dotabase_path: PathBuf,
    slugs: OnceLock<BTreeMap<i64, String>>,
}

impl HeroLookup {
    #[must_use]
    pub fn new(dotabase_path: impl AsRef<Path>) -> Self {
        Self {
            dotabase_path: dotabase_path.as_ref().to_path_buf(),
            slugs: OnceLock::new(),
        }
    }

    #[must_use]
    pub fn production() -> Self {
        Self::new(PRODUCTION_DOTABASE_PATH)
    }

    /// The hero's picture on Steam, or `None` for an unknown hero or a missing
    /// catalog.
    pub fn image_url(&self, hero_id: i64, size: HeroImageSize) -> Option<String> {
        let slug = self
            .slugs
            .get_or_init(|| load_hero_slugs(&self.dotabase_path).unwrap_or_default())
            .get(&hero_id)?;
        Some(match size {
            HeroImageSize::Full => format!("{STEAM_CDN_BASE}/{slug}.png"),
            HeroImageSize::Icon => format!("{STEAM_CDN_BASE}/icons/{slug}.png"),
            HeroImageSize::Render => hero_render_url(slug),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeroImageSize {
    Full,
    Icon,
    /// Large transparent render, about 1440 px square.
    Render,
}

#[must_use]
pub fn hero_short_name(hero_id: i64) -> String {
    if let Some(abbreviation) = hero_abbreviation(hero_id) {
        return abbreviation.to_owned();
    }
    let name = hero_name(hero_id);
    name.split_whitespace().next().unwrap_or(&name).to_owned()
}

const fn hero_abbreviation(hero_id: i64) -> Option<&'static str> {
    match hero_id {
        1 => Some("AM"),
        5 => Some("CM"),
        6 => Some("Drow"),
        7 => Some("ES"),
        11 => Some("SF"),
        12 => Some("PL"),
        17 => Some("Storm"),
        21 => Some("WR"),
        27 => Some("SS"),
        36 => Some("Necro"),
        39 => Some("QoP"),
        41 => Some("Void"),
        42 => Some("WK"),
        43 => Some("DP"),
        44 => Some("PA"),
        46 => Some("TA"),
        49 => Some("DK"),
        51 => Some("Clock"),
        53 => Some("NP"),
        54 => Some("LS"),
        55 => Some("DS"),
        60 => Some("NS"),
        62 => Some("BH"),
        68 => Some("AA"),
        71 => Some("SB"),
        72 => Some("Gyro"),
        74 => Some("Invo"),
        76 => Some("OD"),
        80 => Some("LD"),
        81 => Some("CK"),
        83 => Some("Treant"),
        84 => Some("Ogre"),
        88 => Some("Nyx"),
        90 => Some("KotL"),
        96 => Some("Centaur"),
        98 => Some("Timber"),
        99 => Some("BB"),
        101 => Some("Sky"),
        103 => Some("ET"),
        104 => Some("LC"),
        106 => Some("Ember"),
        107 => Some("Earth"),
        109 => Some("TB"),
        112 => Some("WW"),
        113 => Some("AW"),
        114 => Some("MK"),
        119 => Some("Willow"),
        120 => Some("Pango"),
        126 => Some("Void Spirit"),
        135 => Some("Dawn"),
        137 => Some("PB"),
        _ => None,
    }
}

fn load_hero_slugs(path: &Path) -> rusqlite::Result<BTreeMap<i64, String>> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let mut statement = connection.prepare("SELECT id, COALESCE(name, '') FROM heroes")?;
    let heroes = statement.query_map([], |row| {
        let name = row.get::<_, String>(1)?;
        let slug = name.strip_prefix("npc_dota_hero_").unwrap_or(&name).trim();
        Ok((row.get(0)?, slug.to_owned()))
    })?;
    heroes
        .filter(|hero| !matches!(hero, Ok((_, slug)) if slug.is_empty()))
        .collect()
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use tempfile::NamedTempFile;

    use super::*;

    fn fixture() -> NamedTempFile {
        let file = NamedTempFile::new().expect("create hero fixture");
        let connection = Connection::open(file.path()).expect("open hero fixture");
        connection
            .execute_batch(
                "CREATE TABLE heroes (id INTEGER PRIMARY KEY, name TEXT);
                 INSERT INTO heroes VALUES (1, 'npc_dota_hero_antimage'), (2, NULL);",
            )
            .expect("populate hero fixture");
        file
    }

    #[test]
    fn test_get_hero_name_known_hero() {
        assert_eq!(hero_name(1), "Anti-Mage");
        assert_eq!(hero_name(2), "Axe");
        assert_eq!(hero_name(14), "Pudge");
        assert_eq!(hero_name(44), "Phantom Assassin");
    }

    #[test]
    fn test_get_hero_name_unknown_hero() {
        assert_eq!(hero_name(9_999), "Hero 9999");
    }

    #[test]
    fn test_get_hero_short_name_abbreviations() {
        assert_eq!(hero_short_name(1), "AM");
        assert_eq!(hero_short_name(5), "CM");
        assert_eq!(hero_short_name(44), "PA");
        assert_eq!(hero_short_name(46), "TA");
    }

    #[test]
    fn test_get_hero_short_name_first_word() {
        assert_eq!(hero_short_name(3), "Bane");
        assert_eq!(hero_short_name(2), "Axe");
    }

    #[test]
    fn picture_links_use_the_catalog_slug() {
        let file = fixture();
        let lookup = HeroLookup::new(file.path());
        assert_eq!(
            lookup.image_url(1, HeroImageSize::Full).as_deref(),
            Some(
                "https://cdn.cloudflare.steamstatic.com/apps/dota2/images/\
                 dota_react/heroes/antimage.png"
            )
        );
        assert_eq!(
            lookup.image_url(1, HeroImageSize::Icon).as_deref(),
            Some(
                "https://cdn.cloudflare.steamstatic.com/apps/dota2/images/\
                 dota_react/heroes/icons/antimage.png"
            )
        );
        assert_eq!(lookup.image_url(2, HeroImageSize::Full), None);
        assert_eq!(lookup.image_url(3, HeroImageSize::Full), None);
    }

    #[test]
    fn render_url_uses_videos_renders_path() {
        let file = fixture();
        let lookup = HeroLookup::new(file.path());
        assert_eq!(
            lookup.image_url(1, HeroImageSize::Render).as_deref(),
            Some(
                "https://cdn.cloudflare.steamstatic.com/apps/dota2/videos/dota_react/heroes/renders/antimage.png"
            )
        );
    }

    #[test]
    fn reading_the_slugs_releases_the_catalog() {
        let file = fixture();
        let lookup = HeroLookup::new(file.path());
        assert!(lookup.image_url(1, HeroImageSize::Full).is_some());

        let mut connection = Connection::open(file.path()).expect("reopen detached fixture");
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Exclusive)
            .expect("the slug reader released its connection");
        transaction
            .rollback()
            .expect("release exclusive fixture lock");
    }
}
