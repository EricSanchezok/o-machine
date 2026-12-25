// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Live Docker `livekit/livekit-server` end-to-end integration tests gated on
//! `OMACHINE_REALTIME_LIVE_TEST=1`.
//!
//! Run against a local Docker `livekit/livekit-server` started with `room.auto_create: false`:
//! ```text
//! OMACHINE_REALTIME_LIVE_TEST=1 \
//! OMACHINE_REALTIME_LIVE_URL=ws://127.0.0.1:7880 \
//! OMACHINE_REALTIME_LIVE_API_KEY=devkey \
//! OMACHINE_REALTIME_LIVE_API_SECRET=secret_at_least_32_characters_long_1234 \
//! cargo test -p om-ext-realtime --test integration live_livekit -- --nocapture
//! ```

use std::collections::BTreeMap;
use std::error::Error;

use livekit_api::access_token::TokenVerifier;
use om_ext_realtime::provider::{CreateRoomSpec, default_provider_factory};
use om_ext_realtime::{
    ROOM_METADATA_SCHEMA_VERSION, RealtimeControlClient as _, RealtimeDataDelivery,
    RealtimeDispatchCreateRequest, RealtimeDispatchDeleteRequest, RealtimeDispatchListRequest,
    RealtimeFloorAcquireRequest, RealtimeFloorLease, RealtimeFloorReleaseRequest,
    RealtimeFloorRenewRequest, RealtimeFloorState, RealtimeJoinRole, RealtimeProviderKind,
    RealtimeRoomMetadata, RealtimeRoomMetadataEnvelope, RealtimeRuntimeConfig,
    RealtimeSessionCloseRequest, RealtimeSessionGetRequest, RealtimeSessionJoinRequest,
    RealtimeSessionKind, RealtimeSessionOpenRequest, RealtimeSessionSendDataRequest,
    RealtimeSessionUpdateRequest, TOPIC_CONTROL_RELIABLE,
};
use sdk::CancelToken;
use serde_json::json;
use zeroize::Zeroizing;

use crate::RealtimeGatewayHarness;

type TestResult = Result<(), Box<dyn Error>>;

fn live_config_from_env() -> Option<(RealtimeRuntimeConfig, String, String)> {
    let enabled = std::env::var("OMACHINE_REALTIME_LIVE_TEST")
        .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
    if !enabled {
        return None;
    }
    let url = std::env::var("OMACHINE_REALTIME_LIVE_URL")
        .unwrap_or_else(|_| "ws://127.0.0.1:7880".to_owned());
    let key =
        std::env::var("OMACHINE_REALTIME_LIVE_API_KEY").unwrap_or_else(|_| "devkey".to_owned());
    let secret =
        std::env::var("OMACHINE_REALTIME_LIVE_API_SECRET").unwrap_or_else(|_| "secret".to_owned());
    let cfg = RealtimeRuntimeConfig {
        provider: RealtimeProviderKind::Livekit,
        server_url: Some(url),
        api_url: None,
        api_key: Some(key.clone()),
        api_secret: Some(Zeroizing::new(secret.clone())),
        ..RealtimeRuntimeConfig::default()
    };
    Some((cfg, key, secret))
}

