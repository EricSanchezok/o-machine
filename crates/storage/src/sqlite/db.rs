// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-Writer / Multiple-Reader (SWMR) SQLite WAL runtime built on:
//! - `tokio-rusqlite` (`0.10`) for a dedicated OS writer thread executing `BEGIN IMMEDIATE`
//!   transactions (eliminating write-lock `SQLITE_BUSY` upgrade failures)
//! - `deadpool-sqlite` (`0.15`) for a concurrent `PRAGMA query_only = ON` WAL reader pool
//! - `rusqlite_migration` (`2.9`) for transactional `PRAGMA user_version` schema migrations
//! - `rusqlite` (`0.43`, `bundled`, `functions`, `backup`) with a custom Unicode case-insensitive
//!   substring scalar function (`om_contains_ci`) and online hot backup (`backup_to`).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use deadpool_sqlite::{Config as PoolConfig, Hook, HookError, Pool, Runtime};
use kernel::{Clock, KernelError, Result, StoreErrorKind, SystemClock};
use rusqlite::backup::Backup;
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use tokio_rusqlite::Connection as AsyncWriterConnection;

use crate::sqlite::migrations::{
    MigrationOutcome, TARGET_SCHEMA_VERSION, apply_migrations_with_safety,
};

/// Default maximum concurrent WAL read connections in the `deadpool-sqlite` reader pool.
pub const DEFAULT_READ_POOL_SIZE: usize = 4;
const DEFAULT_BUSY_TIMEOUT_MS: u32 = 5_000;
const WRITER_CACHE_KB: i64 = -16_000; // 16 MiB
const READER_CACHE_KB: i64 = -8_000; // 8 MiB
const JOURNAL_SIZE_LIMIT_BYTES: i64 = 64 * 1024 * 1024; // 64 MiB WAL ceiling
const BACKUP_PAGES_PER_STEP: i32 = 100;
const BACKUP_STEP_PAUSE: Duration = Duration::from_millis(5);

/// SQLite WAL durability mode controlling `PRAGMA synchronous`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SqliteSyncMode {
    /// `PRAGMA synchronous = NORMAL` — crash-safe in WAL mode with high write throughput (default).
    #[default]
    Normal,
    /// `PRAGMA synchronous = FULL` — fsyncs every WAL commit for maximum power-loss durability.
    Full,
}

impl SqliteSyncMode {
    const fn pragma_value(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Full => "FULL",
        }
    }
}

/// Configuration parameters for opening a [`SqliteDb`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteConfig {
    /// Target SQLite database file path (e.g. `<data-dir>/data/o-machine.db`).
    pub db_path: PathBuf,
    /// Optional directory where consistent pre-migration hot backups are written before upgrading
    /// an existing database (`PRAGMA user_version` `from -> to`).
    pub backup_dir: Option<PathBuf>,
    /// WAL durability mode (`Normal` default or `Full`).
    pub sync_mode: SqliteSyncMode,
    /// Maximum concurrent read connections in the WAL reader pool (`1..=64`, default `4`).
    pub read_pool_size: usize,
}

impl SqliteConfig {
    /// Creates a [`SqliteConfig`] at `db_path` with recommended WAL defaults.
    #[must_use]
    pub fn new(db_path: impl Into<PathBuf>) -> Self {
        Self {
            db_path: db_path.into(),
            backup_dir: None,
            sync_mode: SqliteSyncMode::Normal,
            read_pool_size: DEFAULT_READ_POOL_SIZE,
        }
    }
}

/// Shared, cheaply cloneable SWMR handle over one dedicated SQLite writer thread and a
/// `deadpool-sqlite` concurrent WAL reader pool.
#[derive(Clone)]
pub struct SqliteDb {
    db_path: PathBuf,
    writer: AsyncWriterConnection,
    readers: Pool,
    migration_outcome: MigrationOutcome,
}

impl std::fmt::Debug for SqliteDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteDb")
            .field("db_path", &self.db_path)
            .field("migration_outcome", &self.migration_outcome)
            .finish_non_exhaustive()
    }
}

impl SqliteDb {
    /// Opens or creates the SQLite database at `config.db_path`, enforces `0600` file permissions
    /// on Unix, enables WAL mode, guards against schema downgrade, creates a consistent hot backup
    /// into `config.backup_dir` before upgrading an existing database, applies pending schema
    /// migrations, and builds the concurrent `query_only` reader pool.
    pub async fn open(config: SqliteConfig) -> Result<Self> {
        let clock = SystemClock::new();
        Self::open_with_clock(config, &clock).await
    }

