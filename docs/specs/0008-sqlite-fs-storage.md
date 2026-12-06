# Durable `sqlite + fs` persistence backend and `oms` default durability (`crates/storage`, `crates/kernel`, `apps/server`)

Artifact-Version: 1
Status: Implemented

## Intent

Ship O-Machine's first durable single-host persistence backend (`sqlite + fs`) inside `crates/storage` (`features = ["sqlite", "fs", "sqlite-fs"]`), promote `sqlite_fs` to the default `[storage]` backend in `apps/server` (`oms`), guard against accidental duplicate daemons via an OS-backed exclusive `InstanceLock` (`<data-dir>/data/oms.lock`), and ensure Control Plane static prompt slots (`Zone 0C`) persist across daemon restarts via `StateStore`.

Non-goals: multi-host distributed databases (`postgres`, `s3`), automatic background cloud sync, or `oms data backup` CLI subcommands (library-level `SqliteDb::backup_to` online hot backup is shipped and tested for future CLI wiring).

## Contract

1. **Pure local content-addressed filesystem CAS & encrypted secret vault (`crates/storage/src/fs/`, `feature = "fs"`)**:
   - `FsBlobCas` operates with zero SQLite dependency: two-level SHA-256 sharding (`<blobs_dir>/<ab>/<cd>/<hex>`), same-mount `.tmp/` staging with `tempfile::NamedTempFile::persist_noclobber` (`0600` + `sync_all` + parent dir sync), `0700` Unix directories, startup `.tmp/` orphan sweep, and true bounded-RAM `read_range` via `seek + take`.
   - `FsSecretStore` encrypts per-namespace credentials at rest in `<secrets_dir>/<namespace>.vault` (`OMSV\x01` + 24-byte CSPRNG nonce + `XChaCha20-Poly1305` with `HKDF-SHA256` per-namespace subkeys and AAD binding) driven by `SecretMasterKey` (`OMACHINE_SECRET_MASTER_KEY` > `<data-dir>/identity/vault.key`), validates namespaces via `is_valid_secret_namespace` (allowing host-reserved vaults such as `<secrets_dir>/oracle.vault` while generic `secret.*` RPCs continue enforcing `is_valid_extension_id`), enforces descriptor-safe `O_NOFOLLOW` + `fstat` + `fchmod` on Unix and reparse-point check + one-shot owner-only DACL on Windows (zero `unsafe`), provides constant-time `compare_and_set`, and enforces uniform `SecretStoreQuota` limits alongside `InMemorySecretStore`.
