// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for CAS `resource_key` deduplication, multi-window composite identities, real
//! `LiveKitProvider` JWT `VideoGrants` verification (via official `TokenVerifier`), reserved
//! `om.*` attribute spoofing rejection, `send_data` size caps, `track.mute`, `session.update`,
//! and `dispatch.*`.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use livekit_api::access_token::TokenVerifier;
use om_ext_realtime::provider::{MintTokenSpec, default_provider_factory};
use om_ext_realtime::{
    ATTR_ACTOR_KIND, ATTR_ROLE, ATTR_SESSION_ID, ATTR_SOURCE_ID, CONTROL_DISPATCH_CREATE,
    CONTROL_DISPATCH_DELETE, CONTROL_DISPATCH_LIST, CONTROL_SESSION_CLOSE, CONTROL_SESSION_JOIN,
    CONTROL_SESSION_OPEN, CONTROL_SESSION_REFRESH_TOKEN, CONTROL_SESSION_SEND_DATA,
    CONTROL_SESSION_UPDATE, CONTROL_TRACK_MUTE, MAX_LOSSY_DATA_BYTES, MAX_RELIABLE_DATA_BYTES,
    RealtimeDataDelivery, RealtimeDispatchCreateRequest, RealtimeDispatchCreateResponse,
    RealtimeDispatchDeleteRequest, RealtimeDispatchListRequest, RealtimeDispatchListResponse,
    RealtimeIfExistsPolicy, RealtimeJoinOffer, RealtimeJoinRole, RealtimePublishSource,
    RealtimeRoomMetadataEnvelope, RealtimeSessionCloseRequest, RealtimeSessionJoinRequest,
    RealtimeSessionKind, RealtimeSessionOpenRequest, RealtimeSessionOpenResponse,
    RealtimeSessionRefreshTokenRequest, RealtimeSessionSendDataRequest,
    RealtimeSessionUpdateRequest, RealtimeTrackMuteRequest, RealtimeTrackMuteResponse,
    SIGNAL_SESSION_CLOSED, SIGNAL_SESSION_OPENED, TOPIC_CONTROL_RELIABLE, TOPIC_REALTIME_LOSSY,
    default_permissions_for_role,
};
use proto::{Actor, ExtensionId, SourceId};
use sdk::CancelToken;
use serde_json::json;

use crate::{TestResult, UnitHarness, configured_runtime_config};

#[tokio::test]
async fn concurrent_resource_key_open_creates_exactly_one_sfu_room() -> TestResult {
    let h = UnitHarness::new();
    let actor = Actor::Extension {
        id: ExtensionId::new("browser")?,
    };
    let cancel = CancelToken::new();

    let mut handles = Vec::with_capacity(20);
    for _ in 0..20 {
        let mgr = std::sync::Arc::clone(&h.manager);
        let act = actor.clone();
        let tok = cancel.clone();
        handles.push(tokio::spawn(async move {
            let req = RealtimeSessionOpenRequest {
                kind: RealtimeSessionKind::Browser,
                title: Some("Checkout Tab".to_owned()),
                resource_key: Some("tab:42".to_owned()),
                if_exists: RealtimeIfExistsPolicy::Reuse,
                join: true,
                ..Default::default()
            };
            let body = serde_json::to_value(req)?;
            let raw = mgr
                .handle_control(CONTROL_SESSION_OPEN, body, &act, &tok)
                .await?;
            Ok::<RealtimeSessionOpenResponse, Box<dyn std::error::Error + Send + Sync>>(
                serde_json::from_value(raw)?,
            )
        }));
    }

    let mut responses = Vec::with_capacity(20);
    for handle in handles {
        let res = handle.await?;
        responses.push(res.map_err(|e| format!("{e}"))?);
    }

    assert_eq!(h.provider.create_room_calls.load(Ordering::SeqCst), 1);
    let session_id = responses[0].session.session_id.clone();
    let opened_count = responses.iter().filter(|r| !r.reused).count();
    let reused_count = responses.iter().filter(|r| r.reused).count();
    assert_eq!(opened_count, 1);
    assert_eq!(reused_count, 19);
    assert!(responses.iter().all(|r| r.session.session_id == session_id));

    let Err(err) = h
        .manager
        .handle_control(
            CONTROL_SESSION_OPEN,
            serde_json::to_value(RealtimeSessionOpenRequest {
                kind: RealtimeSessionKind::Browser,
                resource_key: Some("tab:42".to_owned()),
                if_exists: RealtimeIfExistsPolicy::Error,
                ..Default::default()
            })?,
            &actor,
            &cancel,
        )
        .await
    else {
        return Err("duplicate resource_key with Error policy must fail".into());
    };
    assert_eq!(err.code(), "conflict");

    let _ = h
        .manager
        .handle_control(
            CONTROL_SESSION_CLOSE,
            serde_json::to_value(RealtimeSessionCloseRequest {
                session_id: session_id.clone(),
                reason: Some("done".to_owned()),
            })?,
            &actor,
            &cancel,
        )
        .await?;

    let reopened_raw = h
        .manager
        .handle_control(
            CONTROL_SESSION_OPEN,
            serde_json::to_value(RealtimeSessionOpenRequest {
                kind: RealtimeSessionKind::Browser,
                resource_key: Some("tab:42".to_owned()),
                if_exists: RealtimeIfExistsPolicy::Error,
                ..Default::default()
            })?,
            &actor,
            &cancel,
        )
        .await?;
    let reopened: RealtimeSessionOpenResponse = serde_json::from_value(reopened_raw)?;
    assert!(!reopened.reused);
    assert_ne!(reopened.session.session_id, session_id);

    let signals = h.signals.snapshot();
    assert!(signals.iter().any(|(n, _)| n == SIGNAL_SESSION_OPENED));
    assert!(signals.iter().any(|(n, _)| n == SIGNAL_SESSION_CLOSED));
    Ok(())
}