    /// Deterministic variant of [`SqliteDb::open`] accepting an explicit [`Clock`] for
    /// pre-migration backup timestamps.
    pub async fn open_with_clock(config: SqliteConfig, clock: &dyn Clock) -> Result<Self> {
        if config.read_pool_size == 0 || config.read_pool_size > 64 {
            return Err(KernelError::InvalidArgument(format!(
                "sqlite read_pool_size must be in 1..=64 (got {})",
                config.read_pool_size
            )));
        }

        if let Some(parent) = config.db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_0700(parent)?;
        }

        let writer = AsyncWriterConnection::open(&config.db_path)
            .await
            .map_err(|err| {
                KernelError::store(
                    StoreErrorKind::Internal,
                    format!("open sqlite writer '{}': {err}", config.db_path.display()),
                )
            })?;

        let sync_mode = config.sync_mode;
        let backup_dir = config.backup_dir.clone();
        let now_ms = clock.now_ms();
        let migration_outcome = writer
            .call(
                move |conn| -> std::result::Result<MigrationOutcome, KernelError> {
                    configure_writer_connection(conn, sync_mode)?;
                    apply_migrations_with_safety(conn, backup_dir.as_deref(), now_ms)
                },
            )
            .await
            .map_err(map_tokio_rusqlite_err)?;

        enforce_db_files_0600(&config.db_path);

        let readers = PoolConfig::new(config.db_path.clone())
            .builder(Runtime::Tokio1)
            .map_err(|err| {
                KernelError::store(
                    StoreErrorKind::Internal,
                    format!("configure sqlite reader pool: {err}"),
                )
            })?
            .max_size(config.read_pool_size)
            .post_create(Hook::async_fn(|conn, _| {
                Box::pin(async move {
                    conn.interact(|c| configure_reader_connection(c))
                        .await
                        .map_err(|err| HookError::message(format!("reader hook interact: {err}")))?
                        .map_err(|err| HookError::message(format!("reader pragma setup: {err}")))
                })
            }))
            .build()
            .map_err(|err| {
                KernelError::store(
                    StoreErrorKind::Internal,
                    format!("build sqlite reader pool: {err}"),
                )
            })?;

        Ok(Self {
            db_path: config.db_path,
            writer,
            readers,
            migration_outcome,
        })
    }

    /// Path to the backing SQLite database file.
    #[inline]
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Startup migration check/execution summary recorded when this database was opened.
    #[inline]
    #[must_use]
    pub const fn migration_outcome(&self) -> &MigrationOutcome {
        &self.migration_outcome
    }

    /// Executes `f` inside an exclusive `BEGIN IMMEDIATE` transaction on the dedicated writer
    /// thread and commits atomically on `Ok`.
    pub async fn write_tx<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&Transaction<'_>) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        self.writer
            .call(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        KernelError::store(
                            StoreErrorKind::Internal,
                            format!("begin immediate transaction: {err}"),
                        )
                    })?;
                let out = f(&tx)?;
                tx.commit().map_err(|err| {
                    KernelError::store(
                        StoreErrorKind::Internal,
                        format!("commit transaction: {err}"),
                    )
                })?;
                Ok(out)
            })
            .await
            .map_err(map_tokio_rusqlite_err)
    }

    /// Executes a closure directly on the dedicated writer connection without an automatic
    /// transaction wrapper (used when post-commit filesystem cleanup must remain serialized with
    /// subsequent writers, e.g. `SqliteFsBlobStore::sweep_expired`).
    pub(crate) async fn write_conn<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Connection) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        self.writer.call(f).await.map_err(map_tokio_rusqlite_err)
    }

    /// Executes a read-only query concurrently on a pooled WAL reader connection.
    pub async fn read<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&Connection) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let conn = self.readers.get().await.map_err(|err| {
            KernelError::store(
                StoreErrorKind::Unavailable,
                format!("acquire sqlite reader connection: {err}"),
            )
        })?;
        conn.interact(move |c| f(c)).await.map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("sqlite reader interact failed: {err}"),
            )
        })?
    }

    /// Runs `PRAGMA wal_checkpoint(TRUNCATE)` on the dedicated writer connection and verifies
    /// whether any active reader prevented full truncation.
    pub async fn checkpoint_truncate(&self) -> Result<()> {
        let db_path = self.db_path.clone();
        self.writer
            .call(move |conn| {
                let (busy, log_frames, checkpointed): (i64, i64, i64) = conn
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })
                    .map_err(|err| {
                        KernelError::store(
                            StoreErrorKind::Internal,
                            format!("sqlite wal_checkpoint(TRUNCATE): {err}"),
                        )
                    })?;
                if busy != 0 {
                    tracing::warn!(
                        db = %db_path.display(),
                        busy,
                        log_frames,
                        checkpointed,
                        "sqlite wal_checkpoint(TRUNCATE) did not fully truncate WAL due to busy reader"
                    );
                }
                enforce_db_files_0600(&db_path);
                Ok(())
            })
            .await
            .map_err(map_tokio_rusqlite_err)
    }

    /// Closes the WAL reader pool so no idle pooled reader can pin `-wal`, then runs a final
    /// `PRAGMA wal_checkpoint(TRUNCATE)` during graceful storage shutdown.
    pub async fn shutdown_checkpoint_truncate(&self) -> Result<()> {
        self.readers.close();
        self.checkpoint_truncate().await
    }

    /// Creates a consistent online hot backup of this database at `dest_path` via SQLite's
    /// native Backup API (`rusqlite::backup::Backup`) without halting concurrent readers.
    pub async fn backup_to(&self, dest_path: impl Into<PathBuf>) -> Result<()> {
        let dest = dest_path.into();
        self.read(move |src| backup_connection_sync(src, &dest))
            .await
    }
}