2. **SWMR SQLite WAL core, four-layer migration layout & five durable stores (`crates/storage/src/sqlite/`, `feature = "sqlite"`, `feature = "sqlite-fs"`)**:
   - `SqliteDb` pairs a dedicated OS writer thread (`tokio-rusqlite` executing `BEGIN IMMEDIATE` transactions) with a concurrent `PRAGMA query_only = ON` WAL reader pool (`deadpool-sqlite`), applying numbered standalone `.sql` migrations (`crates/storage/src/sqlite/migrations/sql/0001_initial.sql`) via `rusqlite_migration` (`PRAGMA user_version`), refusing schema downgrades (`found > TARGET_SCHEMA_VERSION`), creating consistent `0600` pre-migration online hot backups in `backup_dir` (`<data-dir>/backups/`) before upgrading any existing database, enforcing `0600` permissions on DB/WAL/SHM files, registering `om_contains_ci` for full Unicode case-insensitive substring search, and exposing `checkpoint_truncate` (`PRAGMA wal_checkpoint(TRUNCATE)`) and `backup_to` (`rusqlite::backup::Backup`).
   - `BackgroundMigrationRunner` (`crates/storage/src/sqlite/background/mod.rs`) persists cursor progress inside the `background_migrations` table atomically alongside each bounded `BEGIN IMMEDIATE` batch, supporting cooperative shutdown and crash-resumable O(N) post-startup backfills.
   - `apps/server/src/migrate/` (`config.rs`, `mod.rs`), `apps/cli/src/migrate/` (`machines.rs`, `mod.rs`), and `crates/proto/src/compat/mod.rs` separate host config/layout migrations and read-time JSON payload upcasting cleanly from `crates/storage`, while `ServerLayout::backups_dir()` isolates `<data-dir>/backups/` from agent `workspace/`.
   - `SqliteEventStore`, `SqliteBotStore`, `SqliteStateStore`, `SqliteTelemetry`, and `SqliteFsBlobStore` satisfy all five backend-agnostic conformance suites (`crates/storage/tests/integration/conformance/`):
     - `SqliteBotStore` persists `bots.owner` (indexed by `idx_bots_owner_updated`), `bots.policy_json`, and `bots.in_roster` (indexed by `idx_bots_active_status_updated ... WHERE status != 'closed' AND in_roster = 1`) and executes `Closed`-guarded `BotStore::patch` inside `BEGIN IMMEDIATE`.
     - Saturating `u64`/`usize` -> `i64` boundary clamping and zero-limit short-circuits prevent `-1` SQLite `LIMIT` wrap-around.
     - `StateStore::scan` and `Telemetry` prefix filters use UTF-8 `COLLATE BINARY` range bounds (`prefix_upper_bound`) rather than `LIKE`, immune to `_` and `%` metacharacters; `StateStore::compare_and_set` performs exact structural `serde_json::Value` equality inside `BEGIN IMMEDIATE`.
     - `SqliteTelemetry` ingests `record()` lock-free into a bounded channel (`4096`), group-commits micro-batches in single transactions, flushes via read-your-own-writes barriers before every query/summary, and deletes expired rows in bounded `LIMIT 2000` batches via `prune_before`.
     - `SqliteFsBlobStore` adds streaming `begin_put` (`StagedBlobWrite` in `blobs/.tmp` with incremental off-thread SHA-256 and serialized `persist_noclobber` inside `BEGIN IMMEDIATE`), re-verifies presence inside the serialized writer before metadata commit, maintains multi-owner pins in `blob_pins(blob_id, owner)` (`ON DELETE CASCADE`, indexed by `idx_blob_pins_owner`) alongside materialized `blobs.pinned` across atomic all-or-nothing `pin(owner, ids)`, `unpin(owner, ids)`, and `clear_pins(owner)` (refreshing `last_touched_at` grace timestamps when the final owner unpins), supports atomic `delete_unpinned(id)` (`DELETE WHERE pinned = 0` + serialized CAS unlink), and deletes swept files on the same serialized writer turn — eliminating TOCTOU dangling blob rows under concurrent `put`/`pin`/`unpin`/`delete_unpinned`/`sweep_expired`. Also exposes read-only `inspect_sqlite_db`, standalone `backup_sqlite_file`, and `SecretMasterKey::load_file_readonly` backing `oms {backup, restore, doctor}` ([0012](0012-cloud-ops-extension-distribution-and-packaging.md)).
   - `StorageBundle::shutdown()` triggers backend lifecycle teardown (flushing telemetry and checkpointing WAL).
3. **Runtime config & static slot durability in `crates/kernel`**:
   - Control Plane `slot.put`, `slot.delete`, and `config.patch` persist merged `RuntimeConfigPatch` overrides (including sorted `static_slots`) to `StateStore["kernel:runtime:config_overrides"]`, and `Gateway::reload_and_recover()` reloads them on boot.
4. **Durable default wiring & exclusive daemon lock in `apps/server` (`oms`)**:
   - `StorageSection` adds `SqliteFs { sync: SqliteSyncMode::{Normal, Full}, read_pool_size: usize }` (`1..=64`, default `4`) as `StorageSection::default()` (`backend = "sqlite_fs"`), retaining `InMemory {}` via `--storage in_memory` / `OMACHINE_STORAGE_BACKEND=in_memory` / `config.toml`.
   - `InstanceLock::acquire` locks `<data-dir>/data/oms.lock` via Rust stdlib `std::fs::File::try_lock()`, explicitly issuing `LOCK_UN` on `Drop` to avoid transient child-fork lock retention, failing fast if another `oms` instance holds the directory, and supporting non-destructive read-only `InstanceLock::probe_status` for `oms doctor`.
   - `ServerDaemon::shutdown()` invokes `self.storage.shutdown().await` after draining `kernel_task`.

## Plan

