// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Conformance, durability, crash-consistency, TOCTOU stress, online hot-backup, and live
//! `Kernel` integration suite for the durable `sqlite + fs` persistence backend.

use std::fs;
use std::sync::Arc;

use kernel::ManualClock;
use kernel::store::{BotQuery, BotRecord, BotStatus, EventStore as _, NewEvent, Timeline};
use kernel::telemetry::{TelemetryEntry, Usage};
use proto::event::{BlobData, EventKind, Part};
use proto::{BotId, SourceId};
use serde_json::json;
use storage::{SqliteConfig, SqliteFsConfig, SqliteFsStorage, SqliteStorage};
use tempfile::tempdir;
use tokio::task::JoinSet;

use crate::TestResult;
use crate::conformance;

async fn open_temp_sqlite_fs(
    clock: Arc<ManualClock>,
) -> Result<(tempfile::TempDir, SqliteFsStorage), Box<dyn std::error::Error + Send + Sync>> {
    let dir = tempdir()?;
    let storage =
        SqliteFsStorage::open_with_clock(SqliteFsConfig::in_data_dir(dir.path()), clock).await?;
    Ok((dir, storage))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_event_store_conformance() -> TestResult {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let (_dir, storage) = open_temp_sqlite_fs(Arc::clone(&clock)).await?;
    let bundle = storage.bundle();
    conformance::event_store::run(bundle.events, clock).await?;
    storage.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_bot_store_conformance() -> TestResult {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let (_dir, storage) = open_temp_sqlite_fs(clock).await?;
    let bundle = storage.bundle();
    conformance::bot_store::run(bundle.bots).await?;
    storage.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_state_store_conformance() -> TestResult {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let (_dir, storage) = open_temp_sqlite_fs(clock).await?;
    let bundle = storage.bundle();
    conformance::state_store::run(bundle.state).await?;
    storage.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_fs_blob_store_conformance() -> TestResult {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let (_dir, storage) = open_temp_sqlite_fs(Arc::clone(&clock)).await?;
    let bundle = storage.bundle();
    conformance::blob_store::run(bundle.blobs, clock).await?;
    storage.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_telemetry_conformance() -> TestResult {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let (_dir, storage) = open_temp_sqlite_fs(clock).await?;
    let bundle = storage.bundle();
    conformance::telemetry::run(bundle.telemetry).await?;
    storage.shutdown().await?;
    Ok(())
}

async fn seed_durable_fixture(
    cfg: &SqliteFsConfig,
    clock: Arc<ManualClock>,
    ch: &SourceId,
    bot_id: &BotId,
    backup_path: &std::path::Path,
) -> Result<proto::BlobId, Box<dyn std::error::Error + Send + Sync>> {
    let tmp_staging = cfg.blobs_dir.join(".tmp");
    fs::create_dir_all(&tmp_staging)?;
    let orphan_file = tmp_staging.join("crash-leftover.tmp");
    fs::write(&orphan_file, b"incomplete")?;

    let storage = SqliteFsStorage::open_with_clock(cfg.clone(), clock).await?;
    assert!(
        !orphan_file.exists(),
        "startup must sweep orphan .tmp staging files"
    );
    let bundle = storage.bundle();

    let ev = bundle
        .events
        .append(NewEvent::channel(
            ch.clone(),
            None,
            EventKind::User {
                parts: vec![Part::text("remember me")],
            },
            Some("k-persist".to_owned()),
        ))
        .await?;
    assert_eq!(ev.event().id, 1);

    let mut durable_policy = kernel::store::BotPolicy::default();
    durable_policy.layers.insert(
        "privacy".to_owned(),
        proto::policy::BotPolicyLayer {
            capabilities: None,
            before_infer_hooks: Some(proto::policy::PolicyRule::AllowOnly {
                allow: vec![proto::policy::HookSelector::Owner("ext:memory".to_owned())],
                deny: Vec::new(),
            }),
            static_slots: Some(proto::policy::PolicyRule::deny_all()),
            skills: Some(proto::policy::PolicyRule::allow_skills(["durable-skill"])),
        },
    );
    let labels = [("project", "helios"), ("env", "prod")]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into();
    bundle
        .bots
        .create(&BotRecord {
            id: bot_id.clone(),
            owner: Some(SourceId::new("ext:p2p")?),
            name: "ÜberBot".to_owned(),
            role: "Handles durable storage".to_owned(),
            instructions: None,
            policy: durable_policy,
            model: Some("fast".to_owned()),
            reasoning_effort: Some(proto::ReasoningEffort::Low),
            labels,
            status: BotStatus::Idle,
            status_note: Some("ready".to_owned()),
            compacted_through_id: 0,
            compacted_summary: None,
            anchor: None,
            total_usage: kernel::telemetry::UsageSummary::default(),
            created_at: 100,
            updated_at: 100,
        })
        .await?;

    bundle
        .state
        .set("kernel:auth:token:dev_1", json!({ "a": 1, "b": 2 }))
        .await?;

    let bid = bundle
        .blobs
        .put(BlobData::new(
            "text/plain",
            Some("note.txt".to_owned()),
            b"durable-blob-payload".as_slice(),
        ))
        .await?;
    for pin_owner in ["kernel:skill:alpha", "kernel:skill:beta"] {
        bundle
            .blobs
            .pin(pin_owner, std::slice::from_ref(&bid))
            .await?;
    }

    bundle.telemetry.record(TelemetryEntry::Usage {
        caller: "foreground".to_owned(),
        usage: Usage {
            model: "m1".to_owned(),
            vendor: "v1".to_owned(),
            input_tokens: 100,
            cached_read_tokens: 20,
            cached_write_tokens: 0,
            output_tokens: 30,
            reasoning_tokens: 5,
            cost_usd: Some(0.12),
            ttft_ms: Some(15),
            latency_ms: 90,
        },
        created_at: 500,
    });
    bundle.telemetry.flush().await?;

    storage.db().backup_to(backup_path).await?;
    bundle.shutdown().await?;
    Ok(bid)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_fs_persists_all_stores_across_close_reopen_and_hot_backup() -> TestResult {
    let dir = tempdir()?;
    let cfg = SqliteFsConfig::in_data_dir(dir.path());
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let backup_path = dir.path().join("hot-backup.db");
    let ch = SourceId::new("cli:mac")?;
    let bot_id = BotId::new("bot_durable")?;

    let blob_id =
        seed_durable_fixture(&cfg, Arc::clone(&clock), &ch, &bot_id, &backup_path).await?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let db_mode = fs::metadata(&cfg.db_path)?.permissions().mode() & 0o777;
        assert_eq!(db_mode, 0o600, "sqlite db file must enforce 0600");
        let blob_mode =
            fs::metadata(storage::FsBlobCas::open(&cfg.blobs_dir)?.blob_path(&blob_id)?)?
                .permissions()
                .mode()
                & 0o777;
        assert_eq!(blob_mode, 0o600, "persisted blob file must enforce 0600");
    }

    // Reopen fresh instance against the same directory and verify every store survived.
    let reopened = SqliteFsStorage::open_with_clock(cfg, clock).await?;
    let bundle = reopened.bundle();

    let events = bundle
        .events
        .list_since(Timeline::Channel(ch.as_str()), 0, 10)
        .await?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, 1);

    // Unicode non-ASCII case-insensitive search (`"über"` matches `"ÜberBot"`).
    let unicode_hits = bundle
        .bots
        .query(&BotQuery {
            keyword: Some("über".to_owned()),
            limit: 10,
            ..BotQuery::default()
        })
        .await?;
    assert_eq!(unicode_hits.items.len(), 1);
    assert_eq!(unicode_hits.items[0].id, bot_id);
    let reloaded_bot = bundle
        .bots
        .get(&bot_id)
        .await?
        .ok_or("missing reopened bot")?;
    assert_eq!(
        reloaded_bot.owner.as_ref().map(SourceId::as_str),
        Some("ext:p2p")
    );
    assert!(!reloaded_bot.policy.allows_static_slot("persona"));
    assert!(
        reloaded_bot
            .policy
            .allows_before_infer_hook("ext:memory", "rag")
    );
    assert!(
        !reloaded_bot
            .policy
            .allows_before_infer_hook("ext:diary", "rag")
    );
    assert!(reloaded_bot.policy.allows_skill("durable-skill", None));
    assert!(!reloaded_bot.policy.allows_skill("other-skill", None));
    assert!(reloaded_bot.policy.in_roster);
    assert_eq!(reloaded_bot.model.as_deref(), Some("fast"));
    assert_eq!(
        reloaded_bot.reasoning_effort,
        Some(proto::ReasoningEffort::Low)
    );
    assert_eq!(
        reloaded_bot.labels.get("project").map(String::as_str),
        Some("helios")
    );
    assert_eq!(
        reloaded_bot.labels.get("env").map(String::as_str),
        Some("prod")
    );

    // JSON structural CAS ignores object key ordering (`{"b":2,"a":1}` == `{"a":1,"b":2}`).
    let reordered: serde_json::Value = serde_json::from_str(r#"{"b":2,"a":1}"#)?;
    assert!(
        bundle
            .state
            .compare_and_set(
                "kernel:auth:token:dev_1",
                Some(&reordered),
                json!({"ok": true})
            )
            .await?
    );

    verify_reopened_blob_and_pins(&bundle.blobs, &blob_id).await?;

    let summary = bundle.telemetry.summarize_usage(0, 1_000, None).await?;
    assert_eq!(summary.calls, 1);
    assert_eq!(summary.input_tokens, 100);
    assert!((summary.cost_usd - 0.12).abs() < 1e-9);
    bundle.shutdown().await?;

    // Verify independent online hot backup contains the exact committed data.
    let backup_store = SqliteStorage::open(SqliteConfig::new(backup_path)).await?;
    let backed_events = backup_store
        .events()
        .list_since(Timeline::Channel(ch.as_str()), 0, 10)
        .await?;
    assert_eq!(backed_events.len(), 1);
    backup_store.shutdown().await?;
    Ok(())
}

async fn verify_reopened_blob_and_pins(
    blobs: &Arc<dyn kernel::store::BlobStore>,
    blob_id: &proto::BlobId,
) -> TestResult {
    let restored_blob = blobs.get(blob_id).await?;
    assert_eq!(restored_blob.bytes.as_ref(), b"durable-blob-payload");
    assert_eq!(blobs.get_range(blob_id, 8, 4).await?.as_ref(), b"blob");

    // Multi-owner `blob_pins` survive SQLite close & reopen cleanly.
    blobs
        .unpin("kernel:skill:alpha", std::slice::from_ref(blob_id))
        .await?;
    assert!(
        blobs.head(blob_id).await?.pinned,
        "blob must remain pinned while second owner persists across reopen"
    );
    blobs.clear_pins("kernel:skill:beta").await?;
    assert!(
        !blobs.head(blob_id).await?.pinned,
        "blob must become unpinned after final persisted owner clears"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_fs_edge_cases_wildcards_u64_max_and_concurrent_blob_sweep_toctou() -> TestResult {
    let clock = Arc::new(ManualClock::new(10_000));
    let (_dir, storage) = open_temp_sqlite_fs(Arc::clone(&clock)).await?;
    let bundle = storage.bundle();

    // 1. StateStore::scan must NOT treat `_` or `%` as SQL LIKE wildcards and must handle
    //    UTF-8 surrogate-gap (`\u{D7FF}` -> `\u{E000}`), `\u{10FFFF}` carry, and multi-byte prefixes.
    bundle.state.set("bot_1", json!(1)).await?;
    bundle.state.set("botX1", json!(2)).await?;
    bundle.state.set("pct%a", json!(3)).await?;
    bundle.state.set("pctZZa", json!(4)).await?;
    bundle.state.set("\u{D7FF}in", json!(5)).await?;
    bundle.state.set("\u{E000}out", json!(6)).await?;
    bundle.state.set("a\u{10FFFF}in", json!(7)).await?;
    bundle.state.set("b_out", json!(8)).await?;
    bundle.state.set("\u{10FFFF}max", json!(9)).await?;
    bundle.state.set("编译检查", json!(10)).await?;

    let under = bundle.state.scan("bot_", usize::MAX).await?;
    assert_eq!(under, vec![("bot_1".to_owned(), json!(1))]);
    let pct = bundle.state.scan("pct%", usize::MAX).await?;
    assert_eq!(pct, vec![("pct%a".to_owned(), json!(3))]);
    assert_eq!(
        bundle.state.scan("\u{D7FF}", usize::MAX).await?,
        vec![("\u{D7FF}in".to_owned(), json!(5))]
    );
    assert_eq!(
        bundle.state.scan("a\u{10FFFF}", usize::MAX).await?,
        vec![("a\u{10FFFF}in".to_owned(), json!(7))]
    );
    assert_eq!(
        bundle.state.scan("\u{10FFFF}", usize::MAX).await?,
        vec![("\u{10FFFF}max".to_owned(), json!(9))]
    );
    assert_eq!(
        bundle.state.scan("编译", usize::MAX).await?,
        vec![("编译检查".to_owned(), json!(10))]
    );

    // 2. u64::MAX / usize::MAX bounds clamp safely without wrapping to -1.
    let _ = bundle
        .events
        .append(NewEvent::foreground(
            None,
            EventKind::User {
                parts: vec![Part::text("hello")],
            },
            false,
        ))
        .await?;
    assert_eq!(
        bundle
            .events
            .range(Timeline::Foreground, 0, u64::MAX, usize::MAX)
            .await?
            .len(),
        1
    );
    assert!(
        bundle
            .events
            .list_since(Timeline::Foreground, u64::MAX, 10)
            .await?
            .is_empty(),
        "expected empty list_since after u64::MAX"
    );

    // 3. Concurrent put + sweep_expired TOCTOU stress on identical SHA-256 content:
    // any blob still present in SQLite after racing sweeps MUST be readable on disk (no dangling rows).
    let shared_payload = b"contended-identical-blob-payload".as_slice();
    let mut set = JoinSet::new();
    for worker in 0..16_u32 {
        let blobs = Arc::clone(&bundle.blobs);
        let clk = Arc::clone(&clock);
        set.spawn(async move {
            if worker % 2 == 0 {
                let id = blobs
                    .put(BlobData::new("text/plain", None, shared_payload))
                    .await?;
                if worker == 14 {
                    // Best-effort pin on one racing writer; may succeed or see BlobNotFound if swept.
                    let _ = blobs
                        .pin(
                            kernel::store::BLOB_PIN_OWNER_EVENTS,
                            std::slice::from_ref(&id),
                        )
                        .await;
                }
            } else {
                clk.advance_ms(1);
                let _ = blobs.sweep_expired(clk.now_ms() + 1).await?;
            }
            Ok::<_, kernel::KernelError>(())
        });
    }
    while let Some(joined) = set.join_next().await {
        joined??;
    }

    // Re-insert + verify payload file is always readable after racing sweeps.
    let final_id = bundle
        .blobs
        .put(BlobData::new("text/plain", None, shared_payload))
        .await?;
    assert_eq!(
        bundle.blobs.get(&final_id).await?.bytes.as_ref(),
        shared_payload
    );

    bundle.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_downgrade_guard_rejects_newer_schema_version() -> TestResult {
    let tmp = tempdir()?;
    let db_path = tmp.path().join("o-machine.db");

    {
        let conn = rusqlite::Connection::open(&db_path)?;
        conn.execute_batch("PRAGMA user_version = 99;")?;
    }

    let Err(err) = storage::SqliteDb::open(storage::SqliteConfig::new(&db_path)).await else {
        return Err("expected SqliteDb::open to refuse schema version 99".into());
    };
    let msg = err.to_string();
    let expected_ver = format!("v{}", storage::sqlite::TARGET_SCHEMA_VERSION);
    assert!(
        msg.contains("v99") && msg.contains(&expected_ver) && msg.contains("upgrade oms"),
        "expected actionable downgrade refusal error, got: {msg}"
    );
    Ok(())
}

#[test]
fn sqlite_pre_migration_auto_backup_protects_v1_to_v2_upgrade() -> TestResult {
    use rusqlite_migration::{M, Migrations};
    use storage::sqlite::apply_migrations_with_safety_for;

    let tmp = tempdir()?;
    let db_path = tmp.path().join("o-machine.db");
    let backup_dir = tmp.path().join("backups");

    let mut conn = rusqlite::Connection::open(&db_path)?;
    conn.execute_batch("PRAGMA journal_mode = WAL;")?;

    // Step 1: Bootstrap a v1 database with persisted data.
    let v1_list = [M::up(
        "CREATE TABLE items (id INTEGER PRIMARY KEY, label TEXT NOT NULL) STRICT;",
    )];
    let v1_migrations = Migrations::from_slice(&v1_list);
    let init_outcome =
        apply_migrations_with_safety_for(&mut conn, &v1_migrations, 1, Some(&backup_dir), 1_000)?;
    assert_eq!(init_outcome.from_version, 0);
    assert_eq!(init_outcome.to_version, 1);
    assert!(
        init_outcome.backup_path.is_none(),
        "fresh DB needs no backup"
    );
    conn.execute(
        "INSERT INTO items (id, label) VALUES (1, 'before-upgrade')",
        [],
    )?;

    // Step 2: Upgrade v1 -> v2 with backup_dir configured -> must write consistent v1 hot backup first.
    let v2_list = [
        M::up("CREATE TABLE items (id INTEGER PRIMARY KEY, label TEXT NOT NULL) STRICT;"),
        M::up("ALTER TABLE items ADD COLUMN tag TEXT NOT NULL DEFAULT 'general';"),
    ];
    let v2_migrations = Migrations::from_slice(&v2_list);
    let upgrade =
        apply_migrations_with_safety_for(&mut conn, &v2_migrations, 2, Some(&backup_dir), 2_500)?;
    assert!(upgrade.upgraded_existing());
    assert_eq!(upgrade.from_version, 1);
    assert_eq!(upgrade.to_version, 2);

    let Some(backup_path) = upgrade.backup_path else {
        return Err("expected pre-migration hot backup path on v1 -> v2 upgrade".into());
    };
    assert!(backup_path.exists());
    assert!(
        backup_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "pre-migrate-v1-to-v2-2500.db")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&backup_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Verify backup captured exact v1 schema & row prior to v2 DDL.
    let backup_conn = rusqlite::Connection::open(&backup_path)?;
    let backup_ver: i64 = backup_conn.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
    assert_eq!(backup_ver, 1);
    let backup_label: String =
        backup_conn.query_row("SELECT label FROM items WHERE id = 1", [], |r| r.get(0))?;
    assert_eq!(backup_label, "before-upgrade");

    // Verify live DB now has v2 schema with default column value.
    let live_tag: String =
        conn.query_row("SELECT tag FROM items WHERE id = 1", [], |r| r.get(0))?;
    assert_eq!(live_tag, "general");
    Ok(())
}

struct LegacyStateBackfillJob {
    interrupt_after_batches: Option<Arc<std::sync::atomic::AtomicUsize>>,
    shutdown_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl storage::BackgroundMigrationJob for LegacyStateBackfillJob {
    fn id(&self) -> &'static str {
        "j0001_backfill_legacy_state"
    }

    fn step(
        &self,
        tx: &rusqlite::Transaction<'_>,
        cursor: Option<&str>,
        batch_size: usize,
    ) -> kernel::Result<storage::BatchStep> {
        let mut stmt = tx
            .prepare(
                "SELECT key FROM state
                 WHERE key >= 'legacy:' AND key < 'legacy;'
                   AND (?1 IS NULL OR key > ?1)
                 ORDER BY key ASC
                 LIMIT ?2",
            )
            .map_err(|err| {
                kernel::KernelError::store(kernel::StoreErrorKind::Internal, err.to_string())
            })?;
        let keys: Vec<String> = stmt
            .query_map(
                rusqlite::params![cursor, i64::try_from(batch_size).unwrap_or(i64::MAX)],
                |row| row.get(0),
            )
            .map_err(|err| {
                kernel::KernelError::store(kernel::StoreErrorKind::Internal, err.to_string())
            })?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|err| {
                kernel::KernelError::store(kernel::StoreErrorKind::Internal, err.to_string())
            })?;

        for key in &keys {
            tx.execute(
                "UPDATE state SET value_json = '\"migrated\"' WHERE key = ?1",
                rusqlite::params![key],
            )
            .map_err(|err| {
                kernel::KernelError::store(kernel::StoreErrorKind::Internal, err.to_string())
            })?;
        }

        if let (Some(counter), Some(flag)) = (&self.interrupt_after_batches, &self.shutdown_flag)
            && counter.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) == 1
        {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }

        let processed = u64::try_from(keys.len()).unwrap_or(u64::MAX);
        let done = keys.len() < batch_size;
        let next_cursor = keys.last().cloned().or_else(|| cursor.map(str::to_owned));
        Ok(storage::BatchStep {
            next_cursor,
            rows_processed: processed,
            done,
        })
    }
}

#[tokio::test]
async fn sqlite_background_migration_batches_resumes_after_interruption_and_completes() -> TestResult
{
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Duration;
    use storage::{
        BackgroundMigrationConfig, BackgroundMigrationJob, BackgroundMigrationRunner,
        BackgroundMigrationStatus,
    };

    let tmp = tempdir()?;
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let clk_dyn: Arc<dyn kernel::Clock> = clock.clone();
    let storage =
        SqliteFsStorage::open_with_clock(SqliteFsConfig::in_data_dir(tmp.path()), clk_dyn.clone())
            .await?;
    let bundle = storage.bundle();

    // Seed 25 legacy rows in StateStore.
    for idx in 0..25_u32 {
        bundle
            .state
            .set(&format!("legacy:{idx:02}"), json!("v1"))
            .await?;
    }

    assert!(
        BackgroundMigrationRunner::enqueue_if_absent(
            storage.db(),
            "j0001_backfill_legacy_state",
            clock.now_ms(),
        )
        .await?
    );
    assert!(
        !BackgroundMigrationRunner::enqueue_if_absent(
            storage.db(),
            "j0001_backfill_legacy_state",
            clock.now_ms(),
        )
        .await?,
        "enqueue_if_absent must be idempotent"
    );

    // Run 1: stop cooperatively after 2 batches of 7 rows (= 14 rows processed).
    let shutdown_1 = Arc::new(AtomicBool::new(false));
    let job_1: Arc<dyn BackgroundMigrationJob> = Arc::new(LegacyStateBackfillJob {
        interrupt_after_batches: Some(Arc::new(AtomicUsize::new(2))),
        shutdown_flag: Some(Arc::clone(&shutdown_1)),
    });
    let cfg = BackgroundMigrationConfig {
        batch_size: 7,
        yield_pause: Duration::ZERO,
    };
    let run_1 = BackgroundMigrationRunner::run_until_idle(
        storage.db(),
        &[job_1],
        &clk_dyn,
        cfg,
        &shutdown_1,
    )
    .await?;
    assert!(run_1.interrupted);
    assert_eq!(run_1.batches_executed, 2);
    assert_eq!(run_1.rows_processed, 14);
    assert_eq!(run_1.jobs_completed, 0);

    let mid = BackgroundMigrationRunner::list_jobs(storage.db()).await?;
    assert_eq!(mid.len(), 1);
    assert_eq!(mid[0].status, BackgroundMigrationStatus::Running);
    assert_eq!(mid[0].cursor.as_deref(), Some("legacy:13"));
    assert_eq!(mid[0].processed_rows, 14);

    // Run 2: resume after simulated restart -> processes only the remaining 11 rows and completes.
    let shutdown_2 = AtomicBool::new(false);
    let job_2: Arc<dyn BackgroundMigrationJob> = Arc::new(LegacyStateBackfillJob {
        interrupt_after_batches: None,
        shutdown_flag: None,
    });
    let run_2 = BackgroundMigrationRunner::run_until_idle(
        storage.db(),
        &[job_2],
        &clk_dyn,
        cfg,
        &shutdown_2,
    )
    .await?;
    assert!(!run_2.interrupted);
    assert_eq!(run_2.batches_executed, 2); // 7 + 4 = 11
    assert_eq!(run_2.rows_processed, 11);
    assert_eq!(run_2.jobs_completed, 1);

    let done = BackgroundMigrationRunner::list_jobs(storage.db()).await?;
    assert_eq!(done[0].status, BackgroundMigrationStatus::Completed);
    assert_eq!(done[0].processed_rows, 25);

    let migrated = bundle.state.scan("legacy:", 100).await?;
    assert_eq!(migrated.len(), 25);
    assert!(migrated.iter().all(|(_, val)| val == &json!("migrated")));

    bundle.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_fs_hardening_atomic_backup_and_telemetry_drain() -> TestResult {
    let clock = Arc::new(ManualClock::new(20_000));
    let (dir, storage) = open_temp_sqlite_fs(Arc::clone(&clock)).await?;
    let bundle = storage.bundle();

    // 1. Atomic hot backup leaves no lingering `.tmp.*` sibling files.
    let backup_dir = dir.path().join("backups");
    let backup_path = backup_dir.join("snapshot.db");
    storage.db().backup_to(&backup_path).await?;
    assert!(backup_path.exists());
    for entry in fs::read_dir(&backup_dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        assert!(
            !name.contains(".tmp."),
            "atomic backup left temporary file behind: {name}"
        );
    }

    // 3. Queued telemetry drains cleanly during `shutdown()` before WAL TRUNCATE.
    for idx in 0..8_u32 {
        bundle.telemetry.record(TelemetryEntry::Trace {
            kind: format!("shutdown.drain.{idx}"),
            payload: json!({ "idx": idx }),
            created_at: 20_300 + i64::from(idx),
        });
    }
    bundle.shutdown().await?;

    let reopened = SqliteFsStorage::open_with_clock(
        SqliteFsConfig::in_data_dir(dir.path()),
        clock as Arc<dyn kernel::Clock>,
    )
    .await?;
    let traces = reopened
        .bundle()
        .telemetry
        .query_traces(0, i64::MAX, None, 32)
        .await?;
    assert_eq!(traces.len(), 8);
    reopened.bundle().shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_v1_to_v2_migration_backs_up_and_preserves_bots() -> TestResult {
    let dir = tempdir()?;
    let mut cfg = SqliteFsConfig::in_data_dir(dir.path());
    cfg.backup_dir = Some(dir.path().join("backups"));
    if let Some(parent) = cfg.db_path.parent() {
        fs::create_dir_all(parent)?;
    }

    // Seed a real v1 database using the exact v1 schema DDL and insert a legacy Bot row.
    {
        let conn = rusqlite::Connection::open(&cfg.db_path)?;
        conn.execute_batch(include_str!(
            "../../src/sqlite/migrations/sql/0001_initial.sql"
        ))?;
        conn.execute(
            "INSERT INTO bots (
                id, owner, name, role, instructions, policy_json, in_roster, status, status_note,
                compacted_through_id, compacted_summary, anchor_event_id, anchor_json,
                created_at, updated_at
             ) VALUES (?1, NULL, ?2, ?3, NULL, '{}', 1, 'idle', NULL, 0, NULL, NULL, NULL, 100, 100)",
            rusqlite::params!["bot_legacy_v1", "legacy", "Migrated bot"],
        )?;
        conn.pragma_update(None, "user_version", 1_u32)?;
    }

    let clock = Arc::new(ManualClock::new(30_000));
    let storage =
        SqliteFsStorage::open_with_clock(cfg.clone(), Arc::clone(&clock) as Arc<dyn kernel::Clock>)
            .await?;

    // Verify pre-migration backup was created and schema upgraded to TARGET_SCHEMA_VERSION (v2).
    let backup_dir = cfg.backup_dir.as_ref().ok_or("missing backup_dir")?;
    let backups: Vec<_> = fs::read_dir(backup_dir)?.collect::<Result<Vec<_>, _>>()?;
    assert!(
        !backups.is_empty(),
        "expected v1 -> v2 pre-migration backup under {}",
        backup_dir.display()
    );
    let legacy = storage
        .bundle()
        .bots
        .get(&BotId::new("bot_legacy_v1")?)
        .await?
        .ok_or("legacy v1 bot missing after v2 migration")?;
    assert_eq!(legacy.name, "legacy");
    assert_eq!(legacy.model, None);
    assert_eq!(legacy.reasoning_effort, None);

    // Confirm upgraded database accepts model & reasoning_effort patches cleanly.
    let patched = storage
        .bundle()
        .bots
        .patch(
            &legacy.id,
            &proto::store::BotPatch {
                model: proto::identity::FieldPatch::Set("smart".to_owned()),
                reasoning_effort: proto::identity::FieldPatch::Set(proto::ReasoningEffort::Medium),
                ..proto::store::BotPatch::default()
            },
            30_100,
        )
        .await?;
    assert_eq!(patched.model.as_deref(), Some("smart"));
    assert_eq!(
        patched.reasoning_effort,
        Some(proto::ReasoningEffort::Medium)
    );
    storage.bundle().shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_v2_to_v3_migration_preserves_legacy_events_and_stores_reply_to() -> TestResult {
    let dir = tempdir()?;
    let mut cfg = SqliteFsConfig::in_data_dir(dir.path());
    cfg.backup_dir = Some(dir.path().join("backups"));
    if let Some(parent) = cfg.db_path.parent() {
        fs::create_dir_all(parent)?;
    }

    // Seed a real v2 database using exact v1 + v2 DDL and insert a legacy channel event row.
    {
        let conn = rusqlite::Connection::open(&cfg.db_path)?;
        conn.execute_batch(include_str!(
            "../../src/sqlite/migrations/sql/0001_initial.sql"
        ))?;
        conn.execute_batch(include_str!(
            "../../src/sqlite/migrations/sql/0002_bot_labels_and_model.sql"
        ))?;
        conn.execute(
            "INSERT INTO events (
                id, stream_kind, stream_key, source_json, kind_json, interrupted, idempotency_key, created_at
             ) VALUES (1, 2, 'cli:legacy', NULL, ?1, 0, 'legacy-1', 1000)",
            rusqlite::params![r#"{"type":"user","parts":[{"type":"text","text":"legacy msg"}]}"#],
        )?;
        conn.pragma_update(None, "user_version", 2_u32)?;
    }

    let clock = Arc::new(ManualClock::new(40_000));
    let storage =
        SqliteFsStorage::open_with_clock(cfg.clone(), Arc::clone(&clock) as Arc<dyn kernel::Clock>)
            .await?;

    let legacy_events = storage
        .bundle()
        .events
        .list_since(Timeline::Channel("cli:legacy"), 0, 10)
        .await?;
    assert_eq!(legacy_events.len(), 1);
    assert_eq!(legacy_events[0].id, 1);
    assert_eq!(legacy_events[0].reply_to, None);

    // Upgraded v3 database persists and reads back `reply_to` cleanly.
    let reply = storage
        .bundle()
        .events
        .append(
            NewEvent::channel(
                SourceId::new("cli:legacy")?,
                None,
                EventKind::User {
                    parts: vec![Part::text("reply after v3")],
                },
                Some("v3-reply-1".to_owned()),
            )
            .with_reply_to(Some(1)),
        )
        .await?
        .into_event();
    assert_eq!(reply.reply_to, Some(1));

    let fetched = storage
        .bundle()
        .events
        .range(Timeline::Channel("cli:legacy"), reply.id, reply.id, 1)
        .await?;
    assert_eq!(fetched.len(), 1);
    assert_eq!(fetched[0].reply_to, Some(1));

    storage.bundle().shutdown().await?;
    Ok(())
}