/// Read-only diagnostic summary returned by [`inspect_sqlite_db`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteHealthSummary {
    /// Active on-disk `PRAGMA user_version` (`0` if uninitialized).
    pub schema_version: usize,
    /// Target `PRAGMA user_version` supported by this binary.
    pub target_schema_version: usize,
    /// Active `PRAGMA journal_mode` (e.g. `"wal"`).
    pub journal_mode: String,
    /// First-row result of `PRAGMA quick_check(1)` (`"ok"` when structurally intact).
    pub quick_check: String,
    /// Main SQLite database file size in bytes.
    pub db_bytes: u64,
    /// Companion `-wal` file size in bytes (`0` when absent).
    pub wal_bytes: u64,
}

impl SqliteHealthSummary {
    /// Returns `true` when `quick_check == "ok"` and the database schema is not newer than supported.
    #[inline]
    #[must_use]
    pub fn is_healthy(&self) -> bool {
        self.quick_check.eq_ignore_ascii_case("ok")
            && self.schema_version <= self.target_schema_version
    }
}

/// Inspects an existing SQLite database strictly read-only (`SQLITE_OPEN_READ_ONLY`), never
/// creating or modifying the database file or WAL.
pub fn inspect_sqlite_db(db_path: &Path) -> Result<SqliteHealthSummary> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!(
                "open sqlite database read-only '{}': {err}",
                db_path.display()
            ),
        )
    })?;
    conn.busy_timeout(Duration::from_millis(u64::from(DEFAULT_BUSY_TIMEOUT_MS)))
        .map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("configure sqlite read-only busy_timeout: {err}"),
            )
        })?;

    let raw_version: i64 = conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("read sqlite PRAGMA user_version: {err}"),
            )
        })?;
    let schema_version = usize::try_from(raw_version).unwrap_or(0);
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
        .map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("read sqlite PRAGMA journal_mode: {err}"),
            )
        })?;
    let quick_check: String = conn
        .query_row("PRAGMA quick_check(1);", [], |row| row.get(0))
        .map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("run sqlite PRAGMA quick_check: {err}"),
            )
        })?;

    let db_bytes = fs::metadata(db_path).map_or(0, |m| m.len());
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_bytes = fs::metadata(Path::new(&wal_os)).map_or(0, |m| m.len());

    Ok(SqliteHealthSummary {
        schema_version,
        target_schema_version: TARGET_SCHEMA_VERSION,
        journal_mode,
        quick_check,
        db_bytes,
        wal_bytes,
    })
}

/// Creates a consistent online hot backup of `src_path` at `dest_path` using SQLite's native
/// Backup API over a read-only connection (safe whether `oms serve` is running or stopped).
pub fn backup_sqlite_file(src_path: &Path, dest_path: &Path) -> Result<()> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let src = Connection::open_with_flags(src_path, flags).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!(
                "open sqlite database for backup '{}': {err}",
                src_path.display()
            ),
        )
    })?;
    src.busy_timeout(Duration::from_millis(u64::from(DEFAULT_BUSY_TIMEOUT_MS)))
        .map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("configure sqlite backup busy_timeout: {err}"),
            )
        })?;
    backup_connection_sync(&src, dest_path)
}

