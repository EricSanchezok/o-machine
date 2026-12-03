// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Observability, controlled `StaticSlot` / `ContextHook` `Zone 3A` extensions, and graceful
//! `Kernel::run` + `shutdown()` drain verification.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kernel::runtime::{ContextHook, DynamicInjector, HookTarget, HookView, StaticSlot};
use kernel::telemetry::Telemetry;

use crate::TestResult;
use crate::harness::{ScriptedStep, TestHarness, concat_parts_text, send_text_frame, text_turn};

struct MemoryRecallHook;

#[async_trait]
impl ContextHook for MemoryRecallHook {
    async fn inject(
        &self,
        view: &HookView<'_>,
        injector: &mut DynamicInjector,
    ) -> kernel::Result<()> {
        let label = match view.target {
            HookTarget::Foreground => "fg-memory: user likes Rust",
            HookTarget::Bot { name, .. } => {
                injector.push_text(format!("bot-memory for {name}"));
                return Ok(());
            }
        };
        injector.push_text(label);
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn static_slots_sort_deterministically_hooks_target_zone_3a_and_kernel_shuts_down()
-> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.static_slots = vec![
        StaticSlot::new("20-style", "Be concise."),
        StaticSlot::new("10-persona", "You are Emily."),
    ];
    cfg.metrics_sample_interval = Duration::from_millis(15);

    let h = Arc::new(TestHarness::with_hooks(
        cfg,
        None,
        vec![Arc::new(MemoryRecallHook)],
    ));

    let (session, _rx) = h.connect_channel("cli:obs", "cli", "tok-obs")?;
    send_text_frame(&h, &session, "o1", "hello").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("hi")));

    let h_run = Arc::clone(&h);
    let run_handle = tokio::spawn(async move { h_run.kernel.run().await });

    while h.oracle.recorded_requests().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(25)).await;
    h.kernel.shutdown();
    run_handle.await??;

    // 1. StaticSlots sorted lexicographically (`10-persona` before `20-style`) in Zone 0 (`system`),
    // while `ContextHook` injected strictly into Zone 3 (`items` tail), never into `system`!
    let reqs = h.oracle.recorded_requests();
    let sys_txt = concat_parts_text(&reqs[0].system);
    let pos_10 = sys_txt.find("You are Emily.").ok_or("missing 10-persona")?;
    let pos_20 = sys_txt.find("Be concise.").ok_or("missing 20-style")?;
    assert!(pos_10 < pos_20);
    assert!(!sys_txt.contains("fg-memory: user likes Rust"));

    let all_items_txt = reqs[0]
        .items
        .iter()
        .map(|i| match i {
            proto::event::EventKind::User { parts } => concat_parts_text(parts),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all_items_txt.contains("fg-memory: user likes Rust"));
    assert!(all_items_txt.contains("<runtime_snapshot>"));

    // 2. Telemetry captured Usage (time-series + summary), periodic Metrics samples, and flushed on shutdown.
    let usage_records = h
        .telemetry
        .query_usage(0, i64::MAX, Some("foreground"), 16)
        .await?;
    assert_eq!(usage_records.len(), 1);
    assert_eq!(usage_records[0].caller, "foreground");
    assert_eq!(usage_records[0].usage.model, "foreground");
    let usage = h
        .telemetry
        .summarize_usage(0, i64::MAX, Some("foreground"))
        .await?;
    assert_eq!(usage.calls, 1);
    let metrics_points = h.telemetry.query_metrics(0, i64::MAX, 16).await?;
    assert!(!metrics_points.is_empty());
    assert_eq!(h.telemetry.flush_count(), 1);
    Ok(())
}
