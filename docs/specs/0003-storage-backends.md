# Pluggable persistence backends and `in_memory` reference store (`crates/storage`)

Artifact-Version: 1
Status: Implemented

## Intent

Provide O-Machine's feature-gated persistence crate (`crates/storage`) implementing `crates/kernel`'s five orthogonal persistence traits (`EventStore`, `BotStore`, `StateStore`, `BlobStore`, `Telemetry`) behind a clean horizontal backend layout (`in_memory/`, with drop-in room for future `sqlite/`, `fs/`, `postgres/`, `s3/`), a backend-agnostic [`StorageBundle`](../../crates/storage/src/bundle.rs), shared FIPS 180-4 SHA-256 content addressing, and a reusable black-box conformance test suite.

Non-goals for this initial milestone: disk/database drivers (`sqlite`, `fs`, `postgres`, `s3`), AI long-term memory extensions (`extensions/memory`), or agent workspace sandboxes (`extensions/device`).

## Contract

1. **Horizontal feature-gated layout and `StorageBundle` composition**:
   - Backends live in independent Cargo-feature-gated submodules (`in-memory` enabled by default; future `sqlite`, `fs`, `postgres`, `s3` added without altering existing modules or introducing empty placeholder directories).
   - `StorageBundle` holds the five orthogonal `Arc<dyn Trait>` handles (`events`, `bots`, `state`, `blobs`, `telemetry`) independently so structured backends and binary object backends can be freely paired, and converts directly into `kernel::KernelDeps` via `StorageBundle::into_kernel_deps`.
   - `crates/storage` compiles cleanly under both `--all-features` and `--no-default-features` with zero warnings and zero cyclic dependency back into `crates/kernel`.
2. **Shared canonical SHA-256 content addressing (`digest`)**:
   - `sha256_bytes`, `sha256_hex`, and `content_blob_id` compute zero-allocation FIPS 180-4 SHA-256 digests and emit canonical `"sha256:<64-lowercase-hex>"` `BlobId`s shared across all `BlobStore` backends.
3. **`in_memory` reference backend (`in_memory/`)**:
   - `InMemoryEventStore` partitions events physically into `foreground`, `bots`, and `channels` buckets with strictly monotonic global IDs starting at `1`, atomic `(EventStream, idempotency_key)` deduplication, and `O(log N)` binary-searched `list_since` / `range` / `tail`.
   - `InMemoryBotStore` enforces duplicate `create` conflict detection, `Closed` archival guards on `update_status` and `patch`, `BotRecord.owner` persistence, unified `BotPolicy` persistence and `MAX_POLICY_LAYERS` / `MAX_POLICY_SELECTORS` validation, monotonic `update_anchor` / `update_compaction`, atomic `record_usage`, `Running`-first `in_roster = true` `list_roster`, `owner`, `in_roster`, and Unicode case-insensitive `keyword` filtering, and `(updated_at DESC, id DESC)` keyset pagination.
   - `InMemoryStateStore` provides linearizable `compare_and_set` and `O(log N)` lexicographical `BTreeMap` prefix scans.
   - `InMemoryBlobStore` deduplicates by SHA-256 digest, refreshes ephemeral `last_touched_at` on duplicate `put` without clearing `pinned`, serves zero-copy `get_range`, tracks named `pin_owners: BTreeSet<String>` across atomic `pin(owner, ids)` / `unpin(owner, ids)` / `clear_pins(owner)` (refreshing `last_touched_at` grace timestamps when the last owner unpins), and sweeps only `!pinned && last_touched_at < cutoff_ms`.
   - `InMemoryTelemetry` stores `metrics`, `usage`, and `traces` in three independent timestamp-sorted streams with `O(log N)` window queries, prefix filtering, and `NaN`/negative-safe `UsageSummary` aggregation.
   - All query/list/scan operations uniformly return empty results when `limit == 0` (matching SQL `LIMIT 0` semantics).
4. **Reusable backend-agnostic conformance suite (`tests/integration/conformance/`)**:
   - Five black-box conformance suites (`event_store`, `bot_store`, `state_store`, `blob_store`, `telemetry`) validate every trait contract, edge case, and concurrent race condition against `&dyn Trait` so every future backend plugs directly into identical verification.

## Plan

1. Wire `crates/storage` into the Cargo workspace and implement shared `digest` and `StorageBundle` primitives.
2. Implement the five `in_memory` stores and `InMemoryStorage` aggregate builder.
3. Implement unit tests (`digest`, `bundle`), reusable five-store conformance suites, and an end-to-end `Kernel` smoke test.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p storage --all-targets --no-default-features -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo test -p storage --no-default-features`
- `node scripts/run-gates.mjs`

## Evidence

- Crate manifest, shared facade, bundle, and FIPS 180-4 SHA-256 content addressing: [crates/storage/Cargo.toml](../../crates/storage/Cargo.toml), [crates/storage/src/lib.rs](../../crates/storage/src/lib.rs), [crates/storage/src/bundle.rs](../../crates/storage/src/bundle.rs), [crates/storage/src/digest.rs](../../crates/storage/src/digest.rs)
- `in_memory` reference backend: [crates/storage/src/in_memory/mod.rs](../../crates/storage/src/in_memory/mod.rs), [crates/storage/src/in_memory/event.rs](../../crates/storage/src/in_memory/event.rs), [crates/storage/src/in_memory/bot.rs](../../crates/storage/src/in_memory/bot.rs), [crates/storage/src/in_memory/state.rs](../../crates/storage/src/in_memory/state.rs), [crates/storage/src/in_memory/blob.rs](../../crates/storage/src/in_memory/blob.rs), [crates/storage/src/in_memory/telemetry.rs](../../crates/storage/src/in_memory/telemetry.rs)
- Unit tests: [crates/storage/tests/unit/main.rs](../../crates/storage/tests/unit/main.rs), [crates/storage/tests/unit/digest.rs](../../crates/storage/tests/unit/digest.rs), [crates/storage/tests/unit/bundle.rs](../../crates/storage/tests/unit/bundle.rs)
- Reusable black-box conformance suites & `Kernel` smoke test: [crates/storage/tests/integration/main.rs](../../crates/storage/tests/integration/main.rs), [crates/storage/tests/integration/in_memory.rs](../../crates/storage/tests/integration/in_memory.rs), [crates/storage/tests/integration/conformance/mod.rs](../../crates/storage/tests/integration/conformance/mod.rs), [crates/storage/tests/integration/conformance/event_store.rs](../../crates/storage/tests/integration/conformance/event_store.rs), [crates/storage/tests/integration/conformance/bot_store.rs](../../crates/storage/tests/integration/conformance/bot_store.rs), [crates/storage/tests/integration/conformance/state_store.rs](../../crates/storage/tests/integration/conformance/state_store.rs), [crates/storage/tests/integration/conformance/blob_store.rs](../../crates/storage/tests/integration/conformance/blob_store.rs), [crates/storage/tests/integration/conformance/telemetry.rs](../../crates/storage/tests/integration/conformance/telemetry.rs)
