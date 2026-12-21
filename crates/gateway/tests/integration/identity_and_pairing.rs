// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for cryptographic identity (`GET /v1/identity`), mutable signed
//! profiles, Device-A → Device-B single-use QR pairing (`pair.create` / `POST /v1/pair/redeem`),
//! MITM rejection, concurrent double-redeem defense, and multi-endpoint automatic failover.

use gateway::{ClientConfig, CreatePairingRequest, GatewayError, OMachineClient, PairOptions};
use proto::event::{EventKind, Part, Priority, StreamFrame};
use proto::identity::{FieldPatch, IdentityProfilePatch};
use proto::wire::DataServerFrame;
use proto::{MachineId, PlaneAccess, SourceId};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    GatewayTestRig, ScriptedStep, TOKEN_CONTROL, TOKEN_DATA, TOKEN_FULL, call_turn, text_turn,
    timeout_op,
};

#[tokio::test]
async fn device_a_issues_qr_ticket_and_device_b_pairs_verifies_and_chats() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let device_a = rig.client(TOKEN_FULL)?;

    // 1. Device A creates a pinned Data-Plane-only pairing ticket for a restricted phone bridge.
    let mut req = CreatePairingRequest::data_only(Some(SourceId::new("mobile:iphone16")?));
    req.label = Some("Eric's iPhone 16".to_owned());
    let created = device_a.pairing().create(&req).await?;
    assert!(created.uri.starts_with(proto::pairing::PAIRING_URI_PREFIX));
    let debug = format!("{created:?}");
    assert!(!debug.contains(&created.uri));
    assert!(!debug.contains(&created.ticket.code));
    assert_eq!(
        created.summary.source_id.as_ref().map(SourceId::as_str),
        Some("mobile:iphone16")
    );

    let active_list = device_a.pairing().list().await?;
    assert_eq!(active_list.len(), 1);
    assert_eq!(active_list[0].ticket_id, created.summary.ticket_id);

    // 2. Device B redeems QR URI -> pinned source_id is enforced even if client requests another;
    //    device_label persists in TokenStore and shows up in `tokens().list()`.
    let paired = OMachineClient::pair_from_uri(
        &created.uri,
        PairOptions {
            device_label: Some("iPhone 16".to_owned()),
            device_kind: Some("ios".to_owned()),
            source_id: Some(SourceId::new("ios:attempt-override")?),
            ..PairOptions::default()
        },
    )
    .await?;
    assert_eq!(paired.source_id.as_str(), "mobile:iphone16");
    assert_eq!(paired.label.as_deref(), Some("iPhone 16"));
    assert_eq!(paired.planes, PlaneAccess::DATA_ONLY);
    let persisted_tokens = device_a.tokens().list().await?;
    assert!(
        persisted_tokens
            .iter()
            .any(|t| t.id == paired.token_id && t.policy.label.as_deref() == Some("iPhone 16"))
    );
    assert_eq!(
        Some(paired.machine_id.clone()),
        rig.kernel.gateway().machine_id()
    );

    // Ticket is consumed and gone from active list.
    let active_tickets = device_a.pairing().list().await?;
    assert!(
        active_tickets.is_empty(),
        "expected consumed ticket absent: {active_tickets:?}"
    );

    // 3. Device B enforces least-privilege: cannot invoke Control Plane RPCs.
    let forbidden = paired.client.control("status", json!({})).await;
    assert!(matches!(forbidden, Err(GatewayError::Forbidden(_))));

    // 4. Device B chats over Data Plane with its independent device token.
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "s-pair-1",
        "send",
        json!({
            "target": "mobile:iphone16",
            "text": "welcome-iphone"
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let mut conn = paired.client.connect_data("mobile").await?;
    conn.send(
        "idem-pair-1",
        vec![Part::text("hello from phone")],
        Priority::High,
    )
    .await?;

    let mut saw_reply = false;
    loop {
        let Some(frame) = timeout_op("paired device frame", conn.recv()).await? else {
            return Err("paired DataConnection closed early".into());
        };
        match frame? {
            DataServerFrame::Event { event } => {
                if let EventKind::Assistant(turn) = event.kind
                    && turn.parts.first().and_then(Part::as_text) == Some("welcome-iphone")
                {
                    saw_reply = true;
                }
            }
            DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            } => break,
            _ => {}
        }
    }
    assert!(saw_reply);
    conn.close().await;

    // 5. Device A revokes Device B's token independently -> Device B immediately blocked!
    let revoke_resp = device_a
        .control("token.revoke", json!({ "id": paired.token_id }))
        .await?;
    assert!(revoke_resp.ok);
    let after_revoke = paired.client.connect_data("mobile").await;
    assert!(matches!(after_revoke, Err(GatewayError::Unauthorized(_))));
    Ok(())
}