#[tokio::test]
async fn multi_window_composite_identities_refresh_and_om_spoofing_rejection() -> TestResult {
    let h = UnitHarness::new();
    let op = Actor::Control {
        source_id: SourceId::new("cli:macbook")?,
    };
    let other_ext = Actor::Extension {
        id: ExtensionId::new("other")?,
    };
    let cancel = CancelToken::new();

    let open: RealtimeSessionOpenResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_OPEN,
                serde_json::to_value(RealtimeSessionOpenRequest {
                    kind: RealtimeSessionKind::Voice,
                    join: false,
                    ..Default::default()
                })?,
                &op,
                &cancel,
            )
            .await?,
    )?;
    let sid = open.session.session_id;

    let join1: RealtimeJoinOffer = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_JOIN,
                serde_json::to_value(RealtimeSessionJoinRequest {
                    session_id: sid.clone(),
                    role: RealtimeJoinRole::Viewer,
                    display_name: Some("Window 1".to_owned()),
                    allowed_sources: Vec::new(),
                    ttl_secs: Some(90),
                    attributes: BTreeMap::from([("ui.window".to_owned(), "left".to_owned())]),
                    hidden: false,
                })?,
                &op,
                &cancel,
            )
            .await?,
    )?;

    let join2: RealtimeJoinOffer = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_JOIN,
                serde_json::to_value(RealtimeSessionJoinRequest {
                    session_id: sid.clone(),
                    role: RealtimeJoinRole::Controller,
                    display_name: Some("Window 2".to_owned()),
                    allowed_sources: Vec::new(),
                    ttl_secs: None,
                    attributes: BTreeMap::new(),
                    hidden: false,
                })?,
                &op,
                &cancel,
            )
            .await?,
    )?;

    assert!(join1.participant_identity.starts_with("cli:macbook#"));
    assert!(join2.participant_identity.starts_with("cli:macbook#"));
    assert_ne!(join1.participant_identity, join2.participant_identity);

    let refreshed: RealtimeJoinOffer = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_REFRESH_TOKEN,
                serde_json::to_value(RealtimeSessionRefreshTokenRequest {
                    session_id: sid.clone(),
                    participant_identity: join1.participant_identity.clone(),
                    ttl_secs: Some(60),
                })?,
                &op,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(refreshed.participant_identity, join1.participant_identity);

    let Err(unauth) = h
        .manager
        .handle_control(
            CONTROL_SESSION_REFRESH_TOKEN,
            serde_json::to_value(RealtimeSessionRefreshTokenRequest {
                session_id: sid.clone(),
                participant_identity: join1.participant_identity.clone(),
                ttl_secs: None,
            })?,
            &other_ext,
            &cancel,
        )
        .await
    else {
        return Err("foreign extension must not refresh operator token".into());
    };
    assert_eq!(unauth.code(), "unauthorized");

    let Err(spoof) = h
        .manager
        .handle_control(
            CONTROL_SESSION_JOIN,
            serde_json::to_value(RealtimeSessionJoinRequest {
                session_id: sid,
                role: RealtimeJoinRole::Viewer,
                display_name: None,
                allowed_sources: Vec::new(),
                ttl_secs: None,
                attributes: BTreeMap::from([("om.role".to_owned(), "admin".to_owned())]),
                hidden: false,
            })?,
            &op,
            &cancel,
        )
        .await
    else {
        return Err("om.* attribute spoofing must be rejected".into());
    };
    assert_eq!(spoof.code(), "invalid_argument");

    let minted = h
        .provider
        .minted_specs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let first = &minted[0];
    assert_eq!(
        first.attributes.get(ATTR_SOURCE_ID).map(String::as_str),
        Some("cli:macbook")
    );
    assert_eq!(
        first.attributes.get(ATTR_ROLE).map(String::as_str),
        Some("viewer")
    );
    assert_eq!(
        first.attributes.get(ATTR_ACTOR_KIND).map(String::as_str),
        Some("control")
    );
    assert!(first.attributes.contains_key(ATTR_SESSION_ID));
    Ok(())
}

