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

    bundle
        .bots
        .create(&BotRecord {
            id: bot_id.clone(),
            name: "ÜberBot".to_owned(),
            role: "Handles durable storage".to_owned(),
            instructions: None,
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
    bundle.blobs.pin(std::slice::from_ref(&bid)).await?;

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

    let restored_blob = bundle.blobs.get(&blob_id).await?;
    assert_eq!(restored_blob.bytes.as_ref(), b"durable-blob-payload");
    assert_eq!(
        bundle.blobs.get_range(&blob_id, 8, 4).await?.as_ref(),
        b"blob"
    );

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_fs_edge_cases_wildcards_u64_max_and_concurrent_blob_sweep_toctou() -> TestResult {
    let clock = Arc::new(ManualClock::new(10_000));
    let (_dir, storage) = open_temp_sqlite_fs(Arc::clone(&clock)).await?;
    let bundle = storage.bundle();

    // 1. StateStore::scan must NOT treat `_` or `%` as SQL LIKE wildcards.
    bundle.state.set("bot_1", json!(1)).await?;
    bundle.state.set("botX1", json!(2)).await?;
    bundle.state.set("pct%a", json!(3)).await?;
    bundle.state.set("pctZZa", json!(4)).await?;

    let under = bundle.state.scan("bot_", usize::MAX).await?;
    assert_eq!(under, vec![("bot_1".to_owned(), json!(1))]);
    let pct = bundle.state.scan("pct%", usize::MAX).await?;
    assert_eq!(pct, vec![("pct%a".to_owned(), json!(3))]);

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
            .is_empty()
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
                    let _ = blobs.pin(std::slice::from_ref(&id)).await;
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