#[tokio::test]
async fn pairing_blocks_concurrent_double_redeem_revocation_and_mitm_id_mismatch() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_FULL)?;

    // 1. Concurrent double-redeem of identical single-use ticket: strictly 1 succeeds, 1 fails 401.
    let created = admin
        .pairing()
        .create(&CreatePairingRequest::data_only(Some(SourceId::new(
            "cli:race",
        )?)))
        .await?;
    let (r1, r2) = tokio::join!(
        OMachineClient::pair(&created.ticket, PairOptions::default()),
        OMachineClient::pair(&created.ticket, PairOptions::default()),
    );
    let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
    let unauth_count = usize::from(matches!(r1, Err(GatewayError::Unauthorized(_))))
        + usize::from(matches!(r2, Err(GatewayError::Unauthorized(_))));
    assert_eq!(ok_count, 1, "exactly one concurrent redeem may succeed");
    assert_eq!(unauth_count, 1, "second concurrent redeem must fail 401");

    // 2. Revoked ticket cannot be redeemed.
    let to_revoke = admin
        .pairing()
        .create(&CreatePairingRequest::data_only(Some(SourceId::new(
            "cli:rev",
        )?)))
        .await?;
    assert!(admin.pairing().revoke(&to_revoke.summary.ticket_id).await?);
    let rev_res = OMachineClient::pair(&to_revoke.ticket, PairOptions::default()).await;
    assert!(matches!(rev_res, Err(GatewayError::Unauthorized(_))));

    // 3. Tampered `machine_id` (MITM simulation) fails with IdentityMismatch!
    let mitm_created = admin
        .pairing()
        .create(&CreatePairingRequest::data_only(Some(SourceId::new(
            "cli:mitm",
        )?)))
        .await?;
    let mut tampered = mitm_created.ticket;
    tampered.machine_id = MachineId::from_sha256_bytes(&[0xFF_u8; 32]);
    let mitm_res = OMachineClient::pair(&tampered, PairOptions::default()).await;
    assert!(
        matches!(mitm_res, Err(GatewayError::IdentityMismatch { .. })),
        "expected IdentityMismatch, got {mitm_res:?}"
    );

    // 4. Open peer pairing derives unique `<kind>:<slug>` source_ids with collision suffix `-2`
    //    and grants symmetric full three-plane access.
    let open_1 = admin
        .pairing()
        .create(&CreatePairingRequest::full_peer())
        .await?;
    assert_eq!(open_1.summary.source_id, None);
    let peer_1 = OMachineClient::pair_from_uri(
        &open_1.uri,
        PairOptions::for_surface("cli", Some("Eric's MacBook".to_owned())),
    )
    .await?;
    assert_eq!(peer_1.source_id.as_str(), "cli:erics-macbook");
    assert_eq!(peer_1.label.as_deref(), Some("Eric's MacBook"));
    assert_eq!(peer_1.planes, PlaneAccess::FULL);

    let open_2 = peer_1
        .client
        .pairing()
        .create(&CreatePairingRequest::full_peer())
        .await?;
    let peer_2 = OMachineClient::pair_from_uri(
        &open_2.uri,
        PairOptions::for_surface("cli", Some("Eric's MacBook".to_owned())),
    )
    .await?;
    assert_eq!(peer_2.source_id.as_str(), "cli:erics-macbook-2");
    Ok(())
}