#[test]
fn real_livekit_provider_mints_explicit_video_grants_and_agent_kind() -> TestResult {
    let cfg = configured_runtime_config("ws://127.0.0.1:7880", "devkey");
    let provider = default_provider_factory()(&cfg)?;
    let verifier = TokenVerifier::with_api_key("devkey", "super_secret_test_key_32_bytes_min");

    let viewer_token = provider.mint_join_token(
        &MintTokenSpec {
            room: "om-rt_test".to_owned(),
            participant_identity: "cli:viewer#11223344".to_owned(),
            display_name: Some("Read Only".to_owned()),
            permissions: default_permissions_for_role(RealtimeJoinRole::Viewer, Vec::new(), false),
            attributes: BTreeMap::from([(ATTR_ROLE.to_owned(), "viewer".to_owned())]),
            ttl_secs: 120,
        },
        1_760_000_000_000,
    )?;
    let viewer_claims = verifier.verify(&viewer_token.token)?;
    assert_eq!(viewer_claims.sub, "cli:viewer#11223344");
    assert_eq!(viewer_claims.video.can_subscribe, Some(true));
    assert_eq!(viewer_claims.video.can_publish, Some(false));
    assert_eq!(viewer_claims.video.can_publish_data, Some(false));
    assert!(!viewer_claims.video.agent);

    let pub_token = provider.mint_join_token(
        &MintTokenSpec {
            room: "om-rt_test".to_owned(),
            participant_identity: "ext:robot#aabbccdd".to_owned(),
            display_name: Some("Robot Cam".to_owned()),
            permissions: default_permissions_for_role(
                RealtimeJoinRole::Publisher,
                vec![
                    RealtimePublishSource::Camera,
                    RealtimePublishSource::ScreenShare,
                ],
                false,
            ),
            attributes: BTreeMap::new(),
            ttl_secs: 120,
        },
        1_760_000_000_000,
    )?;
    let pub_claims = verifier.verify(&pub_token.token)?;
    assert_eq!(pub_claims.video.can_publish, Some(true));
    assert_eq!(pub_claims.video.can_publish_data, Some(true));
    assert_eq!(
        pub_claims.video.can_publish_sources,
        vec!["camera".to_owned(), "screen_share".to_owned()]
    );

    let agent_token = provider.mint_join_token(
        &MintTokenSpec {
            room: "om-rt_test".to_owned(),
            participant_identity: "ext:voice#99887766".to_owned(),
            display_name: Some("Voice Agent".to_owned()),
            permissions: default_permissions_for_role(RealtimeJoinRole::Agent, Vec::new(), false),
            attributes: BTreeMap::new(),
            ttl_secs: 120,
        },
        1_760_000_000_000,
    )?;
    let agent_claims = verifier.verify(&agent_token.token)?;
    assert!(agent_claims.video.agent);
    assert_eq!(agent_claims.kind, "agent");
    assert_eq!(agent_claims.video.can_update_own_metadata, Some(true));
    Ok(())
}