#[tokio::test]
#[ignore = "requires OMACHINE_REALTIME_LIVE_URL"]
async fn live_docker_livekit_full_control_plane_and_reconciler_e2e() -> TestResult {
    let Some((cfg, api_key, api_secret)) = live_config_from_env() else {
        eprintln!(
            "skipping live_docker_livekit_full_control_plane_and_reconciler_e2e (set OMACHINE_REALTIME_LIVE_TEST=1)"
        );
        return Ok(());
    };

    let direct_provider = default_provider_factory()(&cfg)?;
    let verifier = TokenVerifier::with_api_key(&api_key, &api_secret);
    let cancel = CancelToken::new();

    let h = RealtimeGatewayHarness::start_with_real_provider(cfg).await?;

    // 1. Live `realtime.test_config` probe against Docker `livekit-server`.
    let probe = h.admin.realtime_test_config().await?;
    assert!(probe.ok, "live test_config failed: {}", probe.message);
    assert!(
        !probe.clock_skew_warning,
        "unexpected clock skew: {probe:?}"
    );

    // 2. Open real room (`room.auto_create: false` compatible), verify `ListRooms` & `om` metadata.
    let opened = h
        .browser_ext
        .realtime_session_open(&RealtimeSessionOpenRequest {
            kind: RealtimeSessionKind::Browser,
            title: Some("Live Docker Browser Session".to_owned()),
            resource_key: Some("tab:live-1".to_owned()),
            initial_floor: Some(RealtimeFloorState::AgentOwned),
            metadata: Some(json!({ "env": "docker-e2e" })),
            ..Default::default()
        })
        .await?;
    let sid = opened.session.session_id.clone();
    let room_name = opened.session.room.clone();

    let live_rooms = direct_provider
        .list_rooms(vec![room_name.clone()], &cancel)
        .await?;
    assert_eq!(
        live_rooms.len(),
        1,
        "created room must exist on livekit-server"
    );
    let room_meta: RealtimeRoomMetadataEnvelope = serde_json::from_str(&live_rooms[0].metadata)?;
    assert_eq!(room_meta.om.session_id, sid);
    assert_eq!(room_meta.om.floor.state, RealtimeFloorState::AgentOwned);

    // 3. Multi-window composite joins from same SourceId produce verified LiveKit JWTs.
    let j1 = h
        .admin
        .realtime_session_join(&RealtimeSessionJoinRequest {
            session_id: sid.clone(),
            role: RealtimeJoinRole::Controller,
            display_name: Some("Window A".to_owned()),
            allowed_sources: Vec::new(),
            ttl_secs: Some(90),
            attributes: BTreeMap::from([("window".to_owned(), "a".to_owned())]),
            hidden: false,
        })
        .await?;
    let j2 = h
        .admin
        .realtime_session_join(&RealtimeSessionJoinRequest {
            session_id: sid.clone(),
            role: RealtimeJoinRole::Viewer,
            display_name: Some("Window B".to_owned()),
            allowed_sources: Vec::new(),
            ttl_secs: Some(90),
            attributes: BTreeMap::new(),
            hidden: false,
        })
        .await?;
    assert_ne!(j1.participant_identity, j2.participant_identity);
    let claims1 = verifier.verify(&j1.token)?;
    let claims2 = verifier.verify(&j2.token)?;
    assert_eq!(claims1.video.can_publish_data, Some(false));
    assert_eq!(claims2.video.can_publish, Some(false));

    // 4. Floor acquire -> renew -> release updates LIVE LiveKit Room.metadata!
    let acq = h
        .admin
        .realtime_floor_acquire(&RealtimeFloorAcquireRequest {
            session_id: sid.clone(),
            participant_identity: j1.participant_identity.clone(),
            lease_secs: Some(60),
            force: false,
        })
        .await?;
    assert_eq!(acq.floor.state, RealtimeFloorState::HumanOwned);
    assert_eq!(acq.floor.lease_epoch, 2);

    let after_acq = direct_provider
        .list_rooms(vec![room_name.clone()], &cancel)
        .await?;
    let acq_meta: RealtimeRoomMetadataEnvelope = serde_json::from_str(&after_acq[0].metadata)?;
    assert_eq!(acq_meta.om.floor.state, RealtimeFloorState::HumanOwned);
    assert_eq!(acq_meta.om.floor.lease_epoch, 2);

    let _ = h
        .admin
        .realtime_floor_renew(&RealtimeFloorRenewRequest {
            session_id: sid.clone(),
            lease_epoch: 2,
            lease_secs: Some(120),
        })
        .await?;
    let rel = h
        .admin
        .realtime_floor_release(&RealtimeFloorReleaseRequest {
            session_id: sid.clone(),
            lease_epoch: Some(2),
        })
        .await?;
    assert_eq!(rel.floor.state, RealtimeFloorState::AgentOwned);

    // 5. `session.update`, `session.send_data`, `session.get(include_live = true)`.
    let _ = h
        .browser_ext
        .realtime_session_update(&RealtimeSessionUpdateRequest {
            session_id: sid.clone(),
            title: Some("Live Docker Updated".to_owned()),
            tracks: None,
            metadata: Some(json!({ "env": "docker-e2e", "updated": true })),
        })
        .await?;
    let sent = h
        .admin
        .realtime_session_send_data(&RealtimeSessionSendDataRequest {
            session_id: sid.clone(),
            delivery: RealtimeDataDelivery::Reliable,
            topic: TOPIC_CONTROL_RELIABLE.to_owned(),
            payload: json!({ "kind": "ping", "seq": 1 }),
            destination_identities: Vec::new(),
        })
        .await?;
    assert!(sent.bytes_sent > 0);

    let got = h
        .admin
        .realtime_session_get(&RealtimeSessionGetRequest {
            session_id: sid.clone(),
            include_live: true,
        })
        .await?;
    assert!(got.live_participants.is_some());

    // 6. Live `AgentDispatchService` (`dispatch.{create, list, delete}`).
    let created_disp = h
        .admin
        .realtime_dispatch_create(&RealtimeDispatchCreateRequest {
            session_id: sid.clone(),
            agent_name: "om-test-worker".to_owned(),
            metadata: Some(r#"{"mode":"live"}"#.to_owned()),
        })
        .await?;
    let listed_disp = h
        .admin
        .realtime_dispatch_list(&RealtimeDispatchListRequest {
            session_id: sid.clone(),
        })
        .await?;
    assert!(
        listed_disp
            .dispatches
            .iter()
            .any(|d| d.dispatch_id == created_disp.dispatch.dispatch_id)
    );
    let _ = h
        .admin
        .realtime_dispatch_delete(&RealtimeDispatchDeleteRequest {
            session_id: sid.clone(),
            dispatch_id: created_disp.dispatch.dispatch_id,
        })
        .await?;

    // 7. Reconciler multi-tenant safety on real `livekit-server`:
    //    - Create one foreign non-O-Machine room (`foreign-live-room`)
    //    - Create one zombie `om-*` room with OUR `machine_id`
    //    - Run `reconcile_once()` -> ONLY local zombie is deleted; foreign room survives!
    let status = h.admin.realtime_status().await?;
    let local_machine_id = status.machine_id.ok_or("machine_id not resolved")?;
    let foreign_room = "foreign-live-room-preserve";
    let local_zombie = "om-rt_live_zombie_reap";

    let _ = direct_provider
        .create_room(
            &CreateRoomSpec {
                name: foreign_room.to_owned(),
                metadata: r#"{"third_party":true}"#.to_owned(),
                empty_timeout_secs: 60,
                departure_timeout_secs: 15,
                max_participants: 0,
                min_playout_delay_ms: None,
                max_playout_delay_ms: None,
            },
            &cancel,
        )
        .await?;
    let zombie_meta = serde_json::to_string(&RealtimeRoomMetadataEnvelope {
        om: RealtimeRoomMetadata {
            schema: ROOM_METADATA_SCHEMA_VERSION,
            machine_id: local_machine_id,
            session_id: "rt_live_zombie_reap".to_owned(),
            kind: RealtimeSessionKind::Custom,
            resource_key: None,
            floor: RealtimeFloorLease {
                state: RealtimeFloorState::Released,
                lease_epoch: 1,
                default_state: RealtimeFloorState::Released,
                holder_source_id: None,
                holder_participant_identity: None,
                expires_at_ms: None,
                updated_at_ms: 0,
            },
            app_meta: None,
        },
    })?;
    let _ = direct_provider
        .create_room(
            &CreateRoomSpec {
                name: local_zombie.to_owned(),
                metadata: zombie_meta,
                empty_timeout_secs: 60,
                departure_timeout_secs: 15,
                max_participants: 0,
                min_playout_delay_ms: None,
                max_playout_delay_ms: None,
            },
            &cancel,
        )
        .await?;

    let rep = h.manager.reconcile_once(&cancel).await?;
    assert_eq!(rep.zombie_rooms_reaped, 1);

    let after_reconcile = direct_provider
        .list_rooms(
            vec![foreign_room.to_owned(), local_zombie.to_owned()],
            &cancel,
        )
        .await?;
    assert!(
        after_reconcile.iter().any(|r| r.name == foreign_room),
        "foreign room MUST NOT be deleted by reconciler"
    );
    assert!(
        !after_reconcile.iter().any(|r| r.name == local_zombie),
        "local zombie room MUST be deleted by reconciler"
    );

    // 8. Clean up both the session room and foreign test room.
    let closed = h
        .browser_ext
        .realtime_session_close(&RealtimeSessionCloseRequest {
            session_id: sid,
            reason: Some("live_e2e_done".to_owned()),
        })
        .await?;
    assert!(closed.closed_now);
    let _ = direct_provider.delete_room(foreign_room, &cancel).await;

    h.shutdown().await;
    Ok(())
}
