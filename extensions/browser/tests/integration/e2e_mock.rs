// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full Extension Plane E2E integration tests using loopback `GatewayServer` + real `/v1/blobs`
//! + real `BeforeInfer` hook + real `Signal::BotStatusChanged` reaping + `BrowserControlClient`.

use std::time::{Duration, Instant};

use bytes::Bytes;
use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_browser::BrowserControlClient;
use om_ext_browser::contract::{
    BrowserHandoffControlRequest, BrowserProfileRequest, BrowserStateDeleteRequest,
    BrowserStateRequest, BrowserTabListRequest, CredentialDeleteRequest, CredentialSetRequest,
    DEFAULT_BROWSER_CONTROL_NAMESPACE, DEFAULT_BROWSER_GROUP, TOOL_ACT, TOOL_DOWNLOAD,
    TOOL_HANDOFF, TOOL_INSPECT, TOOL_OPEN, TOOL_SNAPSHOT,
};
use proto::BlobId;
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::event::{BlobData, EventKind, Part};
use serde_json::json;
use storage::StorageBundle;
use tempfile::tempdir;

use crate::harness::{
    E2eMockBackend, LiveGateway, RecordingOracle, TINY_JPEG, TestResult, build_mock_manager,
    build_mock_manager_with_namespace, mount_browser_manager, mount_browser_node,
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

    let ext_source = proto::SourceId::new("ext:browser")?;
    let cap_open = encode_remote_capability_name(&ext_source, DEFAULT_BROWSER_GROUP, TOOL_OPEN);
    let cap_snap = encode_remote_capability_name(&ext_source, DEFAULT_BROWSER_GROUP, TOOL_SNAPSHOT);
    let cap_act = encode_remote_capability_name(&ext_source, DEFAULT_BROWSER_GROUP, TOOL_ACT);
    let cap_dl = encode_remote_capability_name(&ext_source, DEFAULT_BROWSER_GROUP, TOOL_DOWNLOAD);
    let cap_inspect =
        encode_remote_capability_name(&ext_source, DEFAULT_BROWSER_GROUP, TOOL_INSPECT);
    let cap_handoff =
        encode_remote_capability_name(&ext_source, DEFAULT_BROWSER_GROUP, TOOL_HANDOFF);

    // Script a Bot workflow over the real Kernel and ExtensionPlane.
    // Turn 1: open https://github.com/login in persistent profile "work"
    // Turn 2: snapshot(mode="capture") -> attaches real BlobStore JPEG Part::Blob
    //         (also verifies Turn 2's InferRequest received BeforeInfer Zone 3A live tab table!)
    // Turn 3: act with fill_secret + upload_blob
    // Turn 4: download an authenticated CSV and inspect console messages
    // Turn 5: handoff(pause) -> attaches preview screenshot Part::Blob
    // Turn 6: final text response -> Bot transitions to Idle (tab MUST remain open!)
    let oracle = RecordingOracle::new(vec![
        vec![CapabilityCall::new(
            "c1",
            cap_open,
            json!({
                "url": "https://github.com/login",
                "profile": "work"
            }),
        )],
        vec![CapabilityCall::new(
            "c2",
            cap_snap,
            json!({
                "mode": "capture"
            }),
        )],
        vec![CapabilityCall::new(
            "c3",
            cap_act,
            json!({
                "steps": [
                    { "op": "fill_secret", "ref": "e0", "credential": "github_work", "field": "username" },
                    { "op": "fill_secret", "ref": "e1", "credential": "github_work", "field": "password" },
                    { "op": "upload_blob", "blob_id": seed_blob_id.to_string(), "selector": "#file" }
                ],
                "snap_after": "interactive"
            }),
        )],
        vec![
            CapabilityCall::new(
                "c4",
                cap_dl,
                json!({"url": "https://github.com/export.csv"}),
            ),
            CapabilityCall::new(
                "console",
                cap_inspect,
                json!({"kind":"console","filter":"first"}),
            ),
        ],
        vec![CapabilityCall::new(
            "c5",
            cap_handoff,
            json!({
                "action": "pause",
                "reason": "2fa",
                "message": "Complete GitHub 2FA"
            }),
        )],
        Vec::new(),
    ]);

    let gw = LiveGateway::start(oracle, bundle).await?;
    let backend = E2eMockBackend::new();
    let manager = build_mock_manager(tmp.path(), std::sync::Arc::clone(&backend))?;
    let (ext_shutdown, ext_task) =
        mount_browser_manager(&gw, std::sync::Arc::clone(&manager)).await?;

    // 1. Exercise typed Control Plane RPCs via BrowserControlClient.
    let browser = BrowserControlClient::default_namespace(&gw.admin_client);
    let status = browser.status().await?;
    assert!(status.backend_healthy);
    assert_eq!(status.group, DEFAULT_BROWSER_GROUP);
    assert_eq!(status.open_tabs, 0);

    let prof = browser
        .profile_create(&BrowserProfileRequest {
            name: "work".to_owned(),
        })
        .await?;
    assert_eq!(prof.name, "work");
    assert_eq!(browser.profile_list().await?.profiles.len(), 1);

    let cred = browser
        .credential_set(&CredentialSetRequest {
            id: "github_work".to_owned(),
            domains: vec!["github.com".to_owned()],
            username: "octocat".to_owned(),
            password: "super-secret-e2e-password".to_owned(),
            totp_secret: None,
        })
        .await?;
    assert_eq!(cred.id, "github_work");
    assert_eq!(browser.credential_list().await?.credentials.len(), 1);

    // 2. Spawn a real Bot running the workflow over WS /v1/extension and /v1/blobs.
    let bot = gw
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new(
                "browser-researcher",
                "Log in and download report",
            )
            .with_parts(vec![Part::text("Run browser workflow.")]),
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
    let mut found_console = false;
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
                            assert!(
                                text.starts_with("tab_id=")
                                    && text.contains("mode=capture")
                                    && text.contains("<untrusted_web_content url=")
                                    && text.ends_with("</untrusted_web_content>"),
                                "expected raw-body snapshot header + untrusted block: {text}"
                            );
                            found_capture_blob = text
                                .lines()
                                .next()
                                .unwrap_or_default()
                                .split_whitespace()
                                .find_map(|tok| tok.strip_prefix("blob_id="))
                                .map(str::to_owned);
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
            if call_id == "c3" {
                let Some(Part::Text { text }) = parts.first() else {
                    return Err("missing action receipt".into());
                };
                let (metadata, snapshot) = text
                    .split_once("\n\n")
                    .ok_or("expected raw snapshot after receipt")?;
                let receipt: serde_json::Value = serde_json::from_str(metadata)?;
                assert_eq!(receipt["results"][2]["op"], "upload_blob");
                assert!(receipt.get("snapshot").is_none());
                assert!(snapshot.contains("mode=interactive"));
                assert!(snapshot.contains("\n[e0] link \"Docs\"\n"));
                assert!(snapshot.ends_with("</untrusted_web_content>"));
            }
            if call_id == "console" {
                let Some(Part::Text { text }) = parts.first() else {
                    return Err("missing console output".into());
                };
                assert!(text.contains("first line\nsecond line"));
                assert!(!text.contains("unrelated log"));
                assert_eq!(text.matches("</untrusted_web_content>").count(), 1);
                found_console = true;
            }
            if call_id == "c5" {
                found_handoff_blob = parts.iter().any(|p| matches!(p, Part::Blob { .. }));
            }
        }
    }
    assert!(found_console);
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
    let tabs = browser
        .tab_list(&BrowserTabListRequest::default())
        .await?
        .tabs;
    assert_eq!(tabs.len(), 1);
    let tab_id = tabs[0].tab_id.clone();
    assert!(tabs[0].status.is_paused());

    browser
        .state_save(&BrowserStateRequest {
            name: "s1".to_owned(),
            tab_id: tab_id.clone(),
        })
        .await?;
    assert_eq!(browser.state_list().await?.states.len(), 1);
    browser
        .state_load(&BrowserStateRequest {
            name: "s1".to_owned(),
            tab_id: tab_id.clone(),
        })
        .await?;
    browser
        .state_delete(&BrowserStateDeleteRequest {
            name: "s1".to_owned(),
        })
        .await?;

    browser
        .handoff_resume(&BrowserHandoffControlRequest {
            tab_id: tab_id.clone(),
            reason: None,
        })
        .await?;
    let tabs_after_resume = browser
        .tab_list(&BrowserTabListRequest::default())
        .await?
        .tabs;
    assert!(!tabs_after_resume[0].status.is_paused());

    // 7. Closing the Bot emits Signal::BotStatusChanged { status: Closed } -> automatic tab reap!
    gw.kernel.bots().close(&bot.id).await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if backend
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .tabs
                .is_empty()
            {
                break;
            }
            backend.tab_closed.notified().await;
        }
    })
    .await
    .map_err(|_| "BotStatus::Closed did not reap owned tab within 5s")?;
    let rem = browser
        .tab_list(&BrowserTabListRequest::default())
        .await?
        .tabs;
    assert!(
        rem.is_empty(),
        "BotStatus::Closed must reap all tabs owned by the closed Bot"
    );

    // 8. Clean up credential and profile over Control Plane.
    browser
        .credential_delete(&CredentialDeleteRequest {
            id: "github_work".to_owned(),
        })
        .await?;
    browser
        .profile_delete(&BrowserProfileRequest {
            name: "work".to_owned(),
        })
        .await?;

    ext_shutdown.cancel();
    let _ = ext_task.await;
    manager.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_e2e_multi_instance_browser_control_namespaces_and_before_infer()