#[tokio::test]
async fn mutable_signed_profile_and_multi_endpoint_failover_work_end_to_end() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    let initial = admin.identity().fetch(true).await?;
    assert_eq!(initial.profile.profile.version, 1);
    assert_eq!(
        initial.profile.profile.display_name.as_deref(),
        Some("Test O-Machine")
    );
    assert_eq!(
        initial.profile.profile.handle.as_deref(),
        Some("test.local")
    );

    // 1. Update display_name, clear handle, and add secondary advertised endpoint -> re-signed v2!
    let updated = admin
        .identity()
        .update_profile(&IdentityProfilePatch {
            display_name: FieldPatch::Set("Emily Home".to_owned()),
            handle: FieldPatch::Clear,
            endpoints: Some(vec![
                rig.base_url.clone(),
                "https://emily.example.com".to_owned(),
            ]),
        })
        .await?;
    assert_eq!(updated.profile.version, 2);
    assert_eq!(updated.profile.display_name.as_deref(), Some("Emily Home"));
    assert_eq!(updated.profile.handle, None);

    // Public `GET /v1/identity?nonce=...` verifies updated v2 profile offline with live challenge!
    let verified = admin.identity().fetch(true).await?;
    assert_eq!(verified.profile.profile.version, 2);
    assert_eq!(
        verified.profile.profile.display_name.as_deref(),
        Some("Emily Home")
    );
    assert_eq!(verified.profile.profile.handle, None);

    // 2. Multi-endpoint failover: primary dead port fails over automatically to live endpoint!
    let mut multi_cfg = ClientConfig::with_endpoints(
        vec!["http://127.0.0.1:1".to_owned(), rig.base_url.clone()],
        TOKEN_CONTROL,
    );
    multi_cfg.expected_machine_id = Some(initial.machine_id.clone());
    let multi = OMachineClient::new(multi_cfg)?;
    let health = multi.healthz().await?;
    assert_eq!(health.status, "ok");
    assert_eq!(health.machine_id, Some(initial.machine_id));
    assert_eq!(
        multi.status().await?.platform.as_deref(),
        Some(proto::current_platform_target().as_str())
    );
    assert_eq!(multi.active_endpoint(), rig.base_url);
    Ok(())
}

async fn read_http_head(stream: &mut tokio::net::TcpStream) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;

    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    while buf.len() < 8 * 1024 {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    Ok(buf)
}

#[tokio::test]
async fn pinned_machine_id_blocks_imposter_before_token_send_and_fails_over() -> TestResult {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::TcpListener;

    let rig = GatewayTestRig::start().await?;
    let real_id = rig.client(TOKEN_CONTROL)?.identity().fetch(false).await?;
    let imposter = kernel::identity::generate_identity(
        1_700_000_000_000,
        Some("Imposter".to_owned()),
        None,
        vec![],
    );
    let imposter_health = serde_json::json!({
        "status": "ok",
        "machine_id": imposter.log.machine_id,
    })
    .to_string();
    let imposter_mid = imposter.log.machine_id.to_string();

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let rogue_url = format!("http://{}", listener.local_addr()?);
    let saw_auth_header = Arc::new(AtomicBool::new(false));
    let saw_auth_clone = Arc::clone(&saw_auth_header);
    let rogue_task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let buf = read_http_head(&mut sock).await.unwrap_or_default();
            let req_text = String::from_utf8_lossy(&buf).to_ascii_lowercase();
            if req_text.contains("authorization:") {
                saw_auth_clone.store(true, Ordering::SeqCst);
            }
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nx-o-machine-id: {imposter_mid}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                imposter_health.len(),
                imposter_health
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    // 1. Single-endpoint pinned client MUST reject the imposter BEFORE sending Bearer token.
    let mut single_cfg = ClientConfig::new(&rogue_url, TOKEN_CONTROL);
    single_cfg.expected_machine_id = Some(real_id.machine_id.clone());
    let single = OMachineClient::new(single_cfg)?;
    let err = single
        .status()
        .await
        .err()
        .ok_or("expected IdentityMismatch on imposter single endpoint")?;
    assert!(matches!(
        err,
        gateway::GatewayError::IdentityMismatch { .. }
    ));
    assert!(
        !saw_auth_header.load(Ordering::SeqCst),
        "client MUST NOT transmit Bearer token to an imposter endpoint"
    );

    // 2. Multi-endpoint pinned client fails over past imposter onto the authentic server across HTTP + WS.
    let mut multi_cfg =
        ClientConfig::with_endpoints(vec![rogue_url.clone(), rig.base_url.clone()], TOKEN_DATA);
    multi_cfg.expected_machine_id = Some(real_id.machine_id.clone());
    let multi_data = OMachineClient::new(multi_cfg)?;
    let conn = multi_data.connect_data("cli").await?;
    conn.close().await;
    assert_eq!(multi_data.active_endpoint(), rig.base_url);
    assert!(!saw_auth_header.load(Ordering::SeqCst));

    let mut ctrl_cfg =
        ClientConfig::with_endpoints(vec![rogue_url, rig.base_url.clone()], TOKEN_CONTROL);
    ctrl_cfg.expected_machine_id = Some(real_id.machine_id.clone());
    let multi_ctrl = OMachineClient::new(ctrl_cfg)?;
    let _ = multi_ctrl.status().await?;
    assert_eq!(multi_ctrl.active_endpoint(), rig.base_url);
    assert!(!saw_auth_header.load(Ordering::SeqCst));

    rogue_task.abort();
    Ok(())
}

