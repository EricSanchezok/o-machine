// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compaction & KV-cache alignment integration tests:
//! 1. Foreground post-turn single-flight async compaction (`StateStore[FOREGROUND_COMPACTION_KEY]`).
//! 2. Bot step-synchronous single-summary compaction + deterministic `BotRecord.anchor` re-insertion
//!    and expired ephemeral `Blob` placeholder fallback.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kernel::capability::{Capability, CapabilityGroupMeta, InvokeContext};
use kernel::foreground::{FOREGROUND_COMPACTION_KEY, ForegroundCompaction};
use kernel::store::StateStore;
use kernel::telemetry::Telemetry;
use proto::Bytes;
use proto::Value;
use proto::capability::{CapabilityExposure, CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, EventKind, Part, Priority};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, StaticCapability, TestHarness, call_turn, concat_parts_text, send_text_frame,
    text_turn,
};

struct EphemeralBlobCapability {
    spec: CapabilitySpec,
}

#[async_trait]
impl Capability for EphemeralBlobCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, ctx: InvokeContext) -> kernel::Result<Vec<Part>> {
        let id = ctx
            .blobs
            .put(BlobData {
                mime: "image/png".to_owned(),
                bytes: Bytes::from_static(b"\x89PNG_SCREENSHOT"),
                name: Some("screen.png".to_owned()),
            })
            .await?;
        Ok(vec![Part::Blob {
            id,
            mime: "image/png".to_owned(),
            name: Some("screen.png".to_owned()),
        }])
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreground_post_turn_compaction_persists_cursor_and_keeps_zone_0_static() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.foreground_compaction_watermark_pct = 75;
    cfg.foreground_min_recent_groups = 1;
    let h = TestHarness::with_config(cfg);
    h.oracle.set_max_context_tokens(1_000);

    let (session, _rx) = h.connect_channel("cli:fg", "cli", "tok-fg")?;

    // Turn 1: below watermark (`120 + 24 < 750`).
    send_text_frame(&h, &session, "t1", "my favorite editor is Zed").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("noted zed")));
    h.kernel.step().await?;

    // Turn 2: crosses 75% watermark (`800 + 24 >= 750`), spawning background single-flight compactor!
    send_text_frame(&h, &session, "t2", "now plan sprint").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::with_input_tokens(text_turn("sprint planned"), 800),
    );
    h.oracle.push_step(
        "utility",
        ScriptedStep::turn(text_turn("User prefers Zed editor.")),
    );
    h.kernel.step().await?;
    h.kernel.flush_compactor().await;

    let state_ref: &dyn StateStore = h.state.as_ref();
    let saved: ForegroundCompaction = state_ref
        .get_typed(FOREGROUND_COMPACTION_KEY)
        .await?
        .ok_or("expected ForegroundCompaction in StateStore")?;
    assert!(saved.compacted_through_id > 0);
    assert_eq!(saved.summary, "User prefers Zed editor.");

    let comp_usage = h
        .telemetry
        .query_usage(0, i64::MAX, Some("kernel:foreground_compactor"), 16)
        .await?;
    assert_eq!(comp_usage.len(), 1);
    assert_eq!(comp_usage[0].usage.model, "utility");

    // Turn 3: `Zone 0` (`ctx.system`) stays byte-identical while `Zone 1` (`ctx.items[0]`) carries summary!
    send_text_frame(&h, &session, "t3", "what next?").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ready")));
    h.kernel.step().await?;

    let fg_reqs: Vec<_> = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "foreground" && !r.is_generate)
        .collect();
    assert_eq!(fg_reqs[0].system, fg_reqs[2].system);
    let turn3_head = match &fg_reqs[2].items[0] {
        EventKind::User { parts } => concat_parts_text(parts),
        _ => String::new(),
    };
    assert!(turn3_head.contains(
        "<archived_history_summary>\nUser prefers Zed editor.\n</archived_history_summary>"
    ));
    assert!(!fg_reqs[2].items.iter().any(|i| match i {
        EventKind::User { parts } => concat_parts_text(parts).contains("favorite editor is Zed"),
        _ => false,
    }));
    Ok(())
}

