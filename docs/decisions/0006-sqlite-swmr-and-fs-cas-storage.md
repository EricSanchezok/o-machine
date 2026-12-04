# 0006 — SWMR SQLite (`rusqlite` + `tokio-rusqlite` + `deadpool-sqlite`) and Sharded Local FS CAS as Default Durable Storage

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's headless daemon (`oms`) previously shipped with `in_memory` as its sole storage backend, causing paired device tokens, three-timeline event history, specialist `Bot` state, static prompt slots, telemetry/billing records, and multimodal blobs to vanish on every server restart.

We need a single-host durable persistence stack for `crates/storage` and `apps/server` that:
- Satisfies all five orthogonal kernel traits (`EventStore`, `BotStore`, `StateStore`, `BlobStore`, `Telemetry`) and their black-box conformance suites without blocking Tokio async workers or hitting `SQLITE_BUSY` under concurrent Foreground + Bot + Gateway activity;
- Handles Unicode case-insensitive search (`BotStore::query`), linearizable JSON-structural CAS (`StateStore`), prefix scans containing `_`/`%`, and TOCTOU-free content-addressed blob GC with true bounded-RAM range reads;
- Reuses mature open-source Rust infrastructure cleanly without bloating `apps/cli` (`om`) or coupling `crates/storage` to `crates/host`.

## Decision Drivers

- **Data safety first**: Personal AI agent state and paired credentials must survive crashes and restarts with zero silent corruption or dangling blob references.
- **SWMR concurrency alignment**: Match SQLite WAL's native single-writer / multi-reader model directly instead of fighting multi-writer lock contention.
- **Minimal, high-leverage open-source stack**: Prefer battle-tested crates (`rusqlite`, `tokio-rusqlite`, `deadpool-sqlite`, `rusqlite_migration`, `tempfile`) and Rust 1.89+ stdlib `File::try_lock()` over hand-rolled pools, migration runners, or temp-file mechanics.
- **Horizontal pluggability**: Keep `fs/` independent of `sqlite/` so future `postgres + fs` and `sqlite + s3` compositions work without refactoring.
- **Out-of-the-box durability**: Running `oms init` and `oms serve` should persist state by default rather than wiping paired devices on restart.

## Considered Options

1. **SWMR `rusqlite` (`bundled`) + `tokio-rusqlite` single writer + `deadpool-sqlite` read pool + `rusqlite_migration` + `tempfile` sharded `FsBlobCas`, enabled as `oms` default (`sqlite_fs`)** (Chosen)
2. **`sqlx` async SQLite pool + `object_store` (`LocalFileSystem`) or `cacache`**
3. **Pure-Rust embedded KV engine (`redb` or `fjall`) for all five stores**
4. **Rust-native SQLite rewrite (`turso` / `limbo`) as primary embedded database**

## Decision Outcome

Chosen option: **Option 1 — SWMR `rusqlite` (`0.43`, `bundled`, `functions`, `backup`) + `tokio-rusqlite` (`0.10`) dedicated writer + `deadpool-sqlite` (`0.15`) `query_only` WAL reader pool + `rusqlite_migration` (`2.9`) + pure standard-library/`tempfile` (`3.27`) sharded `FsBlobCas`**, with `sqlite_fs` as `StorageSection::default()` in `oms` and Rust stdlib `std::fs::File::try_lock()` guarding `<data-dir>/data/oms.lock`.

### Positive Consequences

- **Zero `SQLITE_BUSY` write-lock upgrades**: All writes serialize through one dedicated OS writer thread executing `BEGIN IMMEDIATE`, while concurrent readers scale across `deadpool-sqlite`'s `PRAGMA query_only = ON` WAL pool.
- **Full SQLite capabilities with zero system library drift**: Static `bundled` SQLite provides `STRICT` tables, partial indexes, FTS5 (ready for future `extensions/memory`), custom Unicode scalar functions (`om_contains_ci`), and native online hot backup (`rusqlite::backup::Backup`).
- **Proven TOCTOU-free blob lifecycle**: `FsBlobCas` remains SQLite-free (reusable by future `postgres + fs`), uses `NamedTempFile::persist_noclobber` for `0600` same-mount atomic writes and `seek + take` for zero-copy range reads, while `SqliteFsBlobStore` coordinates metadata commits and file unlinks on the serialized writer turn.
- **Frictionless daily use**: Paired devices, chat history, bots, static slots, and blobs survive `oms` restarts out of the box, while `in_memory` remains available via `--storage in_memory`.