1. Add workspace dependencies (`rusqlite`, `rusqlite_migration`, `tokio-rusqlite`, `deadpool-sqlite`, `tempfile`) and orthogonal features (`sqlite`, `fs`, `sqlite-fs`) in `crates/storage`.
2. Implement `FsBlobCas` (`crates/storage/src/fs/`) and the SWMR SQLite core + 5 stores (`crates/storage/src/sqlite/`) plus `StorageBundle::shutdown()`.
3. Wire `sqlite_fs` default config, `InstanceLock`, wizard selector, and durable `StaticSlot` recovery in `apps/server` and `crates/kernel`.
4. Verify all 5 conformance suites, durability/TOCTOU/backup/codec tests, cross-restart `ServerDaemon` E2E tests, 6 `storage` + 3 `gateway` feature permutations, and repository governance gates.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p storage --no-default-features --all-targets -- -D warnings`
- `cargo clippy -p storage --no-default-features --features in-memory --all-targets -- -D warnings`
- `cargo clippy -p storage --no-default-features --features sqlite --all-targets -- -D warnings`
- `cargo clippy -p storage --no-default-features --features fs --all-targets -- -D warnings`
- `cargo clippy -p storage --no-default-features --features sqlite-fs --all-targets -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo test -p storage --no-default-features`
- `node scripts/run-gates.mjs`
- `cargo build --bin oms --bin om`

## Evidence

- Pure local filesystem CAS & encrypted secret vault (`crates/storage/src/fs/`): [crates/storage/src/secret.rs](../../crates/storage/src/secret.rs), [crates/storage/src/fs/mod.rs](../../crates/storage/src/fs/mod.rs), [crates/storage/src/fs/secret.rs](../../crates/storage/src/fs/secret.rs), [crates/storage/src/fs/secret_crypto.rs](../../crates/storage/src/fs/secret_crypto.rs), [crates/storage/tests/integration/fs_secret.rs](../../crates/storage/tests/integration/fs_secret.rs)
- SWMR SQLite core, modular migrations, background migration runner, codec, and five durable stores (`crates/storage/src/sqlite/`): [crates/storage/Cargo.toml](../../crates/storage/Cargo.toml), [crates/storage/src/lib.rs](../../crates/storage/src/lib.rs), [crates/storage/src/bundle.rs](../../crates/storage/src/bundle.rs), [crates/storage/src/sqlite/mod.rs](../../crates/storage/src/sqlite/mod.rs), [crates/storage/src/sqlite/db.rs](../../crates/storage/src/sqlite/db.rs), [crates/storage/src/sqlite/migrations/mod.rs](../../crates/storage/src/sqlite/migrations/mod.rs), [crates/storage/src/sqlite/migrations/sql/0001_initial.sql](../../crates/storage/src/sqlite/migrations/sql/0001_initial.sql), [crates/storage/src/sqlite/background/mod.rs](../../crates/storage/src/sqlite/background/mod.rs), [crates/storage/src/sqlite/codec.rs](../../crates/storage/src/sqlite/codec.rs), [crates/storage/src/sqlite/event.rs](../../crates/storage/src/sqlite/event.rs), [crates/storage/src/sqlite/bot.rs](../../crates/storage/src/sqlite/bot.rs), [crates/storage/src/sqlite/state.rs](../../crates/storage/src/sqlite/state.rs), [crates/storage/src/sqlite/telemetry.rs](../../crates/storage/src/sqlite/telemetry.rs), [crates/storage/src/sqlite/blob.rs](../../crates/storage/src/sqlite/blob.rs)
- Host config migrations & read-time payload upcasting: [apps/server/src/migrate/mod.rs](../../apps/server/src/migrate/mod.rs), [apps/server/src/migrate/config.rs](../../apps/server/src/migrate/config.rs), [apps/cli/src/migrate/mod.rs](../../apps/cli/src/migrate/mod.rs), [apps/cli/src/migrate/machines.rs](../../apps/cli/src/migrate/machines.rs), [crates/proto/src/compat/mod.rs](../../crates/proto/src/compat/mod.rs)
- Kernel static slot durability across restart: [crates/kernel/src/gateway/mod.rs](../../crates/kernel/src/gateway/mod.rs), [crates/kernel/src/gateway/control/slot.rs](../../crates/kernel/src/gateway/control/slot.rs)
- Server default `sqlite_fs` wiring, `backups/` isolation & `InstanceLock`: [apps/server/Cargo.toml](../../apps/server/Cargo.toml), [apps/server/src/config/schema.rs](../../apps/server/src/config/schema.rs), [apps/server/src/config/validate.rs](../../apps/server/src/config/validate.rs), [apps/server/src/layout.rs](../../apps/server/src/layout.rs), [apps/server/src/assembly.rs](../../apps/server/src/assembly.rs), [apps/server/src/runtime.rs](../../apps/server/src/runtime.rs), [apps/server/src/cli/wizard/mod.rs](../../apps/server/src/cli/wizard/mod.rs)
- Conformance, codec, migration/backup/background-job, durability, TOCTOU, hot-backup, and cross-restart E2E tests: [crates/storage/tests/unit/sqlite_codec.rs](../../crates/storage/tests/unit/sqlite_codec.rs), [crates/storage/tests/integration/sqlite_fs.rs](../../crates/storage/tests/integration/sqlite_fs.rs), [apps/server/tests/unit/config.rs](../../apps/server/tests/unit/config.rs), [apps/server/tests/integration/server_lifecycle.rs](../../apps/server/tests/integration/server_lifecycle.rs), [apps/cli/tests/unit/layout_and_store.rs](../../apps/cli/tests/unit/layout_and_store.rs)
- Architectural decision record & roadmap: [docs/decisions/0006-sqlite-swmr-and-fs-cas-storage.md](../decisions/0006-sqlite-swmr-and-fs-cas-storage.md), [docs/roadmap.md](../roadmap.md)
