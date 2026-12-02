// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration tests for `CapabilityGroup` Stage-1 exposure gates, `<group>__<tool>` encoding,
//! `Zone 0B` claims / `Zone B0C` instructions, remote epoch superseding, sliding `Heartbeat`,
//! and oversized output offloading via `read_blob`.

use std::sync::Arc;
use std::time::Duration;

use kernel::bot::BotConfig;
use kernel::capability::CapabilityGroupMeta;
use proto::SourceId;
use proto::capability::{CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{EventKind, Part, Source};
use proto::wire::{CapabilityInbound, CapabilityOutbound};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, StaticCapability, TestHarness, call_turn, concat_parts_text, send_text_frame,
    text_turn,
};

fn simple_spec(name: &str) -> CapabilitySpec {
    CapabilitySpec {
        name: name.to_owned(),
        description: format!("{name} tool"),
        params_schema: json!({"type": "object"}),
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
    }
}

fn register_test_exposure_groups(h: &TestHarness) -> TestResult {
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ui-prefs".to_owned(),
            exposure: CapabilityExposure::Foreground,
            claim: None,
            instructions: None,
        },
        vec![Arc::new(StaticCapability {
            spec: simple_spec("theme"),
            output: "dark".to_owned(),
        })],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "minecraft".to_owned(),
            exposure: CapabilityExposure::Bot,
            claim: Some("3D voxel building and mining".to_owned()),
            instructions: Some("Always check inventory before mining.".to_owned()),
        },
        vec![Arc::new(StaticCapability {
            spec: simple_spec("mine"),
            output: "mined diamond".to_owned(),
        })],
    )?;
    Ok(())
}

fn spawn_remote_shell_worker(
    gw: Arc<kernel::gateway::Gateway>,
    live_sess: kernel::capability::CapabilitySession,
    mut live_rx: tokio::sync::mpsc::Receiver<CapabilityInbound>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Some(CapabilityInbound::Invoke { call_id, .. }) = live_rx.recv().await {
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let _ = gw.handle_capability_frame(
                    &live_sess,
                    CapabilityOutbound::InvokeProgress {
                        call_id: call_id.clone(),
                        message: Some("compiling...".to_owned()),
                    },
                );
            }
            let big = "LINE_DATA_0123456789\n".repeat(10);
            let _ = gw.handle_capability_frame(
                &live_sess,
                CapabilityOutbound::InvokeResult {
                    call_id,
                    parts: vec![Part::text(big)],
                    is_error: false,
                },
            );
        }
    })
}