### Negative Consequences

- Compiling `crates/storage` with `feature = "sqlite"` compiles bundled C SQLite (`libsqlite3-sys`), adding a few seconds to clean cold builds of `oms` (isolated strictly from `om`, `proto`, `kernel`, `oracle`, `gateway`, and `host`).
- Single-host write throughput is bounded by one SQLite WAL writer (~thousands of TPS), which is ample for personal AI agents; multi-host clusters will later opt into a dedicated `postgres + s3` backend through the same `StorageBundle` seam.

## Pros and Cons of the Options

### Option 1: SWMR `rusqlite` + `tokio-rusqlite` + `deadpool-sqlite` + `rusqlite_migration` + `tempfile` `FsBlobCas`

- Good, because it aligns 1:1 with SQLite WAL's single-writer / multi-reader physics and eliminates `SQLITE_BUSY` upgrade failures.
- Good, because `rusqlite` directly exposes `create_scalar_function` (Unicode search), `BEGIN IMMEDIATE`, `wal_checkpoint(TRUNCATE)`, and online `Backup`.
- Good, because `FsBlobCas` adds only `tempfile` without pulling Arrow/cloud SDK dependency trees into local single-host deployments.
- Bad, because it links bundled C SQLite rather than being 100% pure Rust.

### Option 2: `sqlx` + `object_store` / `cacache`

- Good, because `sqlx` provides compile-time checked macros and unified Postgres/SQLite APIs, and `object_store` abstracts S3/GCS/local disk.
- Bad, because `sqlx` does not directly expose custom SQLite scalar functions or online `Backup`, and compile-time `query!` checks add CI offline-cache friction.
- Bad, because `cacache` models an evictable cache rather than pinned ACID blob retention, and `object_store` pulls heavy Arrow dependency trees unnecessary for local disk storage (better reserved for a future `feature = "s3"` backend).

### Option 3: Pure-Rust KV Engine (`redb` / `fjall`)

- Good, because both are pure Rust with strong point-lookup (`redb`) or high-write LSM (`fjall`) throughput.
- Bad, because `BotStore` (multi-column status/cursor/Unicode search), `Telemetry` (time-window `SUM` aggregations), and `EventStore` (partial unique idempotency index) require hand-maintaining secondary indexes, query planners, and cross-table transactions, while sacrificing universal `sqlite3` inspectability for personal data backups.

### Option 4: `turso` / `limbo`

- Good, because native async I/O (`io_uring`) and concurrent MVCC writes are promising long-term directions.
- Bad, because a young clean-room engine carries higher correctness risk than decades-hardened C SQLite for durable personal memory storage.

## Links

- Implemented specification: [docs/specs/0008-sqlite-fs-storage.md](../specs/0008-sqlite-fs-storage.md)
- Prior storage boundary specification: [docs/specs/0003-storage-backends.md](../specs/0003-storage-backends.md)
- `rusqlite` crate: https://crates.io/crates/rusqlite
- `tokio-rusqlite` crate: https://crates.io/crates/tokio-rusqlite
- `deadpool-sqlite` crate: https://crates.io/crates/deadpool-sqlite
- `rusqlite_migration` crate: https://crates.io/crates/rusqlite_migration
- `tempfile` crate: https://crates.io/crates/tempfile
- Rust 1.89 stabilized `std::fs::File::try_lock`: https://doc.rust-lang.org/std/fs/struct.File.html#method.try_lock
