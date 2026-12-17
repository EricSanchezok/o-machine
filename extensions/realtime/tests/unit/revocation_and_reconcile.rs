// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `Signal::TokenRevoked` 4-reason eviction matrix & transient SFU retry,
//! `machine_id`-scoped zombie room reaping (multi-tenant safety), `close_when_owner_leaves`, hard
//! `max_duration_secs` expiry, and `ConfigChanged` cluster draining.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use om_ext_realtime::provider::ProviderRoomInfo;
use om_ext_realtime::{
    CONFIG_KEY_API_KEY, CONFIG_KEY_API_SECRET, CONFIG_KEY_SERVER_URL, CONTROL_FLOOR_ACQUIRE,
    CONTROL_SESSION_GET, CONTROL_SESSION_JOIN, CONTROL_SESSION_OPEN, CONTROL_SESSION_REFRESH_TOKEN,
    ROOM_METADATA_SCHEMA_VERSION, RealtimeCloseReason, RealtimeFloorAcquireRequest,
    RealtimeFloorLease, RealtimeFloorState, RealtimeJoinOffer, RealtimeJoinRole,
    RealtimeLiveParticipant, RealtimeRoomMetadata, RealtimeRoomMetadataEnvelope,
    RealtimeSessionGetRequest, RealtimeSessionGetResponse, RealtimeSessionJoinRequest,
    RealtimeSessionKind, RealtimeSessionOpenRequest, RealtimeSessionOpenResponse,
    RealtimeSessionRefreshTokenRequest, RealtimeSessionStatus, SIGNAL_FLOOR_CHANGED,
    SIGNAL_PARTICIPANT_EVICTED, SIGNAL_SESSION_CLOSED,
};
use proto::signal::TokenRevocationReason;
use proto::{Actor, ExtensionConfigSnapshot, ExtensionId, SourceId};
use sdk::CancelToken;
use serde_json::json;

use crate::{TestResult, UnitHarness};

#[tokio::test]
async fn token_revoked_matrix_protects_graceful_rotation_and_evicts_emergency_revocation()
-> TestResult {
    let h = UnitHarness::new();
    let owner = Actor::Extension {
        id: ExtensionId::new("browser")?,
    };
    let device_src = SourceId::new("ios:iphone")?;
    let device_actor = Actor::Control {
        source_id: device_src.clone(),
    };
    let cancel = CancelToken::new();

    let open: RealtimeSessionOpenResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_OPEN,
                serde_json::to_value(RealtimeSessionOpenRequest {
                    kind: RealtimeSessionKind::Browser,
                    initial_floor: Some(RealtimeFloorState::AgentOwned),
                    ..Default::default()
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    let sid = open.session.session_id.clone();

    let join1: RealtimeJoinOffer = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_JOIN,
                serde_json::to_value(RealtimeSessionJoinRequest {
                    session_id: sid.clone(),
                    role: RealtimeJoinRole::Controller,
                    display_name: None,
                    allowed_sources: Vec::new(),
                    ttl_secs: None,
                    attributes: BTreeMap::new(),
                    hidden: false,
                })?,
                &device_actor,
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
                    role: RealtimeJoinRole::Viewer,
                    display_name: None,
                    allowed_sources: Vec::new(),
                    ttl_secs: None,
                    attributes: BTreeMap::new(),
                    hidden: false,
                })?,
                &device_actor,
                &cancel,
            )
            .await?,
    )?;

    let _ = h
        .manager
        .handle_control(
            CONTROL_FLOOR_ACQUIRE,
            serde_json::to_value(RealtimeFloorAcquireRequest {
                session_id: sid.clone(),
                participant_identity: join1.participant_identity.clone(),
                lease_secs: Some(60),
                force: false,
            })?,
            &device_actor,
            &cancel,
        )
        .await?;

    for reason in [
        TokenRevocationReason::Rotated,
        TokenRevocationReason::Expired,
    ] {
        let outcome = h
            .manager
            .handle_token_revoked("tok_old", &device_src, reason, true, &cancel)
            .await?;
        assert!(outcome.ignored_graceful_rotation);
        assert_eq!(outcome.evicted_identities, Vec::<String>::new());
    }
    assert!(
        h.provider
            .removals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );

    h.signals.clear();
    let outcome = h
        .manager
        .handle_token_revoked(
            "tok_compromised",
            &device_src,
            TokenRevocationReason::Revoked,
            true,
            &cancel,
        )
        .await?;
    assert!(!outcome.ignored_graceful_rotation);
    assert_eq!(outcome.evicted_identities.len(), 2);
    assert!(
        outcome
            .evicted_identities
            .contains(&join1.participant_identity)
    );
    assert!(
        outcome
            .evicted_identities
            .contains(&join2.participant_identity)
    );

    let removals = h
        .provider
        .removals
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(removals.len(), 2);
    assert!(
        removals
            .iter()
            .all(|r| r.revoke_token_ts_ms == Some(1_760_000_000_000))
    );

    let signals = h.signals.snapshot();
    assert!(signals.iter().any(|(n, _)| n == SIGNAL_FLOOR_CHANGED));
    assert_eq!(
        signals
            .iter()
            .filter(|(n, _)| n == SIGNAL_PARTICIPANT_EVICTED)
            .count(),
        2
    );

    // 3. Defense-in-depth for self-hosted OSS `livekit-server`: if an evicted identity reconnects
    //    using a cached unexpired JWT, `reconcile_once()` catches and re-evicts it automatically!
    h.provider.set_live_participants(
        &open.session.room,
        vec![RealtimeLiveParticipant {
            sid: "PA_rogue_reconnect".to_owned(),
            identity: join1.participant_identity.clone(),
            name: "Rogue Reconnect".to_owned(),
            state: "active".to_owned(),
            kind: "standard".to_owned(),
            joined_at: 1_760_000_005,
            attributes: BTreeMap::new(),
            tracks: Vec::new(),
        }],
    );
    let rep = h.manager.reconcile_once(&cancel).await?;
    assert_eq!(rep.revoked_reconnects_re_evicted, 1);
    let total_removals = h
        .provider
        .removals
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    assert_eq!(total_removals, 3);
    Ok(())
}