fn register_bot_compaction_tools(h: &TestHarness) -> TestResult {
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "work".to_owned(),
            exposure: CapabilityExposure::Bot,
            claim: Some("Indexing & UI snapshots".to_owned()),
            instructions: None,
        },
        vec![
            Arc::new(StaticCapability {
                spec: CapabilitySpec {
                    name: "step".to_owned(),
                    description: "step".to_owned(),
                    params_schema: json!({"type": "object"}),
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Cancel,
                },
                output: "step-ok".to_owned(),
            }),
            Arc::new(EphemeralBlobCapability {
                spec: CapabilitySpec {
                    name: "snap".to_owned(),
                    description: "snap".to_owned(),
                    params_schema: json!({"type": "object"}),
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Cancel,
                },
            }),
        ],
    )?;
    Ok(())
}

fn assert_post_compaction_anchor_preserved(h: &TestHarness) {
    let bot_reqs: Vec<_> = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "bot" && !r.is_generate)
        .collect();
    assert_eq!(bot_reqs[0].system, bot_reqs[2].system);
    let item0 = match &bot_reqs[2].items[0] {
        EventKind::User { parts } => concat_parts_text(parts),
        _ => String::new(),
    };
    let item1 = match &bot_reqs[2].items[1] {
        EventKind::User { parts } => concat_parts_text(parts),
        _ => String::new(),
    };
    assert!(item0.contains("Captured initial UI snapshot s1."));
    assert!(item1.contains("Execute migration v2 end-to-end"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_step_compaction_reinserts_latest_user_anchor_and_handles_expired_blobs() -> TestResult
{
    let mut cfg = TestHarness::default_config();
    cfg.ephemeral_blob_ttl = Duration::from_secs(60);
    cfg.bot.compaction_watermark_pct = 75;
    cfg.bot.min_recent_steps = 1;
    let h = TestHarness::with_config(cfg);
    h.oracle.set_max_context_tokens(1_000);
    register_bot_compaction_tools(&h)?;

    // Single-task Bot run: Step 1 produces ephemeral blob, Step 2 crosses 75% watermark -> compacts!
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("s1", "work__snap", json!({}))),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::with_input_tokens(call_turn("s2", "work__step", json!({})), 820),
    );
    h.oracle.push_step(
        "utility",
        ScriptedStep::turn(text_turn("Captured initial UI snapshot s1.")),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(text_turn("Migration v2 complete.")),
    );

    let spawned = h
        .kernel
        .bots()
        .spawn(
            "migrator".to_owned(),
            "Schema migrator".to_owned(),
            None,
            Some("Execute migration v2 end-to-end".to_owned()),
        )
        .await?;
    h.wait_until_bots_idle().await;

    let rec = h
        .kernel
        .bots()
        .get(&spawned.id)
        .await?
        .ok_or("missing bot record")?;
    assert!(rec.compacted_through_id > 0);
    assert_eq!(
        rec.compacted_summary.as_deref(),
        Some("Captured initial UI snapshot s1.")
    );
    assert!(rec.anchor.is_some());

    let bot_comp_usage = h
        .telemetry
        .query_usage(0, i64::MAX, Some("kernel:bot_compactor:"), 16)
        .await?;
    assert_eq!(bot_comp_usage.len(), 1);
    assert_eq!(bot_comp_usage[0].usage.model, "utility");
    assert_post_compaction_anchor_preserved(&h);

    // Advance clock past ephemeral TTL, sweep unpinned Bot blob, and wake Bot with a new `talk`:
    // new `talk` becomes the sole anchor (`anchor.event_id > compacted_through_id`, zero duplication).
    h.clock.advance_ms(120_000);
    assert_eq!(h.kernel.sweep_expired_blobs().await?, 1);

    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("Vacuumed.")));
    h.kernel
        .bots()
        .deliver(
            &kernel::capability::Caller::Foreground,
            &spawned.id,
            "Now vacuum database".to_owned(),
            Priority::Normal,
        )
        .await?;
    h.wait_until_bots_idle().await;

    let resume_reqs = h.oracle.recorded_requests();
    let resumed = resume_reqs
        .iter()
        .rev()
        .find(|r| r.model == "bot" && !r.is_generate)
        .ok_or("missing resumed bot req")?;
    let old_anchor_count = resumed
        .items
        .iter()
        .filter(|i| match i {
            EventKind::User { parts } => {
                concat_parts_text(parts).contains("Execute migration v2 end-to-end")
            }
            _ => false,
        })
        .count();
    assert_eq!(old_anchor_count, 0);
    Ok(())
}
