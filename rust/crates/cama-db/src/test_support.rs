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
        crate::schema_manager::initialize_or_migrate(database.path())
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

/// Install the canonical fund and its ledger triggers in a partial-schema fixture.
pub(crate) fn install_nonprofit_schema(connection: &Connection) {
    let template = migrated_memory_template()
        .lock()
        .expect("canonical template lock");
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

/// An isolated shared-memory database restored from a file-backed or RAM template.
///
/// The keeper allows repositories to open their usual independent connections
/// while avoiding durable I/O in tests that do not exercise crash semantics.
pub(crate) struct FastTestDatabase {
    path: PathBuf,
    // Drop pooled idle connections before the keeper destroys the in-memory DB.
    _reuse: crate::RuntimeConnectionReuse,
    _keeper: Mutex<Connection>,
}

impl FastTestDatabase {
    fn open_shared() -> (PathBuf, crate::RuntimeConnectionReuse, Connection) {
        let id = NEXT_FAST_DATABASE_ID.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(format!(
            "file:cama-db-test-{}-{id}?mode=memory&cache=shared",
            std::process::id()
        ));
        let keeper = Connection::open(&path).expect("open shared-memory test database");
        let reuse = crate::RuntimeConnectionReuse::enable(&path);
        (path, reuse, keeper)
    }

    pub(crate) fn empty() -> Self {
        let (path, reuse, keeper) = Self::open_shared();
        Self {
            path,
            _reuse: reuse,
            _keeper: Mutex::new(keeper),
        }
    }

    pub(crate) fn from_template(template: &Path) -> Self {
        let (path, reuse, mut keeper) = Self::open_shared();
        keeper
            .restore(MAIN_DB, template, None::<fn(rusqlite::backup::Progress)>)
            .expect("restore shared-memory test database");
        Self {
            path,
            _reuse: reuse,
            _keeper: Mutex::new(keeper),
        }
    }

    pub(crate) fn from_sql(ddl: &str) -> Self {
        let (path, reuse, mut keeper) = Self::open_shared();
        let tx = keeper.transaction().expect("begin test schema transaction");
        tx.execute_batch(ddl).expect("install test schema");
        tx.commit().expect("commit test schema transaction");
        Self {
            path,
            _reuse: reuse,
            _keeper: Mutex::new(keeper),
        }
    }

    pub(crate) fn from_memory_template(template: &Mutex<Connection>) -> Self {
        let (path, reuse, mut keeper) = Self::open_shared();
        {
            let source = template.lock().expect("custom template lock");
            let backup = Backup::new(&source, &mut keeper).expect("start custom in-memory backup");
            backup
                .step(-1)
                .expect("copy custom template into shared-memory DB");
        }
        Self {
            path,
            _reuse: reuse,
            _keeper: Mutex::new(keeper),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

pub(crate) fn memory_template_from_sql(ddl: &str) -> Mutex<Connection> {
    let mut connection = Connection::open_in_memory().expect("open in-memory custom template");
    let tx = connection.transaction().expect("begin custom template tx");
    tx.execute_batch(ddl)
        .expect("install custom template schema");
    tx.commit().expect("commit custom template tx");
    Mutex::new(connection)
}

pub(crate) fn fast_migrated_database() -> FastTestDatabase {
    let (path, reuse, mut keeper) = FastTestDatabase::open_shared();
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
