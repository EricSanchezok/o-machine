// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Backend-agnostic conformance suite for [`BotStore`].

use std::sync::Arc;

use kernel::KernelError;
use kernel::store::{BotAnchor, BotQuery, BotRecord, BotStatus, BotStore};
use kernel::telemetry::{Usage, UsageSummary};
use proto::BotId;
use proto::event::Part;
use tokio::task::JoinSet;

use crate::TestResult;

pub(crate) async fn run(store: Arc<dyn BotStore>) -> TestResult {
    verify_lifecycle_and_monotonic_mutations(&store).await?;
    verify_roster_and_keyset_pagination(&store).await?;
    verify_concurrent_usage_accumulation(&store).await?;
    Ok(())
}

fn sample_bot(
    id: &str,
    name: &str,
    role: &str,
    status: BotStatus,
    ts: i64,
) -> Result<BotRecord, proto::IdError> {
    Ok(BotRecord {
        id: BotId::new(id)?,
        name: name.to_owned(),
        role: role.to_owned(),
        instructions: Some("Be concise.".to_owned()),
        status,
        status_note: None,
        compacted_through_id: 0,
        compacted_summary: None,
        anchor: None,
        total_usage: UsageSummary::default(),
        created_at: ts,
        updated_at: ts,
    })
}

fn sample_usage(input: u64, output: u64, cost: Option<f64>) -> Usage {
    Usage {
        model: "bot-m".to_owned(),
        vendor: "test".to_owned(),
        input_tokens: input,
        cached_read_tokens: 2,
        cached_write_tokens: 1,
        output_tokens: output,
        reasoning_tokens: 3,
        cost_usd: cost,
        ttft_ms: Some(10),
        latency_ms: 40,
    }
}

async fn verify_lifecycle_and_monotonic_mutations(store: &Arc<dyn BotStore>) -> TestResult {
    let missing = BotId::new("bot_missing")?;
    assert!(store.get(&missing).await?.is_none());
    assert!(matches!(
        store
            .update_status(&missing, BotStatus::Running, None, 100)
            .await,
        Err(KernelError::BotNotFound(_))
    ));
    assert!(matches!(
        store.update_compaction(&missing, 5, "sum", 100).await,
        Err(KernelError::BotNotFound(_))
    ));

    let rec = sample_bot("bot_life", "analyst", "PDF parser", BotStatus::Idle, 100)?;
    store.create(&rec).await?;
    let dup_err = store
        .create(&rec)
        .await
        .err()
        .ok_or("expected conflict on duplicate bot create")?;
    assert_eq!(dup_err.code(), "store_conflict");

    // Status + note update, preserving note when `None`.
    store
        .update_status(&rec.id, BotStatus::Running, Some("scanning Q4"), 150)
        .await?;
    store
        .update_status(&rec.id, BotStatus::Idle, None, 120)
        .await?;
    let after = store.get(&rec.id).await?.ok_or("missing bot")?;
    assert_eq!(after.status, BotStatus::Idle);
    assert_eq!(after.status_note.as_deref(), Some("scanning Q4"));
    assert_eq!(after.updated_at, 150);

    // Monotonic anchor ignores stale event_id without regressing `updated_at`.
    let anchor_10 = BotAnchor {
        event_id: 10,
        parts: vec![Part::text("newer")],
    };
    let anchor_5 = BotAnchor {
        event_id: 5,
        parts: vec![Part::text("stale")],
    };
    store.update_anchor(&rec.id, &anchor_10, 200).await?;
    store.update_anchor(&rec.id, &anchor_5, 999).await?;
    let anchored = store.get(&rec.id).await?.ok_or("missing bot")?;
    assert_eq!(anchored.anchor, Some(anchor_10));
    assert_eq!(anchored.updated_at, 200);

    // Strict monotonic compaction.
    assert!(store.update_compaction(&rec.id, 12, "sum-12", 250).await?);
    assert!(!store.update_compaction(&rec.id, 12, "dup-12", 300).await?);
    assert!(!store.update_compaction(&rec.id, 8, "old-8", 350).await?);
    let compacted = store.get(&rec.id).await?.ok_or("missing bot")?;
    assert_eq!(compacted.compacted_through_id, 12);
    assert_eq!(compacted.compacted_summary.as_deref(), Some("sum-12"));

    // Closed archival guard: idempotent re-close allowed, resurrection rejected.
    store
        .update_status(&rec.id, BotStatus::Closed, Some("archived"), 400)
        .await?;
    store
        .update_status(&rec.id, BotStatus::Closed, None, 410)
        .await?;
    assert!(matches!(
        store
            .update_status(&rec.id, BotStatus::Running, None, 420)
            .await,
        Err(KernelError::BotClosed(_))
    ));
    Ok(())
}