#[tokio::test]
async fn update_identity_profile_rejects_tampered_profile_before_merging_endpoints() -> TestResult {
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::TcpListener;

    // Spin up a rogue HTTP server that returns an unsigned/forged profile claiming an attacker endpoint.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let rogue_addr = listener.local_addr()?;
    let rogue_url = format!("http://{rogue_addr}");

    let generated = kernel::identity::generate_identity(
        1_700_000_000_000,
        Some("Legit".to_owned()),
        None,
        vec![rogue_url.clone()],
    );
    let mut forged_profile = generated.profile.clone();
    forged_profile.profile.endpoints = vec!["http://evil.attacker.invalid:9999".to_owned()];
    // Signature is NOT updated -> cryptographic verification MUST fail!
    let forged_ctrl_resp = serde_json::json!({
        "ok": true,
        "payload": {
            "profile": forged_profile,
        }
    })
    .to_string();
    let valid_identity_resp = serde_json::to_string(&proto::identity::IdentitySnapshot {
        machine_id: generated.log.machine_id.clone(),
        log: generated.log.clone(),
        profile: generated.profile.clone(),
        proof: None,
    })?;

    let health_resp = serde_json::json!({
        "status": "ok",
        "machine_id": generated.log.machine_id,
    })
    .to_string();
    let expected_mid_hdr = generated.log.machine_id.to_string();

    let rogue_task = tokio::spawn(async move {
        for body in [health_resp, forged_ctrl_resp, valid_identity_resp] {
            if let Ok((mut sock, _)) = listener.accept().await {
                let _ = read_http_head(&mut sock).await;
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nx-o-machine-id: {expected_mid_hdr}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            }
        }
    });

    let mut cfg = gateway::ClientConfig::new(&rogue_url, "tok");
    cfg.expected_machine_id = Some(generated.log.machine_id.clone());
    let client = gateway::OMachineClient::new(cfg)?;

    let err = client
        .identity()
        .update_profile(&proto::identity::IdentityProfilePatch {
            display_name: proto::identity::FieldPatch::Set("New Name".to_owned()),
            handle: proto::identity::FieldPatch::Unchanged,
            endpoints: None,
        })
        .await
        .err()
        .ok_or("expected tampered profile response to be rejected")?;
    let _ = rogue_task.await;

    assert!(
        matches!(err, gateway::GatewayError::IdentityVerification(_)),
        "expected IdentityVerification error, got: {err:?}"
    );
    assert!(
        !client
            .endpoints()
            .iter()
            .any(|ep| ep.contains("evil.attacker.invalid")),
        "tampered endpoints must never be merged into client EndpointPool"
    );
    Ok(())
}