#[tokio::test]
async fn stage1_exposure_isolates_tools_injects_claims_and_rejects_unauthorized_calls() -> TestResult
{
    let h = TestHarness::new();
    register_test_exposure_groups(&h)?;

    let (session, _rx) = h.connect_channel("cli:a", "cli", "tok-a")?;
    send_text_frame(&h, &session, "k1", "start mc").await?;

    // Foreground tries hallucinating a Bot-only tool (`minecraft__mine`), gets unauthorized error,
    // then spawns a Bot properly.
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("bad_1", "minecraft__mine", json!({}))),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "sp_1",
            "spawn",
            json!({
                "name": "mc-bot",
                "role": "Minecraft builder",
                "message": "mine 1 block"
            }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("spawned")));
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("b_1", "minecraft__mine", json!({}))),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("mined")));

    h.kernel.step().await?;
    h.wait_until_bots_idle().await;

    let reqs = h.oracle.recorded_requests();
    let fg_first = reqs
        .iter()
        .find(|r| r.model == "foreground")
        .ok_or("missing fg req")?;
    assert!(
        fg_first
            .capability_names
            .contains(&"ui-prefs__theme".to_owned())
    );
    assert!(fg_first.capability_names.contains(&"spawn".to_owned()));
    assert!(fg_first.capability_names.contains(&"send".to_owned()));
    assert!(
        !fg_first
            .capability_names
            .contains(&"minecraft__mine".to_owned())
    );

    let fg_sys = concat_parts_text(&fg_first.system);
    assert!(fg_sys.contains("minecraft"));
    assert!(fg_sys.contains("3D voxel building and mining"));
    assert!(!fg_sys.contains("Always check inventory before mining."));

    // Second Foreground step saw `is_error: true` on the unauthorized `minecraft__mine` call.
    let fg_second = reqs
        .iter()
        .filter(|r| r.model == "foreground")
        .nth(1)
        .ok_or("missing fg step 2")?;
    assert!(fg_second.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, is_error: true, .. } if call_id == "bad_1"
    )));

    let bot_first = reqs
        .iter()
        .find(|r| r.model == "bot")
        .ok_or("missing bot req")?;
    assert!(
        bot_first
            .capability_names
            .contains(&"minecraft__mine".to_owned())
    );
    assert!(bot_first.capability_names.contains(&"talk".to_owned()));
    assert!(!bot_first.capability_names.contains(&"send".to_owned()));
    assert!(
        !bot_first
            .capability_names
            .contains(&"ui-prefs__theme".to_owned())
    );
    let bot_sys = concat_parts_text(&bot_first.system);
    assert!(bot_sys.contains("Always check inventory before mining."));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_epoch_superseding_heartbeat_progress_and_blob_offload_work() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.bot = BotConfig {
        capability_idle_timeout: Duration::from_millis(60),
        max_inline_result_bytes: 64,
        ..BotConfig::default()
    };
    let h = Arc::new(TestHarness::with_config(cfg));

    let node_id = SourceId::new("node:lab")?;
    let node_src = Source::new(node_id.clone(), "node");
    h.kernel.gateway().set_bootstrap_token(
        "tok-node",
        kernel::gateway::TokenPolicy::capability_only(node_id),
    );

    let group = CapabilityGroup {
        name: "shell".to_owned(),
        exposure: CapabilityExposure::Both,
        claim: Some("Remote lab shell".to_owned()),
        instructions: None,
        entries: vec![simple_spec("exec")],
    };
    let (stale_sess, _stale_rx) =
        h.kernel
            .gateway()
            .connect_capability("tok-node", &node_src, vec![group.clone()])?;
    let (live_sess, live_rx) =
        h.kernel
            .gateway()
            .connect_capability("tok-node", &node_src, vec![group])?;
    // Dropping stale epoch session must NOT unregister `node_lab_shell__exec` owned by `live_sess`.
    stale_sess.disconnect();
    assert!(
        h.kernel
            .capabilities()
            .online_capabilities()
            .iter()
            .any(|s| s.name == "node_lab_shell__exec")
    );

    let worker = spawn_remote_shell_worker(Arc::clone(h.kernel.gateway()), live_sess, live_rx);

    let (session, _rx) = h.connect_channel("cli:a", "cli", "tok-a")?;
    send_text_frame(&h, &session, "k1", "run build").await?;

    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("c1", "node_lab_shell__exec", json!({}))),
    );
    // Step 2 inspects the offloaded Blob ID from Step 1's preview notice and calls `read_blob`.
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let notice = ctx
                .items
                .iter()
                .rev()
                .find_map(|i| match i {
                    EventKind::CapabilityResult { parts, .. } => Some(concat_parts_text(parts)),
                    _ => None,
                })
                .unwrap_or_default();
            let blob_id = notice
                .split("ephemeral blob id=")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or("missing")
                .to_owned();
            call_turn(
                "c2",
                "read_blob",
                json!({ "id": blob_id, "offset": 0, "limit": 20 }),
            )
        })),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("inspected")));

    h.kernel.step().await?;
    worker.await?;

    let reqs = h.oracle.recorded_requests();
    let final_req = reqs.last().ok_or("missing final req")?;
    let read_out = final_req
        .items
        .iter()
        .rev()
        .find_map(|i| match i {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
            } if call_id == "c2" => Some(concat_parts_text(parts)),
            _ => None,
        })
        .ok_or("missing read_blob output")?;
    assert!(read_out.contains("LINE_DATA_0123456789"));
    Ok(())
}