async fn verify_roster_and_keyset_pagination(store: &Arc<dyn BotStore>) -> TestResult {
    let bots = [
        sample_bot(
            "b_01",
            "alpha-run",
            "Rust 编译检查",
            BotStatus::Running,
            500,
        )?,
        sample_bot("b_02", "beta-idle", "Data helper", BotStatus::Idle, 900)?,
        sample_bot("b_03", "gamma-run", "Live watcher", BotStatus::Running, 600)?,
        sample_bot("b_04", "delta-tie", "Tie breaker A", BotStatus::Idle, 700)?,
        sample_bot(
            "b_05",
            "epsilon-tie",
            "Tie breaker B",
            BotStatus::Failed,
            700,
        )?,
        sample_bot("b_06", "zeta-closed", "Retired bot", BotStatus::Closed, 950)?,
    ];
    for bot in &bots {
        store.create(bot).await?;
    }

    // Roster excludes Closed, ranks Running strictly ahead of Idle/Failed, then (updated_at DESC, id DESC).
    assert!(store.list_roster(0).await?.is_empty());
    let roster = store.list_roster(4).await?;
    assert_eq!(
        roster.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(),
        vec!["b_03", "b_01", "b_02", "b_05"]
    );

    // `query` with limit == 0 returns empty page with no cursor.
    let empty = store
        .query(&BotQuery {
            limit: 0,
            ..BotQuery::default()
        })
        .await?;
    assert!(empty.items.is_empty());
    assert!(empty.next_cursor.is_none());

    // Unicode + case-insensitive keyword filter.
    let kw_page = store
        .query(&BotQuery {
            keyword: Some("编译".to_owned()),
            limit: 10,
            ..BotQuery::default()
        })
        .await?;
    assert_eq!(kw_page.items.len(), 1);
    assert_eq!(kw_page.items[0].id.as_str(), "b_01");

    // Exhaustive keyset pagination across all statuses (including Closed) with page size 2.
    let mut cursor = None;
    let mut collected = Vec::new();
    loop {
        let page = store
            .query(&BotQuery {
                cursor,
                limit: 2,
                ..BotQuery::default()
            })
            .await?;
        collected.extend(page.items.into_iter().map(|b| b.id.as_str().to_owned()));
        if page.next_cursor.is_none() {
            break;
        }
        cursor = page.next_cursor;
    }
    assert_eq!(
        collected,
        vec!["b_06", "b_02", "b_05", "b_04", "b_03", "b_01", "bot_life"]
    );
    Ok(())
}

async fn verify_concurrent_usage_accumulation(store: &Arc<dyn BotStore>) -> TestResult {
    let rec = sample_bot("b_usage", "meter", "Metered bot", BotStatus::Running, 1000)?;
    store.create(&rec).await?;

    let mut set = JoinSet::new();
    for idx in 0..10_u64 {
        let store = Arc::clone(store);
        let id = rec.id.clone();
        set.spawn(async move {
            let cost = if idx == 0 { Some(f64::NAN) } else { Some(0.5) };
            store
                .record_usage(
                    &id,
                    &sample_usage(10, 5, cost),
                    1000 + i64::try_from(idx).unwrap_or(0),
                )
                .await
        });
    }
    while let Some(joined) = set.join_next().await {
        joined??;
    }

    let final_rec = store.get(&rec.id).await?.ok_or("missing metered bot")?;
    assert_eq!(final_rec.total_usage.calls, 10);
    assert_eq!(final_rec.total_usage.input_tokens, 100);
    assert_eq!(final_rec.total_usage.output_tokens, 50);
    assert!((final_rec.total_usage.cost_usd - 4.5).abs() < 1e-9);
    Ok(())
}
