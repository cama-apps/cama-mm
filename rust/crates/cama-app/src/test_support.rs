use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use rusqlite::backup::Backup;
use rusqlite::{Connection, MAIN_DB};
use tempfile::NamedTempFile;

static MIGRATED_DATABASE_TEMPLATE: OnceLock<NamedTempFile> = OnceLock::new();
static MIGRATED_MEMORY_TEMPLATE: OnceLock<Mutex<Connection>> = OnceLock::new();
static NEXT_FAST_DATABASE_ID: AtomicU64 = AtomicU64::new(1);

fn migrated_database_template() -> &'static NamedTempFile {
    MIGRATED_DATABASE_TEMPLATE.get_or_init(|| {
        let database = NamedTempFile::new().expect("temporary migrated database template");
        cama_db::schema_manager::initialize_or_migrate(database.path())
            .expect("initialize migrated database template");
        database
    })
}

fn migrated_memory_template() -> &'static Mutex<Connection> {
    MIGRATED_MEMORY_TEMPLATE.get_or_init(|| {
        let mut memory = Connection::open_in_memory().expect("open in-memory template");
        memory
            .restore(
                MAIN_DB,
                migrated_database_template().path(),
                None::<fn(rusqlite::backup::Progress)>,
            )
            .expect("restore canonical template into memory");
        Mutex::new(memory)
    })
}

pub(crate) fn copy_migrated_database(path: &Path) -> std::io::Result<()> {
    std::fs::copy(migrated_database_template().path(), path).map(|_| ())
}

/// An isolated shared-memory database restored from the migrated template.
///
/// The keeper lets application services open independent connections while
/// routine tests avoid durable journal and database writes.
pub(crate) struct FastTestDatabase {
    path: PathBuf,
    // Drop pooled idle connections before the keeper destroys the in-memory DB.
    _reuse: cama_db::RuntimeConnectionReuse,
    _keeper: Mutex<Connection>,
}

impl FastTestDatabase {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

pub(crate) fn fast_migrated_database() -> FastTestDatabase {
    let id = NEXT_FAST_DATABASE_ID.fetch_add(1, Ordering::Relaxed);
    let path = PathBuf::from(format!(
        "file:cama-app-test-{}-{id}?mode=memory&cache=shared",
        std::process::id()
    ));
    let mut keeper = Connection::open(&path).expect("open shared-memory test database");
    let reuse = cama_db::RuntimeConnectionReuse::enable(&path);
    {
        let source = migrated_memory_template()
            .lock()
            .expect("canonical template lock");
        let backup = Backup::new(&source, &mut keeper).expect("start in-memory backup");
        backup
            .step(-1)
            .expect("copy canonical template into shared-memory DB");
    }
    FastTestDatabase {
        path,
        _reuse: reuse,
        _keeper: Mutex::new(keeper),
    }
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