/// Synchronously copies `src` into a consistent `0600` backup database at `dest` via SQLite's
/// native Backup API, pre-creating a unique `0600` sibling temp file before opening SQLite and
/// renaming atomically onto `dest`.
pub(crate) fn backup_connection_sync(src: &Connection, dest: &Path) -> Result<()> {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher as _, Hasher as _};
    use std::sync::atomic::{AtomicU64, Ordering};

    static BACKUP_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_dir_0700(parent)?;
    }
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("backup.db");
    let seq = BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(seq);
    hasher.write_u32(std::process::id());
    let nonce = hasher.finish();
    let staging = dest.with_file_name(format!(
        ".{file_name}.tmp.{}.{seq}.{nonce:016x}",
        std::process::id()
    ));
    let mut open_opts = fs::OpenOptions::new();
    open_opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_opts.mode(0o600);
    }
    open_opts.open(&staging).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!(
                "pre-create 0600 backup staging '{}': {err}",
                staging.display()
            ),
        )
    })?;

    let copy_res: Result<()> = (|| {
        let mut backup_conn = Connection::open(&staging).map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("open backup staging '{}': {err}", staging.display()),
            )
        })?;
        let backup = Backup::new(src, &mut backup_conn).map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("initialize sqlite backup: {err}"),
            )
        })?;
        backup
            .run_to_completion(BACKUP_PAGES_PER_STEP, BACKUP_STEP_PAUSE, None)
            .map_err(|err| {
                KernelError::store(
                    StoreErrorKind::Internal,
                    format!("execute sqlite online backup: {err}"),
                )
            })?;
        drop(backup);
        drop(backup_conn);
        enforce_db_files_0600(&staging);
        fs::rename(&staging, dest).map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!(
                    "commit backup '{}' -> '{}': {err}",
                    staging.display(),
                    dest.display()
                ),
            )
        })?;
        enforce_db_files_0600(dest);
        Ok(())
    })();

    if copy_res.is_err() {
        let _ = fs::remove_file(&staging);
    }
    copy_res
}

fn configure_writer_connection(conn: &Connection, sync_mode: SqliteSyncMode) -> Result<()> {
    let pragmas = format!(
        "PRAGMA journal_mode = WAL;\
         PRAGMA synchronous = {};\
         PRAGMA journal_size_limit = {JOURNAL_SIZE_LIMIT_BYTES};\
         PRAGMA foreign_keys = ON;\
         PRAGMA busy_timeout = {DEFAULT_BUSY_TIMEOUT_MS};\
         PRAGMA temp_store = MEMORY;\
         PRAGMA cache_size = {WRITER_CACHE_KB};",
        sync_mode.pragma_value()
    );
    conn.execute_batch(&pragmas).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!("configure sqlite writer pragmas: {err}"),
        )
    })?;
    register_unicode_functions(conn)
}

fn configure_reader_connection(conn: &Connection) -> Result<()> {
    let pragmas = format!(
        "PRAGMA query_only = ON;\
         PRAGMA foreign_keys = ON;\
         PRAGMA busy_timeout = {DEFAULT_BUSY_TIMEOUT_MS};\
         PRAGMA temp_store = MEMORY;\
         PRAGMA cache_size = {READER_CACHE_KB};"
    );
    conn.execute_batch(&pragmas).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!("configure sqlite reader pragmas: {err}"),
        )
    })?;
    register_unicode_functions(conn)
}

/// Registers `om_contains_ci(haystack, needle)` for full Unicode case-insensitive substring
/// search (SQLite's built-in `LIKE` and `LOWER` only fold ASCII characters).
fn register_unicode_functions(conn: &Connection) -> Result<()> {
    conn.create_scalar_function(
        "om_contains_ci",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let haystack = ctx.get::<String>(0)?;
            let needle = ctx.get::<String>(1)?;
            Ok(haystack.to_lowercase().contains(&needle.to_lowercase()))
        },
    )
    .map_err(|err| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!("register sqlite om_contains_ci function: {err}"),
        )
    })
}

fn map_tokio_rusqlite_err(err: tokio_rusqlite::Error<KernelError>) -> KernelError {
    match err {
        tokio_rusqlite::Error::Error(kernel_err) => kernel_err,
        tokio_rusqlite::Error::ConnectionClosed => KernelError::store(
            StoreErrorKind::Unavailable,
            "sqlite writer connection is closed",
        ),
        tokio_rusqlite::Error::Close((_, err)) => KernelError::store(
            StoreErrorKind::Internal,
            format!("sqlite writer close error: {err}"),
        ),
        other => KernelError::store(
            StoreErrorKind::Internal,
            format!("sqlite writer error: {other}"),
        ),
    }
}

fn ensure_dir_0700(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!("create sqlite directory '{}': {err}", dir.display()),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Ok(meta) = fs::metadata(dir)
            && (meta.permissions().mode() & 0o777) != 0o700
        {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

fn enforce_db_files_0600(db_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let base = db_path.as_os_str().to_os_string();
        let mut wal = base.clone();
        wal.push("-wal");
        let mut shm = base;
        shm.push("-shm");
        for path in [db_path, Path::new(&wal), Path::new(&shm)] {
            if let Ok(meta) = fs::metadata(path)
                && (meta.permissions().mode() & 0o777) != 0o600
            {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = db_path;
}
