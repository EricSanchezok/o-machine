// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full Extension Plane E2E integration tests using loopback `GatewayServer` + real `/v1/blobs`
//! + real `BeforeInfer` hook + real `Signal::BotStatusChanged` reaping + `BrowserControlClient`.

use std::time::Duration;

use bytes::Bytes;
use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_browser::client::BrowserControlClient as _;
use om_ext_browser::contract::{
    BrowserHandoffControlRequest, BrowserProfileRequest, BrowserStateDeleteRequest,
    BrowserStateRequest, BrowserTabListRequest, CredentialDeleteRequest, CredentialSetRequest,
    DEFAULT_BROWSER_GROUP, SnapshotResponse, TOOL_ACT, TOOL_DOWNLOAD, TOOL_HANDOFF, TOOL_OPEN,
    TOOL_SNAPSHOT,
};
use proto::BlobId;
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::event::{BlobData, EventKind, Part};
use serde_json::json;
use storage::StorageBundle;
use tempfile::tempdir;

use crate::harness::{
    E2eMockBackend, LiveGateway, RecordingOracle, TINY_JPEG, TestResult, build_mock_manager,
    mount_browser_manager,
};

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn extension_plane_e2e_capabilities_blobs_before_infer_control_and_reaping() -> TestResult {
    let tmp = tempdir()?;
    let bundle = StorageBundle::in_memory();

    // Seed a real BlobStore object that the Bot will upload via `act(op="upload_blob")`.
    let seed_blob_id = bundle
        .blobs
        .put(BlobData::new(
            "text/plain",
            Some("hello.txt".to_owned()),
            Bytes::from_static(b"uploaded via blob store"),
        ))
        .await?;

    let ext_source = proto::SourceId::new("node:browser")?;
    let cap_open = encode_remote_capability_name(&ext_source, DEFAULT_BROWSER_GROUP, TOOL_OPEN);
    let cap_snap = encode_remote_capability_name(&ext_source, DEFAULT_BROWSER_GROUP, TOOL_SNAPSHOT);
    let cap_act = encode_remote_capability_name(&ext_source, DEFAULT_BROWSER_GROUP, TOOL_ACT);
    let cap_dl = encode_remote_capability_name(&ext_source, DEFAULT_BROWSER_GROUP, TOOL_DOWNLOAD);
    let cap_handoff =
        encode_remote_capability_name(&ext_source, DEFAULT_BROWSER_GROUP, TOOL_HANDOFF);

    // Script a full 5-turn Bot workflow over real Kernel + ExtensionPlane:
    // Turn 1: open https://github.com/login in persistent profile "work"
    // Turn 2: snapshot(mode="capture") -> attaches real BlobStore JPEG Part::Blob
    //         (also verifies Turn 2's InferRequest received BeforeInfer Zone 3A live tab table!)
    // Turn 3: act with fill_secret + upload_blob
    // Turn 4: download authenticated CSV into BlobStore
    // Turn 5: handoff(pause) -> attaches preview screenshot Part::Blob
    // Turn 6: final text response -> Bot transitions to Idle (tab MUST remain open!)
    let oracle = RecordingOracle::new(vec![
        vec![CapabilityCall {
            call_id: "c1".to_owned(),
            name: cap_open,
            args: json!({
                "url": "https://github.com/login",
                "profile": "work"
            }),
        }],
        vec![CapabilityCall {
            call_id: "c2".to_owned(),
            name: cap_snap,
            args: json!({
                "mode": "capture"
            }),
        }],
        vec![CapabilityCall {
            call_id: "c3".to_owned(),
            name: cap_act,
            args: json!({
                "steps": [
                    { "op": "fill_secret", "ref": "e0", "credential": "github_work", "field": "username" },
                    { "op": "fill_secret", "ref": "e1", "credential": "github_work", "field": "password" },
                    { "op": "upload_blob", "blob_id": seed_blob_id.to_string(), "selector": "#file" }
                ]
            }),
        }],
        vec![CapabilityCall {
            call_id: "c4".to_owned(),
            name: cap_dl,
            args: json!({
                "url": "https://github.com/export.csv"
            }),
        }],
        vec![CapabilityCall {
            call_id: "c5".to_owned(),
            name: cap_handoff,
            args: json!({
                "action": "pause",
                "reason": "2fa",
                "message": "Complete GitHub 2FA"
            }),
        }],
        Vec::new(),
    ]);

    let gw = LiveGateway::start(oracle, bundle).await?;
    let backend = E2eMockBackend::new();
    let manager = build_mock_manager(tmp.path(), std::sync::Arc::clone(&backend))?;
    let (ext_shutdown, ext_task) =
        mount_browser_manager(&gw, std::sync::Arc::clone(&manager)).await?;

    // 1. Exercise typed Control Plane RPCs via BrowserControlClient.
    let status = gw.admin_client.browser_status().await?;
    assert!(status.backend_healthy);
    assert_eq!(status.group, DEFAULT_BROWSER_GROUP);
    assert_eq!(status.open_tabs, 0);

    let prof = gw
        .admin_client
        .browser_profile_create(&BrowserProfileRequest {
            name: "work".to_owned(),
        })
        .await?;
    assert_eq!(prof.name, "work");
    assert_eq!(
        gw.admin_client.browser_profile_list().await?.profiles.len(),
        1
    );

    let cred = gw
        .admin_client
        .browser_credential_set(&CredentialSetRequest {
            id: "github_work".to_owned(),
            domains: vec!["github.com".to_owned()],
            username: "octocat".to_owned(),
            password: "super-secret-e2e-password".to_owned(),
            totp_secret: None,
        })
        .await?;
    assert_eq!(cred.id, "github_work");
    assert_eq!(
        gw.admin_client
            .browser_credential_list()
            .await?
            .credentials
            .len(),
        1
    );

    // 2. Spawn real Bot running the 5-step workflow over WS /v1/extension + /v1/blobs.
    let bot = gw
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            "browser-researcher".to_owned(),
            "Log in and download report".to_owned(),
            None,
            Some(vec![Part::text("Run browser workflow.")]),
            None,
        )
        .await?;
    let events = gw.wait_bot_idle(&bot.id).await?;

    // 3. Assert zero secret leakage across the entire persisted Bot event tape!
    let tape_dump = format!("{events:?}");
    assert!(!tape_dump.contains("super-secret-e2e-password"));
    assert!(!tape_dump.contains("octocat"));

    // 4. Assert snapshot(capture) uploaded real JPEG into BlobStore and attached Part::Blob.
    let mut found_capture_blob = None;
    let mut found_handoff_blob = false;
    for ev in &events {
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
            ..
        } = &ev.kind
        {
            assert!(
                !is_error,
                "capability call '{call_id}' returned error: {parts:?}"
            );
            if call_id == "c2" {
                let mut saw_part_blob = false;
                for p in parts {
                    match p {
                        Part::Text { text } => {
                            let snap: SnapshotResponse = serde_json::from_str(text)?;
                            found_capture_blob = snap.blob_id;
                        }
                        Part::Blob { mime, .. } => {
                            assert_eq!(mime, "image/jpeg");
                            saw_part_blob = true;
                        }
                        Part::Data { .. } => {}
                    }
                }
                assert!(saw_part_blob, "capture must attach Part::Blob");
            }
            if call_id == "c5" {
                found_handoff_blob = parts.iter().any(|p| matches!(p, Part::Blob { .. }));
            }
        }
    }
    let cap_blob_id = BlobId::new(
        found_capture_blob
            .as_deref()
            .ok_or("missing capture blob_id")?,
    )?;
    assert_eq!(
        gw.bundle.blobs.get(&cap_blob_id).await?.bytes.as_ref(),
        TINY_JPEG
    );
    assert!(
        found_handoff_blob,
        "handoff(pause) should attach preview screenshot"
    );

    // 5. Assert BeforeInfer Zone 3A hook fired cleanly:
    //    - Turn 1 (0 tabs open): NO browser tab section injected
    //    - Turn 2+ (after `open`): live tab URL `https://github.com/login` injected into Zone 3A!
    let contexts = gw
        .oracle
        .contexts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(contexts.len() >= 2);
    assert!(
        !contexts[0].contains("https://github.com/login"),
        "turn 1 should not inject browser tabs when 0 tabs are open"
    );
    assert!(
        contexts[1].contains("https://github.com/login"),
        "turn 2 must receive live owned-tab context via BeforeInfer Zone 3A hook"
    );

    // 6. Control Plane sees the live paused tab & can save/load/delete encrypted state + resume.
    let tabs = gw
        .admin_client
        .browser_tab_list(&BrowserTabListRequest::default())
        .await?
        .tabs;
    assert_eq!(tabs.len(), 1);
    let tab_id = tabs[0].tab_id.clone();
    assert!(tabs[0].status.is_paused());

    gw.admin_client
        .browser_state_save(&BrowserStateRequest {
            name: "s1".to_owned(),
            tab_id: tab_id.clone(),
        })
        .await?;
    assert_eq!(gw.admin_client.browser_state_list().await?.states.len(), 1);
    gw.admin_client
        .browser_state_load(&BrowserStateRequest {
            name: "s1".to_owned(),
            tab_id: tab_id.clone(),
        })
        .await?;
    gw.admin_client
        .browser_state_delete(&BrowserStateDeleteRequest {
            name: "s1".to_owned(),
        })
        .await?;

    gw.admin_client
        .browser_handoff_resume(&BrowserHandoffControlRequest {
            tab_id: tab_id.clone(),
            reason: None,
        })
        .await?;
    let tabs_after_resume = gw
        .admin_client
        .browser_tab_list(&BrowserTabListRequest::default())
        .await?
        .tabs;
    assert!(!tabs_after_resume[0].status.is_paused());

    // 7. Closing the Bot emits Signal::BotStatusChanged { status: Closed } -> automatic tab reap!
    gw.kernel.bots().close(&bot.id).await?;
    let mut reaped = false;
    for _ in 0..100 {
        let rem = gw
            .admin_client
            .browser_tab_list(&BrowserTabListRequest::default())
            .await?
            .tabs;
        if rem.is_empty() {
            reaped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        reaped,
        "BotStatus::Closed must reap all tabs owned by the closed Bot"
    );

    // 8. Clean up credential and profile over Control Plane.
    gw.admin_client
        .browser_credential_delete(&CredentialDeleteRequest {
            id: "github_work".to_owned(),
        })
        .await?;
    gw.admin_client
        .browser_profile_delete(&BrowserProfileRequest {
            name: "work".to_owned(),
        })
        .await?;

    ext_shutdown.cancel();
    let _ = ext_task.await;
    manager.shutdown().await;
    Ok(())
}