-> TestResult {
    let tmp = tempdir()?;
    let primary_source = proto::SourceId::new("ext:browser")?;
    let mac_source = proto::SourceId::new("ext:browser-macbook")?;
    let primary_open =
        encode_remote_capability_name(&primary_source, DEFAULT_BROWSER_GROUP, TOOL_OPEN);
    let mac_open = encode_remote_capability_name(&mac_source, DEFAULT_BROWSER_GROUP, TOOL_OPEN);

    // Turn 1: open one tab on each browser node in parallel, then finish Turn 1 to Idle.
    // Turn 2 (triggered by a follow-up `bot.talk`): `BeforeInfer` runs across BOTH extensions
    // and injects both `<browser_tabs open="1">` and `<browser_tabs instance="browser-macbook" open="1">`.
    let oracle = RecordingOracle::new(vec![
        vec![
            CapabilityCall::new(
                "open_primary",
                primary_open,
                json!({ "url": "https://cloud.example.com" }),
            ),
            CapabilityCall::new(
                "open_mac",
                mac_open,
                json!({ "url": "https://laptop.example.com" }),
            ),
        ],
        Vec::new(),
        Vec::new(),
    ]);
    let gw = LiveGateway::start(oracle, StorageBundle::in_memory()).await?;
    let mac_ns = proto::resolve_extension_control_namespace(
        &mac_source,
        None,
        DEFAULT_BROWSER_CONTROL_NAMESPACE,
    )?;
    assert_eq!(mac_ns, "browser-macbook");
    let registered_mac =
        gw.register_browser_node_token("browser-macbook", "tok_ext_browser_mac", Some(&mac_ns))?;
    let registered_cap_only =
        gw.register_browser_node_token("browser-cap-only", "tok_ext_browser_cap", None)?;

    let primary_mgr = build_mock_manager(&tmp.path().join("primary"), E2eMockBackend::new())?;
    let mac_mgr = build_mock_manager_with_namespace(
        &tmp.path().join("mac"),
        E2eMockBackend::new(),
        Some(mac_ns.clone()),
    )?;
    let cap_only_mgr = build_mock_manager_with_namespace(
        &tmp.path().join("cap_only"),
        E2eMockBackend::new(),
        None,
    )?;

    let (p_stop, p_task) = mount_browser_manager(&gw, std::sync::Arc::clone(&primary_mgr)).await?;
    let (m_stop, m_task) = mount_browser_node(
        &gw,
        registered_mac,
        "tok_ext_browser_mac",
        std::sync::Arc::clone(&mac_mgr),
    )
    .await?;
    let (c_stop, c_task) = mount_browser_node(
        &gw,
        registered_cap_only,
        "tok_ext_browser_cap",
        std::sync::Arc::clone(&cap_only_mgr),
    )
    .await?;

    // Both `browser` and `browser-macbook` coexist in `control.list`; `browser-cap-only` does not.
    let services = gw.admin_client.runtime().controls().await?;
    assert!(services.iter().any(|s| s.namespace == "browser"));
    assert!(services.iter().any(|s| s.namespace == "browser-macbook"));
    assert!(!services.iter().any(|s| s.namespace == "browser-cap-only"));

    verify_multi_browser_control_and_before_infer(&gw).await?;

    c_stop.cancel();
    m_stop.cancel();
    p_stop.cancel();
    let _ = tokio::join!(c_task, m_task, p_task);
    cap_only_mgr.shutdown().await;
    mac_mgr.shutdown().await;
    primary_mgr.shutdown().await;
    Ok(())
}