#[tokio::test]
async fn token_revoked_retries_transient_sfu_errors_with_backoff() -> TestResult {
    let h = UnitHarness::new();
    let src = SourceId::new("cli:flaky")?;
    let actor = Actor::Control {
        source_id: src.clone(),
    };
    let cancel = CancelToken::new();

    let open: RealtimeSessionOpenResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_OPEN,
                serde_json::to_value(RealtimeSessionOpenRequest::default())?,
                &actor,
                &cancel,
            )
            .await?,
    )?;
    let pid = open
        .join_offer
        .ok_or("missing join offer")?
        .participant_identity;

    h.provider.fail_remove_attempts.store(2, Ordering::SeqCst);

    let outcome = h
        .manager
        .handle_token_revoked(
            "tok_last",
            &src,
            TokenRevocationReason::Expired,
            false,
            &cancel,
        )
        .await?;
    assert_eq!(outcome.scheduled_retries, 1);

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !h
                .provider
                .removals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
            {
                break;
            }
            h.provider.removal_notify.notified().await;
        }
    })
    .await
    .map_err(|_| "transient SFU retry did not complete within 2s")?;

    let removals = h
        .provider
        .removals
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(removals.len(), 1);
    assert_eq!(removals[0].identity, pid);
    h.manager.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn reconciler_scopes_zombies_to_local_machine_id_and_enforces_lifecycle_policies()
