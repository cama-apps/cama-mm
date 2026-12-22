use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, MAIN_DB};
use tempfile::NamedTempFile;

static MIGRATED_DATABASE_TEMPLATE: OnceLock<NamedTempFile> = OnceLock::new();
static NEXT_FAST_DATABASE_ID: AtomicU64 = AtomicU64::new(1);

fn migrated_database_template() -> &'static NamedTempFile {
    MIGRATED_DATABASE_TEMPLATE.get_or_init(|| {
        let database = NamedTempFile::new().expect("temporary migrated database template");
        crate::schema_manager::initialize_or_migrate(database.path())
            .expect("initialize migrated database template");
        database
    })
}

pub(crate) fn copy_migrated_database(path: &Path) -> std::io::Result<()> {
    std::fs::copy(migrated_database_template().path(), path).map(|_| ())
}

/// Install the canonical fund and its ledger triggers in a partial-schema fixture.
pub(crate) fn install_nonprofit_schema(connection: &Connection) {
    let template =
        Connection::open(migrated_database_template().path()).expect("open canonical template");
    for name in [
        "nonprofit_fund",
        "trg_economy_ledger_nonprofit_insert",
        "trg_economy_ledger_nonprofit_update",
    ] {
        let ddl: String = template
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE name=?1",
                [name],
                |row| row.get(0),
            )
            .expect("canonical reserve schema");
        connection
            .execute_batch(&ddl)
            .expect("install reserve schema");
    }
}

/// An isolated shared-memory database restored from a file-backed template.
///
/// The keeper allows repositories to open their usual independent connections
/// while avoiding durable I/O in tests that do not exercise crash semantics.
pub(crate) struct FastTestDatabase {
    path: PathBuf,
    _keeper: Connection,
}

impl FastTestDatabase {
    pub(crate) fn from_template(template: &Path) -> Self {
        let id = NEXT_FAST_DATABASE_ID.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(format!(
            "file:cama-db-test-{}-{id}?mode=memory&cache=shared",
            std::process::id()
        ));
        let mut keeper = Connection::open(&path).expect("open shared-memory test database");
        keeper
            .restore(MAIN_DB, template, None::<fn(rusqlite::backup::Progress)>)
            .expect("restore shared-memory test database");
        Self {
            path,
            _keeper: keeper,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

pub(crate) fn fast_migrated_database() -> FastTestDatabase {
    FastTestDatabase::from_template(migrated_database_template().path())
}

/// Open a test database for seeding or reading, with the runtime's
/// foreign-key policy.
pub(crate) fn open_test_database(path: &Path) -> Connection {
    let connection = Connection::open(path).expect("open test database");
    connection
        .pragma_update(None, "foreign_keys", false)
        .expect("match the runtime's foreign-key policy");
    connection
}