async fn verify_multi_browser_control_and_before_infer(gw: &LiveGateway) -> TestResult {
    let primary_ctrl = BrowserControlClient::default_namespace(&gw.admin_client);
    let mac_ctrl = BrowserControlClient::new(&gw.admin_client, "browser-macbook")?;
    assert_isolated_profiles(&primary_ctrl, &mac_ctrl).await?;

    let bot = gw
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new(
                "multi-browser-bot",
                "Browse across cloud and laptop nodes",
            )
            .with_parts(vec![Part::text("Open tabs on both browser nodes.")]),
        )
        .await?;
    for ev in gw.wait_bot_idle(&bot.id).await? {
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
            ..
        } = ev.kind
        {
            assert!(!is_error, "capability call '{call_id}' failed: {parts:?}");
        }
    }

    // Trigger a genuine Turn 2 so `BeforeInfer` runs with live open tabs on both nodes.
    gw.kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Report status of open tabs.")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let turn2 = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let maybe_ctx = gw
                .oracle
                .contexts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(2)
                .cloned();
            if let Some(ctx) = maybe_ctx {
                return ctx;
            }
            gw.oracle.infer_notify.notified().await;
        }
    })
    .await
    .map_err(|_| "expected Turn 2 InferRequest context within 5s")?;
    assert!(
        turn2.contains(r#"<browser_tabs open=\"1\">"#)
            && turn2.contains("https://cloud.example.com")
            && turn2.contains("</browser_tabs>"),
        "Turn 2 BeforeInfer must include primary browser XML block; got: {turn2}"
    );
    assert!(
        turn2.contains(r#"<browser_tabs instance=\"browser-macbook\" open=\"1\">"#)
            && turn2.contains("https://laptop.example.com"),
        "Turn 2 BeforeInfer must disambiguate browser-macbook XML block; got: {turn2}"
    );

    assert_isolated_handoff(&primary_ctrl, &mac_ctrl).await
}

async fn assert_isolated_profiles(
    primary_ctrl: &BrowserControlClient<'_>,
    mac_ctrl: &BrowserControlClient<'_>,
) -> TestResult {
    primary_ctrl
        .profile_create(&BrowserProfileRequest {
            name: "cloud-work".to_owned(),
        })
        .await?;
    mac_ctrl
        .profile_create(&BrowserProfileRequest {
            name: "mac-personal".to_owned(),
        })
        .await?;
    let primary_profiles: Vec<String> = primary_ctrl
        .profile_list()
        .await?
        .profiles
        .into_iter()
        .map(|p| p.name)
        .collect();
    let mac_profiles: Vec<String> = mac_ctrl
        .profile_list()
        .await?
        .profiles
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(primary_profiles, vec!["cloud-work"]);
    assert_eq!(mac_profiles, vec!["mac-personal"]);
    Ok(())
}

async fn assert_isolated_handoff(
    primary_ctrl: &BrowserControlClient<'_>,
    mac_ctrl: &BrowserControlClient<'_>,
) -> TestResult {
    let mac_tabs = mac_ctrl
        .tab_list(&BrowserTabListRequest::default())
        .await?
        .tabs;
    assert_eq!(mac_tabs.len(), 1);
    assert_eq!(mac_tabs[0].url, "https://laptop.example.com");
    mac_ctrl
        .handoff_pause(&BrowserHandoffControlRequest {
            tab_id: mac_tabs[0].tab_id.clone(),
            reason: Some("2fa".to_owned()),
        })
        .await?;
    assert!(
        mac_ctrl
            .tab_list(&BrowserTabListRequest::default())
            .await?
            .tabs[0]
            .status
            .is_paused()
    );
    assert!(
        !primary_ctrl
            .tab_list(&BrowserTabListRequest::default())
            .await?
            .tabs[0]
            .status
            .is_paused(),
        "pausing tab on browser-macbook must not affect primary browser node"
    );
    Ok(())
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn pinchtab_trusted_cidrs_parse_host_port_rules_and_startup_timeout_kills_wedged_child()
-> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    use om_ext_browser::{BrowserConfig, BrowserManager};

    // 1. Verify `collect_trusted_cidrs` writes whitelisted CIDRs into PinchTab's config.json for
    //    `localhost:3000`, `127.0.0.1:8080`, `[::1]:3000`, port-ranged IPs, and raw CIDRs.
    let tmp_cfg = tempdir()?;
    let fail_bin = tmp_cfg.path().join("fake-pinchtab-exit");
    std::fs::write(&fail_bin, "#!/bin/sh\nexit 1\n")?;
    std::fs::set_permissions(&fail_bin, std::fs::Permissions::from_mode(0o755))?;

    let mut cfg = BrowserConfig::new(tmp_cfg.path().join("data"));
    cfg.pinchtab_bin = fail_bin;
    cfg.allow_internal_hosts = vec![
        "localhost:3000".to_owned(),
        "127.0.0.1:8080".to_owned(),
        "[::1]:3000".to_owned(),
        "10.0.0.5:8000-8080".to_owned(),
        "10.2.0.0/16".to_owned(),
        "oms-workspace:3000".to_owned(),
    ];
    let Err(start_err) = BrowserManager::start(cfg, None).await else {
        return Err("prematurely exiting fake pinchtab must fail startup".into());
    };
    assert!(
        start_err.to_string().contains("exited prematurely"),
        "expected child exit during startup, got: {start_err}"
    );

    let config_json_path = tmp_cfg
        .path()
        .join("data")
        .join("pinchtab")
        .join("config.json");
    let raw_cfg: serde_json::Value = serde_json::from_slice(&std::fs::read(&config_json_path)?)?;
    let trusted: Vec<String> = raw_cfg
        .pointer("/security/trustedResolveCIDRs")
        .and_then(serde_json::Value::as_array)
        .ok_or("missing security.trustedResolveCIDRs in generated pinchtab config.json")?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        trusted,
        vec![
            "10.0.0.5/32".to_owned(),
            "10.2.0.0/16".to_owned(),
            "127.0.0.1/32".to_owned(),
            "::1/128".to_owned(),
        ],
        "host:port internal rules must be parsed via InternalHostRule into PinchTab trustedResolveCIDRs"
    );

    // 2. Verify a wedged PinchTab child that never becomes healthy is killed & cleared on startup timeout.
    let tmp_hang = tempdir()?;
    let hang_bin = tmp_hang.path().join("fake-pinchtab-hang");
    let pid_file = hang_bin.with_extension("pid");
    std::fs::write(
        &hang_bin,
        "#!/bin/sh\nif [ \"$1\" = \"--warmup\" ]; then exit 0; fi\necho $$ > \"$0.pid.tmp\" && mv \"$0.pid.tmp\" \"$0.pid\"\nexec sleep 60\n",
    )?;
    std::fs::set_permissions(&hang_bin, std::fs::Permissions::from_mode(0o755))?;
    // Pre-execute once outside the startup timeout budget so macOS EndpointSecurity/syspolicyd
    // first-exec scanning of freshly written scripts cannot burn the 1s startup_timeout window.
    let warmup = std::process::Command::new(&hang_bin)
        .arg("--warmup")
        .status()?;
    assert!(
        warmup.success(),
        "warmup invocation of fake-pinchtab-hang failed"
    );

    let mut hang_cfg = BrowserConfig::new(tmp_hang.path().join("data"));
    hang_cfg.pinchtab_bin = hang_bin;
    // Keep the wedged startup timeout short (1s) while waiting atomically on `.pid` creation
    // so we prove wedged-child cleanup without adding a 5s unconditional stall per run.
    hang_cfg.startup_timeout = Some(Duration::from_secs(1));

    let Err(err) = BrowserManager::start(hang_cfg, None).await else {
        return Err("expected wedged pinchtab startup to fail with timeout".into());
    };
    assert!(
        err.to_string().contains("did not become healthy"),
        "expected startup timeout error, got: {err}"
    );

    // Confirm the wedged OS process was actually killed and reaped.
    // Read only after startup returns so a spawn failure is reported at its source.
    let wedged_pid = std::fs::read_to_string(pid_file)
        .map_err(|err| format!("wedged child did not record its PID before the timeout: {err}"))?
        .trim()
        .parse::<u32>()?
        .to_string();
    let reap_deadline = Instant::now() + Duration::from_secs(5);
    let mut still_alive = true;
    while Instant::now() < reap_deadline {
        let status = std::process::Command::new("kill")
            .args(["-0", &wedged_pid])
            .status()
            .map_err(|err| format!("could not probe the wedged child: {err}"))?;
        if !status.success() {
            still_alive = false;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !still_alive,
        "wedged pinchtab child PID {wedged_pid} must be killed on startup timeout"
    );
    Ok(())
}