#[tokio::test]
async fn send_data_caps_track_mute_session_update_and_dispatches() -> TestResult {
    let h = UnitHarness::new();
    let owner = Actor::Extension {
        id: ExtensionId::new("robot")?,
    };
    let viewer_ext = Actor::Extension {
        id: ExtensionId::new("observer")?,
    };
    let cancel = CancelToken::new();

    let open: RealtimeSessionOpenResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_OPEN,
                serde_json::to_value(RealtimeSessionOpenRequest {
                    kind: RealtimeSessionKind::Robot,
                    title: Some("Arm-01".to_owned()),
                    ..Default::default()
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    let sid = open.session.session_id.clone();
    let owner_pid = open
        .join_offer
        .as_ref()
        .ok_or("missing join offer")?
        .participant_identity
        .clone();

    let big_lossy = "x".repeat(MAX_LOSSY_DATA_BYTES + 16);
    let Err(err_lossy) = h
        .manager
        .handle_control(
            CONTROL_SESSION_SEND_DATA,
            serde_json::to_value(RealtimeSessionSendDataRequest {
                session_id: sid.clone(),
                delivery: RealtimeDataDelivery::Lossy,
                topic: TOPIC_REALTIME_LOSSY.to_owned(),
                payload: json!({ "blob": big_lossy }),
                destination_identities: Vec::new(),
            })?,
            &owner,
            &cancel,
        )
        .await
    else {
        return Err("oversized lossy must fail".into());
    };
    assert_eq!(err_lossy.code(), "invalid_argument");

    let big_reliable = "y".repeat(MAX_RELIABLE_DATA_BYTES + 16);
    let Err(err_rel) = h
        .manager
        .handle_control(
            CONTROL_SESSION_SEND_DATA,
            serde_json::to_value(RealtimeSessionSendDataRequest {
                session_id: sid.clone(),
                delivery: RealtimeDataDelivery::Reliable,
                topic: TOPIC_CONTROL_RELIABLE.to_owned(),
                payload: json!({ "blob": big_reliable }),
                destination_identities: Vec::new(),
            })?,
            &owner,
            &cancel,
        )
        .await
    else {
        return Err("oversized reliable must fail".into());
    };
    assert_eq!(err_rel.code(), "invalid_argument");

    let Err(unauth_send) = h
        .manager
        .handle_control(
            CONTROL_SESSION_SEND_DATA,
            serde_json::to_value(RealtimeSessionSendDataRequest {
                session_id: sid.clone(),
                delivery: RealtimeDataDelivery::Reliable,
                topic: TOPIC_CONTROL_RELIABLE.to_owned(),
                payload: json!({ "kind": "estop" }),
                destination_identities: Vec::new(),
            })?,
            &viewer_ext,
            &cancel,
        )
        .await
    else {
        return Err("unauthorized extension must be denied send_data".into());
    };
    assert_eq!(unauth_send.code(), "unauthorized");

    let _ = h
        .manager
        .handle_control(
            CONTROL_SESSION_SEND_DATA,
            serde_json::to_value(RealtimeSessionSendDataRequest {
                session_id: sid.clone(),
                delivery: RealtimeDataDelivery::Reliable,
                topic: TOPIC_CONTROL_RELIABLE.to_owned(),
                payload: json!({ "kind": "hud.card", "msg": "ready" }),
                destination_identities: vec![owner_pid.clone()],
            })?,
            &owner,
            &cancel,
        )
        .await?;
    {
        let sent = h
            .provider
            .sent_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].delivery, RealtimeDataDelivery::Reliable);
        assert_eq!(sent[0].topic.as_deref(), Some(TOPIC_CONTROL_RELIABLE));
        assert_ne!(sent[0].bytes, Vec::<u8>::new());
    }

    let _ = h
        .manager
        .handle_control(
            CONTROL_SESSION_UPDATE,
            serde_json::to_value(RealtimeSessionUpdateRequest {
                session_id: sid.clone(),
                title: Some("Arm-01 Calibrated".to_owned()),
                tracks: None,
                metadata: Some(json!({ "zone": "lab-a" })),
            })?,
            &owner,
            &cancel,
        )
        .await?;
    let raw_meta = h
        .provider
        .room_metadata(&open.session.room)
        .ok_or("room metadata missing")?;
    let parsed_meta: RealtimeRoomMetadataEnvelope = serde_json::from_str(&raw_meta)?;
    assert_eq!(parsed_meta.om.app_meta, Some(json!({ "zone": "lab-a" })));

    let mute_resp: RealtimeTrackMuteResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_TRACK_MUTE,
                serde_json::to_value(RealtimeTrackMuteRequest {
                    session_id: sid.clone(),
                    participant_identity: owner_pid,
                    track_sid: "TR_cam_01".to_owned(),
                    muted: true,
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert!(mute_resp.track.muted);

    let created: RealtimeDispatchCreateResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_DISPATCH_CREATE,
                serde_json::to_value(RealtimeDispatchCreateRequest {
                    session_id: sid.clone(),
                    agent_name: "voice-assistant".to_owned(),
                    metadata: Some(r#"{"lang":"zh"}"#.to_owned()),
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    let listed: RealtimeDispatchListResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_DISPATCH_LIST,
                serde_json::to_value(RealtimeDispatchListRequest {
                    session_id: sid.clone(),
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(listed.dispatches.len(), 1);

    let _ = h
        .manager
        .handle_control(
            CONTROL_DISPATCH_DELETE,
            serde_json::to_value(RealtimeDispatchDeleteRequest {
                session_id: sid,
                dispatch_id: created.dispatch.dispatch_id,
            })?,
            &owner,
            &cancel,
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn concurrent_resource_key_open_under_network_latency_creates_single_sfu_room() -> TestResult
{
    let h = UnitHarness::new();
    // Simulate real SFU network latency during `CreateRoom` so the second concurrent caller hits
    // `ResourceClaim::InFlight` before `session:<id>` is persisted.
    h.provider.create_room_delay_ms.store(60, Ordering::Release);

    let owner = Actor::Extension {
        id: ExtensionId::new("browser")?,
    };
    let cancel = CancelToken::new();
    let req = RealtimeSessionOpenRequest {
        kind: RealtimeSessionKind::Browser,
        title: Some("Delayed Tab 99".to_owned()),
        resource_key: Some("tab:99".to_owned()),
        if_exists: RealtimeIfExistsPolicy::Reuse,
        ..Default::default()
    };

    let mgr_a = std::sync::Arc::clone(&h.manager);
    let mgr_b = std::sync::Arc::clone(&h.manager);
    let p1 = serde_json::to_value(&req)?;
    let p2 = serde_json::to_value(&req)?;

    let (r1, r2) = tokio::join!(
        mgr_a.handle_control(CONTROL_SESSION_OPEN, p1, &owner, &cancel),
        mgr_b.handle_control(CONTROL_SESSION_OPEN, p2, &owner, &cancel),
    );
    let resp1: RealtimeSessionOpenResponse = serde_json::from_value(r1?)?;
    let resp2: RealtimeSessionOpenResponse = serde_json::from_value(r2?)?;

    assert_eq!(resp1.session.session_id, resp2.session.session_id);
    assert_ne!(resp1.reused, resp2.reused);
    assert_eq!(h.provider.create_room_calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn high_concurrency_same_room_joins_succeed_without_cas_starvation() -> TestResult {
    let h = UnitHarness::new();
    let owner = Actor::Control {
        source_id: SourceId::new("cli:hot_owner")?,
    };
    let cancel = CancelToken::new();

    let open: RealtimeSessionOpenResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_OPEN,
                serde_json::to_value(RealtimeSessionOpenRequest {
                    kind: RealtimeSessionKind::Custom,
                    join: false,
                    ..Default::default()
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    let sid = open.session.session_id;

    let mut handles = Vec::with_capacity(40);
    for _ in 0..40 {
        let mgr = std::sync::Arc::clone(&h.manager);
        let sid_clone = sid.clone();
        let owner_clone = owner.clone();
        let cancel_clone = cancel.clone();
        handles.push(tokio::spawn(async move {
            let payload = serde_json::to_value(RealtimeSessionJoinRequest {
                session_id: sid_clone,
                role: RealtimeJoinRole::Controller,
                display_name: None,
                allowed_sources: Vec::new(),
                ttl_secs: None,
                attributes: BTreeMap::new(),
                hidden: false,
            });
            match payload {
                Ok(val) => mgr
                    .handle_control(CONTROL_SESSION_JOIN, val, &owner_clone, &cancel_clone)
                    .await
                    .is_ok(),
                Err(_) => false,
            }
        }));
    }

    let mut ok_count = 0usize;
    for handle in handles {
        if handle.await? {
            ok_count += 1;
        }
    }
    assert_eq!(
        ok_count, 40,
        "all 40 concurrent same-room joins must succeed"
    );

    let got: om_ext_realtime::RealtimeSessionGetResponse = serde_json::from_value(
        h.manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_GET,
                serde_json::to_value(om_ext_realtime::RealtimeSessionGetRequest {
                    session_id: sid,
                    include_live: false,
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(got.session.joins.len(), 40);
    Ok(())
}

#[tokio::test]
async fn closed_sessions_archive_out_of_hot_prefix_and_prune_history_bound() -> TestResult {
    let h = UnitHarness::new();
    let owner = Actor::Control {
        source_id: SourceId::new("cli:hist_owner")?,
    };
    let cancel = CancelToken::new();

    let mut last_sid = String::new();
    for i in 0..205 {
        h.clock.advance_secs(1);
        let open: RealtimeSessionOpenResponse = serde_json::from_value(
            h.manager
                .handle_control(
                    CONTROL_SESSION_OPEN,
                    serde_json::to_value(RealtimeSessionOpenRequest {
                        kind: RealtimeSessionKind::Custom,
                        title: Some(format!("hist-{i}")),
                        join: false,
                        ..Default::default()
                    })?,
                    &owner,
                    &cancel,
                )
                .await?,
        )?;
        last_sid = open.session.session_id.clone();
        let _ = h
            .manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_CLOSE,
                serde_json::to_value(om_ext_realtime::RealtimeSessionCloseRequest {
                    session_id: last_sid.clone(),
                    reason: None,
                })?,
                &owner,
                &cancel,
            )
            .await?;
    }

    // Active listing returns 0 without scanning closed history.
    let active_list: om_ext_realtime::RealtimeSessionListResponse = serde_json::from_value(
        h.manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_LIST,
                serde_json::to_value(om_ext_realtime::RealtimeSessionListRequest {
                    include_closed: false,
                    ..Default::default()
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(active_list.sessions, Vec::new());

    // Recent closed session remains readable via `session.get`.
    let got: om_ext_realtime::RealtimeSessionGetResponse = serde_json::from_value(
        h.manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_GET,
                serde_json::to_value(om_ext_realtime::RealtimeSessionGetRequest {
                    session_id: last_sid,
                    include_live: false,
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(
        got.session.status,
        om_ext_realtime::RealtimeSessionStatus::Closed
    );

    // Reconciliation prunes `history:` down to the bounded cap (200).
    let _ = h.manager.reconcile_once(&cancel).await?;
    let closed_list: om_ext_realtime::RealtimeSessionListResponse = serde_json::from_value(
        h.manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_LIST,
                serde_json::to_value(om_ext_realtime::RealtimeSessionListRequest {
                    include_closed: true,
                    limit: Some(200),
                    ..Default::default()
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(closed_list.sessions.len(), 200);
    assert_eq!(closed_list.total, 200);
    assert!(!closed_list.has_more);
    Ok(())
}

#[tokio::test]
async fn session_leave_auto_releases_floor_and_honors_close_when_owner_leaves() -> TestResult {
    let h = UnitHarness::new();
    let owner = Actor::Extension {
        id: ExtensionId::new("embodied")?,
    };
    let other_ext = Actor::Extension {
        id: ExtensionId::new("viewer-ext")?,
    };
    let op = Actor::Control {
        source_id: SourceId::new("cli:desktop")?,
    };
    let cancel = CancelToken::new();

    let open: RealtimeSessionOpenResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_OPEN,
                serde_json::to_value(
                    RealtimeSessionOpenRequest::new(RealtimeSessionKind::Robot)
                        .with_title("Teleop Arm")
                        .with_resource_key("body:arm_01")
                        .with_metadata(json!({ "body_id": "arm_01" }))
                        .with_initial_floor(om_ext_realtime::RealtimeFloorState::AgentOwned)
                        .with_close_when_owner_leaves(true),
                )?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    let sid = open.session.session_id.clone();
    let owner_offer = open.join_offer.ok_or("missing owner join offer")?;
    assert_eq!(owner_offer.kind, RealtimeSessionKind::Robot);
    assert_eq!(owner_offer.title.as_deref(), Some("Teleop Arm"));
    assert_eq!(owner_offer.resource_key.as_deref(), Some("body:arm_01"));
    assert!(owner_offer.permissions.can_publish);

    // Operator joins as Controller and acquires Floor Control.
    let ctrl_offer: RealtimeJoinOffer = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_JOIN,
                serde_json::to_value(RealtimeSessionJoinRequest::new(
                    &sid,
                    RealtimeJoinRole::Controller,
                ))?,
                &op,
                &cancel,
            )
            .await?,
    )?;
    assert!(!ctrl_offer.permissions.can_publish);
    assert!(!ctrl_offer.permissions.can_publish_data);

    let _ = h
        .manager
        .handle_control(
            om_ext_realtime::CONTROL_FLOOR_ACQUIRE,
            serde_json::to_value(om_ext_realtime::RealtimeFloorAcquireRequest {
                session_id: sid.clone(),
                participant_identity: ctrl_offer.participant_identity.clone(),
                lease_secs: Some(60),
                force: false,
            })?,
            &op,
            &cancel,
        )
        .await?;

    // Unrelated extension cannot force another participant to leave.
    let Err(unauth) = h
        .manager
        .handle_control(
            om_ext_realtime::CONTROL_SESSION_LEAVE,
            serde_json::to_value(om_ext_realtime::RealtimeSessionLeaveRequest {
                session_id: sid.clone(),
                participant_identity: ctrl_offer.participant_identity.clone(),
            })?,
            &other_ext,
            &cancel,
        )
        .await
    else {
        return Err("unrelated extension must not leave another participant".into());
    };
    assert_eq!(unauth.code(), "unauthorized");

    // Operator leaves gracefully -> removes join, releases Floor atomically, invalidates departing
    // JWT via `revoke_token_ts` + `revoked_joins` guard without emitting `participant.evicted`.
    h.signals.clear();
    let leave_resp: om_ext_realtime::RealtimeSessionLeaveResponse = serde_json::from_value(
        h.manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_LEAVE,
                serde_json::to_value(om_ext_realtime::RealtimeSessionLeaveRequest {
                    session_id: sid.clone(),
                    participant_identity: ctrl_offer.participant_identity.clone(),
                })?,
                &op,
                &cancel,
            )
            .await?,
    )?;
    assert!(leave_resp.left_now);
    assert!(leave_resp.floor_released);
    assert!(!leave_resp.session_closed);
    assert_eq!(
        leave_resp.floor.state,
        om_ext_realtime::RealtimeFloorState::AgentOwned
    );

    let removals = h
        .provider
        .removals
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let expected_ts = om_ext_realtime::RealtimeClock::now_ms(h.clock.as_ref());
    assert!(removals.iter().any(|r| {
        r.identity == ctrl_offer.participant_identity && r.revoke_token_ts_ms == Some(expected_ts)
    }));
    let after_leave: om_ext_realtime::RealtimeSessionGetResponse = serde_json::from_value(
        h.manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_GET,
                serde_json::to_value(om_ext_realtime::RealtimeSessionGetRequest {
                    session_id: sid.clone(),
                    include_live: false,
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert!(
        after_leave
            .session
            .revoked_joins
            .contains_key(&ctrl_offer.participant_identity),
        "session.leave must arm revoked_joins guard to prevent ghost JWT reconnects"
    );
    assert!(
        !h.signals
            .snapshot()
            .iter()
            .any(|(n, _)| n == om_ext_realtime::SIGNAL_PARTICIPANT_EVICTED),
        "session.leave must remain semantically distinct from participant.kick"
    );

    // Idempotent replay succeeds cleanly with `left_now = false`.
    let replay: om_ext_realtime::RealtimeSessionLeaveResponse = serde_json::from_value(
        h.manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_LEAVE,
                serde_json::to_value(om_ext_realtime::RealtimeSessionLeaveRequest {
                    session_id: sid.clone(),
                    participant_identity: ctrl_offer.participant_identity,
                })?,
                &op,
                &cancel,
            )
            .await?,
    )?;
    assert!(!replay.left_now);
    assert!(!replay.floor_released);

    // Owner producer leaves -> `close_when_owner_leaves = true` immediately closes room with `OwnerLeft`!
    let owner_leave: om_ext_realtime::RealtimeSessionLeaveResponse = serde_json::from_value(
        h.manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_LEAVE,
                serde_json::to_value(om_ext_realtime::RealtimeSessionLeaveRequest {
                    session_id: sid.clone(),
                    participant_identity: owner_offer.participant_identity,
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert!(owner_leave.left_now);
    assert!(owner_leave.session_closed);

    let signals = h.signals.snapshot();
    assert!(signals.iter().any(|(n, p)| {
        n == om_ext_realtime::SIGNAL_FLOOR_CHANGED
            && p["kind"] == "robot"
            && p["resource_key"] == "body:arm_01"
            && p["metadata"]["body_id"] == "arm_01"
    }));
    assert!(signals.iter().any(|(n, p)| {
        n == SIGNAL_SESSION_CLOSED
            && p["reason"] == "owner_left"
            && p["resource_key"] == "body:arm_01"
    }));
    Ok(())
}

#[tokio::test]
async fn cross_extension_join_acl_enforces_least_privilege() -> TestResult {
    let h = UnitHarness::new();
    let owner = Actor::Extension {
        id: ExtensionId::new("browser")?,
    };
    let foreign = Actor::Extension {
        id: ExtensionId::new("thirdparty")?,
    };
    let cancel = CancelToken::new();

    let open: RealtimeSessionOpenResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_OPEN,
                serde_json::to_value(
                    RealtimeSessionOpenRequest::new(RealtimeSessionKind::Browser).without_join(),
                )?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    let sid = open.session.session_id;

    // Non-owner extension may join strictly as a non-hidden Viewer.
    let viewer: RealtimeJoinOffer = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_JOIN,
                serde_json::to_value(RealtimeSessionJoinRequest::new(
                    &sid,
                    RealtimeJoinRole::Viewer,
                ))?,
                &foreign,
                &cancel,
            )
            .await?,
    )?;
    assert!(viewer.permissions.can_subscribe);
    assert!(!viewer.permissions.can_publish);
    assert!(!viewer.permissions.can_publish_data);

    // Non-owner extension is rejected for Controller, Publisher, Participant, Agent, or hidden=true.
    for (role, hidden) in [
        (RealtimeJoinRole::Controller, false),
        (RealtimeJoinRole::Publisher, false),
        (RealtimeJoinRole::Participant, false),
        (RealtimeJoinRole::Agent, false),
        (RealtimeJoinRole::Viewer, true),
    ] {
        let mut req = RealtimeSessionJoinRequest::new(&sid, role);
        req.hidden = hidden;
        let Err(err) = h
            .manager
            .handle_control(
                CONTROL_SESSION_JOIN,
                serde_json::to_value(req)?,
                &foreign,
                &cancel,
            )
            .await
        else {
            return Err(
                format!("foreign extension join role={role} hidden={hidden} must fail").into(),
            );
        };
        assert_eq!(err.code(), "unauthorized");
    }

    // Defense-in-depth: non-owner extension cannot acquire floor control on another extension's room.
    let Err(floor_err) = h
        .manager
        .handle_control(
            om_ext_realtime::CONTROL_FLOOR_ACQUIRE,
            serde_json::to_value(om_ext_realtime::RealtimeFloorAcquireRequest {
                session_id: sid.clone(),
                participant_identity: viewer.participant_identity,
                lease_secs: Some(60),
                force: false,
            })?,
            &foreign,
            &cancel,
        )
        .await
    else {
        return Err("non-owner extension floor.acquire must fail".into());
    };
    assert_eq!(floor_err.code(), "unauthorized");
    Ok(())
}

#[tokio::test]
async fn session_list_cursor_pagination_and_session_updated_signal() -> TestResult {
    let h = UnitHarness::new();
    let owner = Actor::Extension {
        id: ExtensionId::new("browser")?,
    };
    let cancel = CancelToken::new();

    let mut ids = Vec::new();
    for i in 0..5 {
        h.clock.advance_secs(1);
        let open: RealtimeSessionOpenResponse = serde_json::from_value(
            h.manager
                .handle_control(
                    CONTROL_SESSION_OPEN,
                    serde_json::to_value(
                        RealtimeSessionOpenRequest::new(RealtimeSessionKind::Browser)
                            .with_title(format!("Tab {i}"))
                            .without_join(),
                    )?,
                    &owner,
                    &cancel,
                )
                .await?,
        )?;
        ids.push(open.session.session_id);
    }

    // Update one session -> emits `realtime.session.updated` with rich metadata.
    let _ = h
        .manager
        .handle_control(
            CONTROL_SESSION_UPDATE,
            serde_json::to_value(RealtimeSessionUpdateRequest {
                session_id: ids[4].clone(),
                title: Some("Tab 4 Renamed".to_owned()),
                tracks: None,
                metadata: Some(json!({ "tab_id": 4 })),
            })?,
            &owner,
            &cancel,
        )
        .await?;
    assert!(h.signals.snapshot().iter().any(|(n, p)| {
        n == om_ext_realtime::SIGNAL_SESSION_UPDATED
            && p["session_id"] == ids[4]
            && p["title"] == "Tab 4 Renamed"
            && p["metadata"]["tab_id"] == 4
    }));

    // Invalid limit=0 and malformed cursor rejected.
    let Err(bad_limit) = h
        .manager
        .handle_control(
            om_ext_realtime::CONTROL_SESSION_LIST,
            serde_json::to_value(om_ext_realtime::RealtimeSessionListRequest {
                limit: Some(0),
                ..Default::default()
            })?,
            &owner,
            &cancel,
        )
        .await
    else {
        return Err("limit=0 must fail".into());
    };
    assert_eq!(bad_limit.code(), "invalid_argument");

    let Err(bad_cursor) = h
        .manager
        .handle_control(
            om_ext_realtime::CONTROL_SESSION_LIST,
            serde_json::to_value(om_ext_realtime::RealtimeSessionListRequest {
                cursor: Some("not-a-valid-cursor".to_owned()),
                ..Default::default()
            })?,
            &owner,
            &cancel,
        )
        .await
    else {
        return Err("malformed cursor must fail".into());
    };
    assert_eq!(bad_cursor.code(), "invalid_argument");

    // Walk all 5 sessions across pages of 2 -> zero skips, zero duplicates, newest-first order.
    let mut collected = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0usize;
    loop {
        let resp: om_ext_realtime::RealtimeSessionListResponse = serde_json::from_value(
            h.manager
                .handle_control(
                    om_ext_realtime::CONTROL_SESSION_LIST,
                    serde_json::to_value(om_ext_realtime::RealtimeSessionListRequest {
                        limit: Some(2),
                        cursor: cursor.clone(),
                        ..Default::default()
                    })?,
                    &owner,
                    &cancel,
                )
                .await?,
        )?;
        assert_eq!(resp.total, 5);
        pages += 1;
        collected.extend(resp.sessions.into_iter().map(|s| s.session_id));
        if !resp.has_more {
            assert!(resp.next_cursor.is_none());
            break;
        }
        cursor = resp.next_cursor;
        assert!(cursor.is_some());
    }
    assert_eq!(pages, 3);
    ids.reverse();
    assert_eq!(collected, ids);
    Ok(())
}

#[test]
fn consumer_helpers_verify_floor_commands_and_datachannel_caps() -> TestResult {
    let holder = "cli:op#1234";
    let lease = om_ext_realtime::RealtimeFloorLease {
        state: om_ext_realtime::RealtimeFloorState::HumanOwned,
        lease_epoch: 5,
        default_state: om_ext_realtime::RealtimeFloorState::AgentOwned,
        holder_source_id: Some(SourceId::new("cli:op")?),
        holder_participant_identity: Some(holder.to_owned()),
        expires_at_ms: Some(2_000_000),
        updated_at_ms: 1_900_000,
    };
    lease.verify_command(holder, Some(5), 1_950_000)?;
    assert_eq!(
        lease
            .verify_command("cli:other#9999", Some(5), 1_950_000)
            .err()
            .map(|e| e.code()),
        Some("unauthorized")
    );
    assert_eq!(
        lease
            .verify_command(holder, Some(4), 1_950_000)
            .err()
            .map(|e| e.code()),
        Some("conflict")
    );
    assert_eq!(
        lease
            .verify_command(holder, None, 1_950_000)
            .err()
            .map(|e| e.code()),
        Some("invalid_argument")
    );
    assert_eq!(
        lease
            .verify_command(holder, Some(5), 2_000_000)
            .err()
            .map(|e| e.code()),
        Some("conflict")
    );

    let ctrl = om_ext_realtime::RealtimeControlEnvelope {
        lease_epoch: Some(5),
        seq: 1,
        ts_ms: 1_950_000,
        kind: "input.click".to_owned(),
        payload: json!({ "x": 100, "y": 200 }),
    };
    let encoded = ctrl.encode_checked()?;
    assert_eq!(
        om_ext_realtime::RealtimeControlEnvelope::decode(&encoded)?,
        ctrl
    );

    let oversized_lossy = om_ext_realtime::RealtimeLossyEnvelope {
        lease_epoch: Some(5),
        seq: 2,
        ts_ms: 1_950_000,
        kind: "teleop.twist".to_owned(),
        payload: json!({ "blob": "x".repeat(MAX_LOSSY_DATA_BYTES) }),
    };
    assert_eq!(
        oversized_lossy.encode_checked().err().map(|e| e.code()),
        Some("invalid_argument")
    );

    let bad_meta = json!({
        "om": {
            "schema": 99,
            "machine_id": "m1",
            "session_id": "rt_1",
            "kind": "robot",
            "floor": lease
        }
    })
    .to_string();
    assert_eq!(
        RealtimeRoomMetadataEnvelope::parse(&bad_meta)
            .err()
            .map(|e| e.code()),
        Some("invalid_argument")
    );
    Ok(())
}

#[tokio::test]
async fn session_open_rejects_zero_max_participants_and_list_dedups_same_ms_and_history()
-> TestResult {
    use om_ext_realtime::RealtimeStateBackend as _;

    let h = UnitHarness::new();
    let owner = Actor::Extension {
        id: ExtensionId::new("browser")?,
    };
    let cancel = CancelToken::new();

    // `max_participants = 0` must be rejected to match JSON Schema `minimum: 1`.
    let mut bad_open = RealtimeSessionOpenRequest::new(RealtimeSessionKind::Browser).without_join();
    bad_open.max_participants = Some(0);
    let Err(err) = h
        .manager
        .handle_control(
            CONTROL_SESSION_OPEN,
            serde_json::to_value(bad_open)?,
            &owner,
            &cancel,
        )
        .await
    else {
        return Err("max_participants=0 must be rejected".into());
    };
    assert_eq!(err.code(), "invalid_argument");

    // Open 4 sessions at the EXACT same clock millisecond to test cursor tie-breaking.
    let mut ids = Vec::new();
    for i in 0..4 {
        let open: RealtimeSessionOpenResponse = serde_json::from_value(
            h.manager
                .handle_control(
                    CONTROL_SESSION_OPEN,
                    serde_json::to_value(
                        RealtimeSessionOpenRequest::new(RealtimeSessionKind::Browser)
                            .with_title(format!("SameMs {i}"))
                            .without_join(),
                    )?,
                    &owner,
                    &cancel,
                )
                .await?,
        )?;
        ids.push(open.session.session_id);
    }
    ids.sort();

    // Paginate 2 per page -> must walk all 4 in ascending `session_id` tie-break order with zero skips/dups.
    let p1: om_ext_realtime::RealtimeSessionListResponse = serde_json::from_value(
        h.manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_LIST,
                serde_json::to_value(om_ext_realtime::RealtimeSessionListRequest {
                    limit: Some(2),
                    ..Default::default()
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(p1.total, 4);
    assert!(p1.has_more);
    let p2: om_ext_realtime::RealtimeSessionListResponse = serde_json::from_value(
        h.manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_LIST,
                serde_json::to_value(om_ext_realtime::RealtimeSessionListRequest {
                    limit: Some(2),
                    cursor: p1.next_cursor.clone(),
                    ..Default::default()
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert!(!p2.has_more);
    let walked: Vec<String> = p1
        .sessions
        .into_iter()
        .chain(p2.sessions)
        .map(|s| s.session_id)
        .collect();
    assert_eq!(walked, ids);

    // Simulate mid-archival overlap where the same session temporarily exists in both `session:` and `history:`.
    let dup_sid = &ids[0];
    let raw = h
        .state
        .get(&format!("session:{dup_sid}"))
        .await?
        .ok_or("missing session record")?;
    h.state.set(&format!("history:{dup_sid}"), raw).await?;

    let all: om_ext_realtime::RealtimeSessionListResponse = serde_json::from_value(
        h.manager
            .handle_control(
                om_ext_realtime::CONTROL_SESSION_LIST,
                serde_json::to_value(om_ext_realtime::RealtimeSessionListRequest {
                    include_closed: true,
                    ..Default::default()
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(
        all.total, 4,
        "list_sessions(include_closed=true) must deduplicate overlapping session:/history: entries"
    );
    assert_eq!(all.sessions.len(), 4);
    Ok(())
}
