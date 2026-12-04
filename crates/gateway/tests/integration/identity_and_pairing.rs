// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for cryptographic identity (`GET /v1/identity`), mutable signed
//! profiles, Device-A → Device-B single-use QR pairing (`pair.create` / `POST /v1/pair/redeem`),
//! MITM rejection, concurrent double-redeem defense, and multi-endpoint automatic failover.

use gateway::{ClientConfig, CreatePairingRequest, GatewayError, OMachineClient, PairOptions};
use proto::event::{EventKind, Part, Priority, Source};
use proto::identity::{FieldPatch, IdentityProfilePatch};
use proto::wire::{DataServerFrame, StreamFrame};
use proto::{MachineId, SourceId};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    GatewayTestRig, ScriptedStep, TOKEN_CONTROL, call_turn, text_turn, timeout_op,
};

#[tokio::test]
async fn device_a_issues_qr_ticket_and_device_b_pairs_verifies_and_chats() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let device_a = rig.client(TOKEN_CONTROL)?;

    // 1. Device A creates a pinned Data-Plane-only pairing ticket for a restricted phone bridge.
    let mut req = CreatePairingRequest::data_only(Some(SourceId::new("mobile:iphone16")?));
    req.label = Some("Eric's iPhone 16".to_owned());
    let created = device_a.create_pairing_ticket(&req).await?;
    assert!(created.uri.starts_with(proto::identity::PAIRING_URI_PREFIX));
    assert_eq!(
        created.summary.source_id.as_ref().map(SourceId::as_str),
        Some("mobile:iphone16")
    );

    let active_list = device_a.list_pairing_tickets().await?;
    assert_eq!(active_list.len(), 1);
    assert_eq!(active_list[0].ticket_id, created.summary.ticket_id);

    // 2. Device B redeems QR URI -> pinned source_id is enforced even if client requests another;
    //    device_label persists in TokenStore and shows up in `list_tokens()`.
    let paired = OMachineClient::pair_from_uri_with(
        &created.uri,
        PairOptions {
            device_label: Some("iPhone 16".to_owned()),
            device_kind: Some("ios".to_owned()),
            source_id: Some(SourceId::new("ios:attempt-override")?),
        },
    )
    .await?;
    assert_eq!(paired.source_id.as_str(), "mobile:iphone16");
    assert_eq!(paired.label.as_deref(), Some("iPhone 16"));
    assert!(paired.allow_data);
    assert!(!paired.allow_control);
    let persisted_tokens = device_a.list_tokens().await?;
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
    assert!(device_a.list_pairing_tickets().await?.is_empty());

    // 3. Device B enforces least-privilege: cannot invoke Control Plane RPCs.
    let forbidden = paired.client.control("status", json!({})).await;
    assert!(matches!(forbidden, Err(GatewayError::Forbidden(_))));

    // 4. Device B chats over Data Plane with its independent device token.
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "s-pair-1",
        "send",
        json!({
            "target": "mobile:iphone16",
            "parts": [{ "type": "text", "text": "welcome-iphone" }]
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let mut conn = paired.client.connect_data("mobile").await?;
    conn.send(
        "idem-pair-1",
        Source::new(SourceId::new("mobile:iphone16")?, "mobile"),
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
    let admin = rig.client(TOKEN_CONTROL)?;

    // 1. Concurrent double-redeem of identical single-use ticket: strictly 1 succeeds, 1 fails 401.
    let created = admin
        .create_pairing_ticket(&CreatePairingRequest::data_only(Some(SourceId::new(
            "cli:race",
        )?)))
        .await?;
    let (r1, r2) = tokio::join!(
        OMachineClient::pair(&created.ticket, None),
        OMachineClient::pair(&created.ticket, None),
    );
    let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
    let unauth_count = usize::from(matches!(r1, Err(GatewayError::Unauthorized(_))))
        + usize::from(matches!(r2, Err(GatewayError::Unauthorized(_))));
    assert_eq!(ok_count, 1, "exactly one concurrent redeem may succeed");
    assert_eq!(unauth_count, 1, "second concurrent redeem must fail 401");

    // 2. Revoked ticket cannot be redeemed.
    let to_revoke = admin
        .create_pairing_ticket(&CreatePairingRequest::data_only(Some(SourceId::new(
            "cli:rev",
        )?)))
        .await?;
    assert!(
        admin
            .revoke_pairing_ticket(&to_revoke.summary.ticket_id)
            .await?
    );
    let rev_res = OMachineClient::pair(&to_revoke.ticket, None).await;
    assert!(matches!(rev_res, Err(GatewayError::Unauthorized(_))));

    // 3. Tampered `machine_id` (MITM simulation) fails with IdentityMismatch!
    let mitm_created = admin
        .create_pairing_ticket(&CreatePairingRequest::data_only(Some(SourceId::new(
            "cli:mitm",
        )?)))
        .await?;
    let mut tampered = mitm_created.ticket;
    tampered.machine_id = MachineId::from_sha256_bytes(&[0xFF_u8; 32]);
    let mitm_res = OMachineClient::pair(&tampered, None).await;
    assert!(
        matches!(mitm_res, Err(GatewayError::IdentityMismatch { .. })),
        "expected IdentityMismatch, got {mitm_res:?}"
    );

    // 4. Open peer pairing derives unique `<kind>:<slug>` source_ids with collision suffix `-2`
    //    and grants symmetric full three-plane access.
    let open_1 = admin
        .create_pairing_ticket(&CreatePairingRequest::full_peer())
        .await?;
    assert_eq!(open_1.summary.source_id, None);
    let peer_1 = OMachineClient::pair_from_uri_with(
        &open_1.uri,
        PairOptions {
            device_label: Some("Eric's MacBook".to_owned()),
            device_kind: Some("cli".to_owned()),
            source_id: None,
        },
    )
    .await?;
    assert_eq!(peer_1.source_id.as_str(), "cli:erics-macbook");
    assert_eq!(peer_1.label.as_deref(), Some("Eric's MacBook"));
    assert!(peer_1.allow_data && peer_1.allow_control && peer_1.allow_capability);

    let open_2 = peer_1
        .client
        .create_pairing_ticket(&CreatePairingRequest::full_peer())
        .await?;
    let peer_2 = OMachineClient::pair_from_uri_with(
        &open_2.uri,
        PairOptions {
            device_label: Some("Eric's MacBook".to_owned()),
            device_kind: Some("cli".to_owned()),
            source_id: None,
        },
    )
    .await?;
    assert_eq!(peer_2.source_id.as_str(), "cli:erics-macbook-2");
    Ok(())
}

#[tokio::test]
async fn mutable_signed_profile_and_multi_endpoint_failover_work_end_to_end() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    let initial = admin.fetch_identity(true).await?;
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
        .update_identity_profile(&IdentityProfilePatch {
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
    let verified = admin.fetch_identity(true).await?;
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
    assert_eq!(multi.active_endpoint(), rig.base_url);
    Ok(())
}