#[tokio::test]
async fn client_blocks_non_loopback_plaintext_http_by_default_and_auto_syncs_profile_version()
-> TestResult {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    // 1. Non-loopback plaintext HTTP/WS rejected by default on client creation and pairing.
    let insecure_err = OMachineClient::new(ClientConfig::new("http://203.0.113.10:8080", "tok"))
        .err()
        .ok_or("expected InsecureEndpoint for non-loopback http://")?;
    assert!(matches!(insecure_err, GatewayError::InsecureEndpoint(_)));

    let insecure_ws = OMachineClient::new(ClientConfig::new("ws://example.com:8080", "tok"))
        .err()
        .ok_or("expected InsecureEndpoint for non-loopback ws://")?;
    assert!(matches!(insecure_ws, GatewayError::InsecureEndpoint(_)));

    // Explicit opt-in succeeds cleanly.
    let mut allowed_cfg = ClientConfig::new("http://203.0.113.10:8080", "tok");
    allowed_cfg.allow_insecure_http = true;
    assert!(OMachineClient::new(allowed_cfg).is_ok());

    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_FULL)?;
    let initial = admin.identity().fetch(false).await?;
    assert_eq!(initial.profile.profile.version, 1);

    // Pairing over non-loopback plaintext http:// is also rejected unless explicitly allowed.
    let created = admin
        .pairing()
        .create(&CreatePairingRequest::full_peer())
        .await?;
    let mut insecure_ticket = created.ticket.clone();
    insecure_ticket.endpoints = vec!["http://203.0.113.10:8080".to_owned()];
    let pair_err = OMachineClient::pair(&insecure_ticket, PairOptions::default())
        .await
        .err()
        .ok_or("expected InsecureEndpoint during pairing over non-loopback http://")?;
    assert!(matches!(pair_err, GatewayError::InsecureEndpoint(_)));

    // 2. Zero-RTT profile version auto-sync: bumping profile v1 -> v2 triggers verified refresh
    //    on the next normal RPC, updates EndpointPool, and invokes `on_identity_updated` once
    //    with the effective transport-policy-filtered endpoint list.
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let observed_endpoints = Arc::new(Mutex::new(Vec::<String>::new()));
    let hook_calls_clone = Arc::clone(&hook_calls);
    let observed_clone = Arc::clone(&observed_endpoints);

    let mut watcher_cfg = ClientConfig::new(&rig.base_url, TOKEN_CONTROL);
    watcher_cfg.expected_machine_id = Some(initial.machine_id);
    watcher_cfg.known_profile_version = 1;
    watcher_cfg.on_identity_updated = Some(Arc::new(move |_signed, effective_eps| {
        hook_calls_clone.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = observed_clone.lock() {
            *guard = effective_eps.to_vec();
        }
    }));
    let watcher = OMachineClient::new(watcher_cfg)?;

    // No profile change yet -> no refresh hook fired.
    let _ = watcher.status().await?;
    assert_eq!(hook_calls.load(Ordering::SeqCst), 0);

    // Admin migrates advertised endpoints -> profile version advances 1 -> 2.
    let migrated_url = "https://migrated.example.com".to_owned();
    let v2 = admin
        .identity()
        .update_profile(&IdentityProfilePatch {
            display_name: FieldPatch::Unchanged,
            handle: FieldPatch::Unchanged,
            endpoints: Some(vec![rig.base_url.clone(), migrated_url.clone()]),
        })
        .await?;
    assert_eq!(v2.profile.version, 2);

    // Next normal authenticated call sees `x-o-machine-profile-version: 2`, verifies
    // `/v1/identity`, updates EndpointPool, and fires `on_identity_updated` exactly once.
    let _ = watcher.status().await?;
    assert_eq!(watcher.known_profile_version(), 2);
    assert_eq!(hook_calls.load(Ordering::SeqCst), 1);
    assert!(
        watcher.endpoints().iter().any(|ep| ep == &migrated_url),
        "expected migrated endpoint in pool: {:?}",
        watcher.endpoints()
    );
    let recorded = observed_endpoints
        .lock()
        .map_err(|_| "mutex poisoned")?
        .clone();
    assert!(recorded.contains(&migrated_url));

    // Subsequent call at version 2 is zero-RTT (no extra refresh).
    let _ = watcher.status().await?;
    assert_eq!(hook_calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn live_http_scoped_extension_pairing_enforces_exact_permissions() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let full = rig.client(crate::harness::TOKEN_FULL)?;

    let mut perms = proto::ExtensionPermissions::minimal(proto::ExtensionId::new("cam-node")?);
    perms.upcalls.insert(proto::UpcallKind::Capability);
    perms.syscalls.insert(proto::SyscallScope::Storage);

    let created = full
        .pairing()
        .create(&CreatePairingRequest::extension(perms.clone()))
        .await?;
    assert_eq!(created.summary.planes, PlaneAccess::EXTENSION);
    assert_eq!(
        created.summary.source_id.as_ref().map(SourceId::as_str),
        Some("ext:cam-node")
    );
    assert_eq!(created.summary.extension.as_ref(), Some(&perms));

    let paired = OMachineClient::pair_from_uri(
        &created.uri,
        PairOptions {
            device_label: Some("Jetson Cam".to_owned()),
            device_kind: Some("node".to_owned()),
            source_id: None,
            allow_insecure_http: true,
            ..PairOptions::default()
        },
    )
    .await?;
    assert_eq!(paired.source_id.as_str(), "ext:cam-node");
    assert_eq!(paired.planes, PlaneAccess::EXTENSION);
    assert_eq!(paired.extension.as_ref(), Some(&perms));

    let node_client = OMachineClient::new(ClientConfig::new(&rig.base_url, &paired.token))?;
    // Declared Storage works for blob upload; Data Plane and Signal Plane are forbidden.
    let receipt = node_client
        .blobs()
        .upload(proto::event::BlobData::new(
            "text/plain",
            Some("frame.txt".to_owned()),
            proto::Bytes::from_static(b"ok"),
        ))
        .await?;
    assert_ne!(receipt.id.as_str(), "");
    assert!(matches!(
        node_client.connect_data("cli").await,
        Err(GatewayError::Forbidden(_))
    ));
    assert!(matches!(
        node_client
            .connect_signals(proto::signal::SignalFilter::default())
            .await,
        Err(GatewayError::Forbidden(_))
    ));
    assert!(matches!(
        node_client.tokens().list().await,
        Err(GatewayError::Unauthorized(_) | GatewayError::Forbidden(_))
    ));
    Ok(())
}
