// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end Capability Plane tests: remote node `Register`, Foreground tool dispatch,
//! `InvokeProgress` Heartbeat, `InvokeResult`, wrong-plane rejection, and monotonic `epoch` takeover.

use std::time::Duration;

use gateway::GatewayError;
use proto::SourceId;
use proto::capability::{CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{EventKind, Part, Priority, Source};
use proto::wire::{CapabilityServerFrame, DataServerFrame, StreamFrame};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    GatewayTestRig, ScriptedStep, TOKEN_CAPABILITY, TOKEN_DATA, call_turn, text_turn, timeout_op,
};

fn mac_capability_groups() -> Vec<CapabilityGroup> {
    vec![CapabilityGroup {
        name: "mac_tools".to_owned(),
        exposure: CapabilityExposure::Both,
        claim: Some("Run local commands on MacBook".to_owned()),
        instructions: None,
        entries: vec![CapabilitySpec {
            name: "run_local".to_owned(),
            description: "Execute a local MacBook check".to_owned(),
            params_schema: json!({
                "type": "object",
                "properties": { "cmd": { "type": "string" } }
            }),
            locks: vec!["mac:shell".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
        }],
    }]
}

async fn wait_capability_session_online(rig: &GatewayTestRig) -> TestResult {
    let probe = rig.client(TOKEN_DATA)?;
    for _ in 0..50 {
        if probe.healthz().await?.active_capability_sessions >= 1 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("timed out waiting for capability session registration".into())
}

#[tokio::test]
async fn capability_plane_remote_invoke_and_heartbeat() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let node_source = Source::new(SourceId::new("node:macbook")?, "node");

    let node_client = rig.client(TOKEN_CAPABILITY)?;
    let mut node_conn = node_client
        .connect_capability(node_source, mac_capability_groups())
        .await?;
    wait_capability_session_online(&rig).await?;

    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c-remote-1",
        "node_macbook_mac_tools__run_local",
        json!({ "cmd": "uname" }),
    )));
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "s-remote-1",
        "send",
        json!({
            "target": "cli:alice",
            "parts": [{ "type": "text", "text": "mac-run-finished" }]
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let data_client = rig.client(TOKEN_DATA)?;
    let mut data_conn = data_client.connect_data("cli").await?;
    data_conn
        .send(
            "idem-cap-1",
            Source::new(SourceId::new("cli:alice")?, "cli"),
            vec![Part::text("check macbook")],
            Priority::High,
        )
        .await?;

    let Some(inbound) = timeout_op("capability invoke", node_conn.recv()).await? else {
        return Err("node_conn closed before invoke".into());
    };
    let CapabilityServerFrame::Invoke {
        call_id,
        group,
        name,
        args,
    } = inbound?
    else {
        return Err("expected CapabilityServerFrame::Invoke".into());
    };
    assert_eq!(group, "mac_tools");
    assert_eq!(name, "run_local");
    assert_eq!(args["cmd"], json!("uname"));

    node_conn
        .send_progress(&call_id, Some("running uname...".to_owned()))
        .await?;
    node_conn
        .send_result(&call_id, vec![Part::text("Darwin arm64")], false)
        .await?;

    drain_until_turn_end(
        &mut data_conn,
        Some("Darwin arm64"),
        Some("mac-run-finished"),
    )
    .await?;

    node_conn.close().await;
    data_conn.close().await;
    Ok(())
}

#[tokio::test]
async fn capability_plane_wrong_plane_rejected_and_epoch_takeover_succeeds() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let node_source = Source::new(SourceId::new("node:macbook")?, "node");

    // 1. Wrong-plane token (`TOKEN_DATA`) is rejected with 403 Forbidden pre-upgrade.
    let data_client = rig.client(TOKEN_DATA)?;
    let forbidden = data_client
        .connect_capability(node_source.clone(), mac_capability_groups())
        .await;
    assert!(matches!(forbidden, Err(GatewayError::Forbidden(_))));

    // 2. First connection registers; second connection with same SourceId takes over via epoch.
    let node_client = rig.client(TOKEN_CAPABILITY)?;
    let node_conn1 = node_client
        .connect_capability(node_source.clone(), mac_capability_groups())
        .await?;
    wait_capability_session_online(&rig).await?;

    let mut node_conn2 = node_client
        .connect_capability(node_source, mac_capability_groups())
        .await?;
    tokio::time::sleep(Duration::from_millis(50)).await;

    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c-remote-2",
        "node_macbook_mac_tools__run_local",
        json!({ "cmd": "uptime" }),
    )));
    rig.oracle
        .push(ScriptedStep::turn(text_turn("takeover-done")));

    let mut data_conn = data_client.connect_data("cli").await?;
    data_conn
        .send(
            "idem-cap-2",
            Source::new(SourceId::new("cli:alice")?, "cli"),
            vec![Part::text("check uptime")],
            Priority::High,
        )
        .await?;

    let Some(inbound2) = timeout_op("takeover invoke", node_conn2.recv()).await? else {
        return Err("node_conn2 closed before invoke".into());
    };
    let CapabilityServerFrame::Invoke { call_id: cid2, .. } = inbound2? else {
        return Err("expected Invoke on node_conn2".into());
    };
    node_conn2
        .send_result(&cid2, vec![Part::text("up 42 days")], false)
        .await?;

    drain_until_turn_end(&mut data_conn, Some("up 42 days"), None).await?;

    node_conn1.close().await;
    node_conn2.close().await;
    data_conn.close().await;
    Ok(())
}

async fn drain_until_turn_end(
    data_conn: &mut gateway::DataConnection,
    expected_tool_text: Option<&str>,
    expected_outbound_text: Option<&str>,
) -> TestResult {
    let mut saw_tool = expected_tool_text.is_none();
    let mut saw_outbound = expected_outbound_text.is_none();
    loop {
        let Some(frame) = timeout_op("data frame", data_conn.recv()).await? else {
            return Err("data_conn closed before StreamFrame::End".into());
        };
        match frame? {
            DataServerFrame::Stream {
                frame:
                    StreamFrame::CapabilityResult {
                        parts, is_error, ..
                    },
                ..
            } => {
                assert!(!is_error);
                if expected_tool_text.is_some()
                    && parts.first().and_then(Part::as_text) == expected_tool_text
                {
                    saw_tool = true;
                }
            }
            DataServerFrame::Event { event } => {
                if let EventKind::Assistant(turn) = event.kind
                    && expected_outbound_text.is_some()
                    && turn.parts.first().and_then(Part::as_text) == expected_outbound_text
                {
                    saw_outbound = true;
                }
            }
            DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            } => break,
            _ => {}
        }
    }
    assert!(
        saw_tool,
        "missing expected tool result {expected_tool_text:?}"
    );
    assert!(
        saw_outbound,
        "missing expected outbound event {expected_outbound_text:?}"
    );
    Ok(())
}