-> TestResult {
    let h = UnitHarness::new();
    let owner = Actor::Extension {
        id: ExtensionId::new("browser")?,
    };
    let cancel = CancelToken::new();

    h.provider.insert_external_room(ProviderRoomInfo {
        sid: "RM_zombie".to_owned(),
        name: "om-rt_zombie_local".to_owned(),
        metadata: serde_json::to_string(&RealtimeRoomMetadataEnvelope {
            om: RealtimeRoomMetadata {
                schema: ROOM_METADATA_SCHEMA_VERSION,
                machine_id: "mach_local_alpha".to_owned(),
                session_id: "rt_zombie_local".to_owned(),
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
        })?,
        num_participants: 0,
        creation_time: 1_760_000_000,
    });
    h.provider.insert_external_room(ProviderRoomInfo {
        sid: "RM_foreign".to_owned(),
        name: "om-rt_foreign_tenant".to_owned(),
        metadata: serde_json::to_string(&RealtimeRoomMetadataEnvelope {
            om: RealtimeRoomMetadata {
                schema: ROOM_METADATA_SCHEMA_VERSION,
                machine_id: "mach_other_tenant".to_owned(),
                session_id: "rt_foreign_tenant".to_owned(),
                kind: RealtimeSessionKind::Voice,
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
        })?,
        num_participants: 1,
        creation_time: 1_760_000_000,
    });
    h.provider.insert_external_room(ProviderRoomInfo {
        sid: "RM_external".to_owned(),
        name: "third-party-video-call".to_owned(),
        metadata: "{}".to_owned(),
        num_participants: 2,
        creation_time: 1_760_000_000,
    });

    let open: RealtimeSessionOpenResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_OPEN,
                serde_json::to_value(RealtimeSessionOpenRequest {
                    kind: RealtimeSessionKind::Browser,
                    max_duration_secs: Some(600),
                    close_when_owner_leaves: true,
                    ..Default::default()
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    let owner_pid = open
        .join_offer
        .as_ref()
        .ok_or("missing join offer")?
        .participant_identity
        .clone();

    let rep1 = h.manager.reconcile_once(&cancel).await?;
    assert_eq!(rep1.zombie_rooms_reaped, 1);
    assert_eq!(rep1.owner_left_sessions_closed, 0);
    assert!(!h.provider.room_exists("om-rt_zombie_local"));
    assert!(h.provider.room_exists("om-rt_foreign_tenant"));
    assert!(h.provider.room_exists("third-party-video-call"));
    assert!(h.provider.room_exists(&open.session.room));

    h.provider.set_live_participants(
        &open.session.room,
        vec![RealtimeLiveParticipant {
            sid: "PA_owner".to_owned(),
            identity: owner_pid,
            name: "Browser".to_owned(),
            state: "active".to_owned(),
            kind: "standard".to_owned(),
            joined_at: 1_760_000_010,
            attributes: BTreeMap::new(),
            tracks: Vec::new(),
        }],
    );
    let rep2 = h.manager.reconcile_once(&cancel).await?;
    assert_eq!(rep2.owner_left_sessions_closed, 0);

    h.provider
        .set_live_participants(&open.session.room, Vec::new());
    let rep3 = h.manager.reconcile_once(&cancel).await?;
    assert_eq!(rep3.owner_left_sessions_closed, 1);
    assert!(!h.provider.room_exists(&open.session.room));

    let got: RealtimeSessionGetResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_GET,
                serde_json::to_value(RealtimeSessionGetRequest {
                    session_id: open.session.session_id,
                    include_live: false,
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(got.session.status, RealtimeSessionStatus::Closed);
    assert_eq!(
        got.session.close_reason,
        Some(RealtimeCloseReason::OwnerLeft)
    );
    Ok(())
}

#[tokio::test]
async fn config_changed_cluster_swap_drains_old_sessions_without_breaking_refresh() -> TestResult {
    let h = UnitHarness::new();
    let op = Actor::Control {
        source_id: SourceId::new("cli:op")?,
    };
    let cancel = CancelToken::new();

    let open: RealtimeSessionOpenResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_OPEN,
                serde_json::to_value(RealtimeSessionOpenRequest::default())?,
                &op,
                &cancel,
            )
            .await?,
    )?;
    let sid = open.session.session_id.clone();
    let pid = open
        .join_offer
        .ok_or("missing join offer")?
        .participant_identity;

    let mut values = BTreeMap::new();
    values.insert(
        CONFIG_KEY_SERVER_URL.to_owned(),
        json!("wss://lk-secondary.example.com"),
    );
    values.insert(CONFIG_KEY_API_KEY.to_owned(), json!("API_SECONDARY"));
    let mut secrets = BTreeMap::new();
    secrets.insert(
        CONFIG_KEY_API_SECRET.to_owned(),
        "secondary_secret_key_at_least_32_bytes".to_owned(),
    );
    h.manager
        .apply_config_snapshot(&ExtensionConfigSnapshot {
            extension_id: "realtime".to_owned(),
            schema_version: 1,
            revision: 2,
            values,
            secrets,
        })
        .await;

    let Err(join_err) = h
        .manager
        .handle_control(
            CONTROL_SESSION_JOIN,
            serde_json::to_value(RealtimeSessionJoinRequest {
                session_id: sid.clone(),
                role: RealtimeJoinRole::Viewer,
                display_name: None,
                allowed_sources: Vec::new(),
                ttl_secs: None,
                attributes: BTreeMap::new(),
                hidden: false,
            })?,
            &op,
            &cancel,
        )
        .await
    else {
        return Err("draining session must refuse new joins".into());
    };
    assert_eq!(join_err.code(), "conflict");

    let refreshed: RealtimeJoinOffer = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_REFRESH_TOKEN,
                serde_json::to_value(RealtimeSessionRefreshTokenRequest {
                    session_id: sid,
                    participant_identity: pid,
                    ttl_secs: Some(60),
                })?,
                &op,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(refreshed.url, "wss://lk-primary.example.com");

    h.provider.drop_room_silently(&open.session.room);
    h.signals.clear();
    let rep = h.manager.reconcile_once(&cancel).await?;
    assert_eq!(rep.draining_sessions_closed, 1);
    assert!(
        h.signals
            .snapshot()
            .iter()
            .any(|(n, _)| n == SIGNAL_SESSION_CLOSED)
    );
    Ok(())
}
