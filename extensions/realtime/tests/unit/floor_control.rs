// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for CAS Floor Control concurrency, full-permission SFU sync, Room Metadata
//! mirroring, `renew` epoch invariants, operator `force` preemption, and deterministic TTL reaping.

use std::collections::BTreeMap;

use om_ext_realtime::{
    CONTROL_FLOOR_ACQUIRE, CONTROL_FLOOR_RELEASE, CONTROL_FLOOR_RENEW, CONTROL_SESSION_JOIN,
    CONTROL_SESSION_OPEN, CONTROL_SESSION_REFRESH_TOKEN, RealtimeFloorAcquireRequest,
    RealtimeFloorReleaseRequest, RealtimeFloorRenewRequest, RealtimeFloorResponse,
    RealtimeFloorState, RealtimeJoinOffer, RealtimeJoinRole, RealtimeRoomMetadataEnvelope,
    RealtimeSessionKind, RealtimeSessionOpenRequest, RealtimeSessionOpenResponse,
    RealtimeSessionRefreshTokenRequest, SIGNAL_FLOOR_CHANGED,
};
use proto::{Actor, ExtensionId, SourceId};
use sdk::CancelToken;

use crate::{TestResult, UnitHarness};

#[tokio::test]
async fn floor_control_cas_concurrency_preemption_and_full_permission_sync() -> TestResult {
    let h = UnitHarness::new();
    let browser_ext = Actor::Extension {
        id: ExtensionId::new("browser")?,
    };
    let op_a = Actor::Control {
        source_id: SourceId::new("cli:op_a")?,
    };
    let op_b = Actor::Control {
        source_id: SourceId::new("cli:op_b")?,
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
                &browser_ext,
                &cancel,
            )
            .await?,
    )?;
    let sid = open.session.session_id.clone();
    assert_eq!(open.session.floor.state, RealtimeFloorState::AgentOwned);
    assert_eq!(open.session.floor.lease_epoch, 1);

    let ctrl_a = join(&h, &sid, RealtimeJoinRole::Controller, &op_a, &cancel).await?;
    let ctrl_b = join(&h, &sid, RealtimeJoinRole::Controller, &op_b, &cancel).await?;
    let viewer = join(&h, &sid, RealtimeJoinRole::Viewer, &op_a, &cancel).await?;

    let Err(viewer_err) = h
        .manager
        .handle_control(
            CONTROL_FLOOR_ACQUIRE,
            serde_json::to_value(RealtimeFloorAcquireRequest {
                session_id: sid.clone(),
                participant_identity: viewer.participant_identity.clone(),
                lease_secs: Some(60),
                force: false,
            })?,
            &op_a,
            &cancel,
        )
        .await
    else {
        return Err("viewer must not acquire floor".into());
    };
    assert_eq!(viewer_err.code(), "unauthorized");

    let body_a = serde_json::to_value(RealtimeFloorAcquireRequest {
        session_id: sid.clone(),
        participant_identity: ctrl_a.participant_identity.clone(),
        lease_secs: Some(60),
        force: false,
    })?;
    let body_b = serde_json::to_value(RealtimeFloorAcquireRequest {
        session_id: sid.clone(),
        participant_identity: ctrl_b.participant_identity.clone(),
        lease_secs: Some(60),
        force: false,
    })?;
    let mgr_a = std::sync::Arc::clone(&h.manager);
    let mgr_b = std::sync::Arc::clone(&h.manager);
    let (res_a, res_b) = tokio::join!(
        mgr_a.handle_control(CONTROL_FLOOR_ACQUIRE, body_a, &op_a, &cancel),
        mgr_b.handle_control(CONTROL_FLOOR_ACQUIRE, body_b, &op_b, &cancel),
    );

    let (winner_id, loser_id, winner_actor, loser_actor, win_raw) = match (res_a, res_b) {
        (Ok(ok), Err(err)) => {
            assert_eq!(err.code(), "conflict");
            (
                &ctrl_a.participant_identity,
                &ctrl_b.participant_identity,
                &op_a,
                &op_b,
                ok,
            )
        }
        (Err(err), Ok(ok)) => {
            assert_eq!(err.code(), "conflict");
            (
                &ctrl_b.participant_identity,
                &ctrl_a.participant_identity,
                &op_b,
                &op_a,
                ok,
            )
        }
        other => return Err(format!("expected 1 winner + 1 conflict, got {other:?}").into()),
    };
    let acquired: RealtimeFloorResponse = serde_json::from_value(win_raw)?;
    assert_eq!(acquired.floor.state, RealtimeFloorState::HumanOwned);
    assert_eq!(acquired.floor.lease_epoch, 2);
    assert_eq!(
        acquired.floor.holder_participant_identity.as_deref(),
        Some(winner_id.as_str())
    );

    let room_meta: RealtimeRoomMetadataEnvelope = serde_json::from_str(
        &h.provider
            .room_metadata(&open.session.room)
            .ok_or("room metadata missing")?,
    )?;
    assert_eq!(room_meta.om.floor.lease_epoch, 2);
    assert_eq!(room_meta.om.floor.state, RealtimeFloorState::HumanOwned);

    h.clock.advance_secs(20);
    let renewed: RealtimeFloorResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_FLOOR_RENEW,
                serde_json::to_value(RealtimeFloorRenewRequest {
                    session_id: sid.clone(),
                    lease_epoch: 2,
                    lease_secs: Some(120),
                })?,
                winner_actor,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(renewed.floor.lease_epoch, 2);
    assert!(renewed.floor.expires_at_ms > acquired.floor.expires_at_ms);

    let Err(stale_err) = h
        .manager
        .handle_control(
            CONTROL_FLOOR_RENEW,
            serde_json::to_value(RealtimeFloorRenewRequest {
                session_id: sid.clone(),
                lease_epoch: 1,
                lease_secs: Some(60),
            })?,
            winner_actor,
            &cancel,
        )
        .await
    else {
        return Err("stale lease_epoch must fail".into());
    };
    assert_eq!(stale_err.code(), "conflict");

    let preempted: RealtimeFloorResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_FLOOR_ACQUIRE,
                serde_json::to_value(RealtimeFloorAcquireRequest {
                    session_id: sid.clone(),
                    participant_identity: loser_id.clone(),
                    lease_secs: Some(45),
                    force: true,
                })?,
                loser_actor,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(preempted.floor.lease_epoch, 3);
    assert_eq!(
        preempted.floor.holder_participant_identity.as_deref(),
        Some(loser_id.as_str())
    );

    let updates = h
        .provider
        .participant_updates
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let winner_revoke = updates
        .iter()
        .rev()
        .find(|u| u.identity == *winner_id)
        .ok_or("prior holder permission update missing")?;
    assert!(winner_revoke.spec.permissions.can_subscribe);
    assert!(!winner_revoke.spec.permissions.can_publish);
    assert!(!winner_revoke.spec.permissions.can_publish_data);

    h.signals.clear();
    let released: RealtimeFloorResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_FLOOR_RELEASE,
                serde_json::to_value(RealtimeFloorReleaseRequest {
                    session_id: sid,
                    lease_epoch: Some(3),
                })?,
                loser_actor,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(released.floor.state, RealtimeFloorState::AgentOwned);
    assert_eq!(released.floor.lease_epoch, 4);
    assert!(released.floor.holder_participant_identity.is_none());
    assert!(
        h.signals
            .snapshot()
            .iter()
            .any(|(name, _)| name == SIGNAL_FLOOR_CHANGED)
    );
    Ok(())
}

#[tokio::test]
async fn floor_lease_ttl_expiry_is_reaped_deterministically_by_reconciler() -> TestResult {
    let h = UnitHarness::new();
    let owner = Actor::Extension {
        id: ExtensionId::new("robot")?,
    };
    let op = Actor::Control {
        source_id: SourceId::new("cli:pilot")?,
    };
    let cancel = CancelToken::new();

    let open: RealtimeSessionOpenResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_OPEN,
                serde_json::to_value(RealtimeSessionOpenRequest {
                    kind: RealtimeSessionKind::Robot,
                    initial_floor: Some(RealtimeFloorState::AgentOwned),
                    ..Default::default()
                })?,
                &owner,
                &cancel,
            )
            .await?,
    )?;
    let sid = open.session.session_id.clone();
    let pilot = join(&h, &sid, RealtimeJoinRole::Controller, &op, &cancel).await?;

    let _ = h
        .manager
        .handle_control(
            CONTROL_FLOOR_ACQUIRE,
            serde_json::to_value(RealtimeFloorAcquireRequest {
                session_id: sid.clone(),
                participant_identity: pilot.participant_identity.clone(),
                lease_secs: Some(30),
                force: false,
            })?,
            &op,
            &cancel,
        )
        .await?;

    h.signals.clear();
    h.clock.advance_secs(31);
    let report = h.manager.reconcile_once(&cancel).await?;
    assert_eq!(report.expired_floors_reaped, 1);

    let room_meta: RealtimeRoomMetadataEnvelope = serde_json::from_str(
        &h.provider
            .room_metadata(&open.session.room)
            .ok_or("room metadata missing")?,
    )?;
    assert_eq!(room_meta.om.floor.state, RealtimeFloorState::AgentOwned);
    assert_eq!(room_meta.om.floor.lease_epoch, 3);
    assert!(
        h.signals
            .snapshot()
            .iter()
            .any(|(name, _)| name == SIGNAL_FLOOR_CHANGED)
    );
    Ok(())
}

#[tokio::test]
async fn expired_floor_blocks_stale_refresh_data_grant_and_supports_agent_floor() -> TestResult {
    let h = UnitHarness::new();
    let voice_ext = Actor::Extension {
        id: ExtensionId::new("voice")?,
    };
    let op = Actor::Control {
        source_id: SourceId::new("cli:human")?,
    };
    let cancel = CancelToken::new();

    let open: RealtimeSessionOpenResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_OPEN,
                serde_json::to_value(RealtimeSessionOpenRequest {
                    kind: RealtimeSessionKind::Voice,
                    initial_floor: Some(RealtimeFloorState::Released),
                    ..Default::default()
                })?,
                &voice_ext,
                &cancel,
            )
            .await?,
    )?;
    let sid = open.session.session_id.clone();

    // 1. Agent acquires floor on Released room -> AgentOwned, renewable, and expires cleanly.
    let agent = join(&h, &sid, RealtimeJoinRole::Agent, &voice_ext, &cancel).await?;
    let agent_floor: RealtimeFloorResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_FLOOR_ACQUIRE,
                serde_json::to_value(RealtimeFloorAcquireRequest {
                    session_id: sid.clone(),
                    participant_identity: agent.participant_identity.clone(),
                    lease_secs: Some(30),
                    force: false,
                })?,
                &voice_ext,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(agent_floor.floor.state, RealtimeFloorState::AgentOwned);
    assert_eq!(agent_floor.floor.lease_epoch, 2);

    let agent_renewed: RealtimeFloorResponse = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_FLOOR_RENEW,
                serde_json::to_value(RealtimeFloorRenewRequest {
                    session_id: sid.clone(),
                    lease_epoch: 2,
                    lease_secs: Some(45),
                })?,
                &voice_ext,
                &cancel,
            )
            .await?,
    )?;
    assert_eq!(agent_renewed.floor.state, RealtimeFloorState::AgentOwned);
    assert_eq!(agent_renewed.floor.lease_epoch, 2);

    h.clock.advance_secs(46);
    let reaped = h.manager.reconcile_once(&cancel).await?;
    assert_eq!(reaped.expired_floors_reaped, 1);

    // 2. Controller acquires floor, lease expires BEFORE reconciler runs, refresh_token clamps
    //    `can_publish_data` back to `false` instead of smuggling stale write permission.
    let ctrl = join(&h, &sid, RealtimeJoinRole::Controller, &op, &cancel).await?;
    let _ = h
        .manager
        .handle_control(
            CONTROL_FLOOR_ACQUIRE,
            serde_json::to_value(RealtimeFloorAcquireRequest {
                session_id: sid.clone(),
                participant_identity: ctrl.participant_identity.clone(),
                lease_secs: Some(20),
                force: false,
            })?,
            &op,
            &cancel,
        )
        .await?;

    h.clock.advance_secs(21);
    let _refreshed: RealtimeJoinOffer = serde_json::from_value(
        h.manager
            .handle_control(
                CONTROL_SESSION_REFRESH_TOKEN,
                serde_json::to_value(RealtimeSessionRefreshTokenRequest {
                    session_id: sid,
                    participant_identity: ctrl.participant_identity.clone(),
                    ttl_secs: Some(60),
                })?,
                &op,
                &cancel,
            )
            .await?,
    )?;
    let last_mint = h
        .provider
        .minted_specs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .last()
        .cloned()
        .ok_or("expected minted token spec")?;
    assert_eq!(last_mint.participant_identity, ctrl.participant_identity);
    assert!(!last_mint.permissions.can_publish_data);
    Ok(())
}

async fn join(
    h: &UnitHarness,
    session_id: &str,
    role: RealtimeJoinRole,
    actor: &Actor,
    cancel: &CancelToken,
) -> std::result::Result<RealtimeJoinOffer, Box<dyn std::error::Error>> {
    let raw = h
        .manager
        .handle_control(
            CONTROL_SESSION_JOIN,
            serde_json::to_value(om_ext_realtime::RealtimeSessionJoinRequest {
                session_id: session_id.to_owned(),
                role,
                display_name: None,
                allowed_sources: Vec::new(),
                ttl_secs: None,
                attributes: BTreeMap::new(),
                hidden: false,
            })?,
            actor,
            cancel,
        )
        .await?;
    Ok(serde_json::from_value(raw)?)
}
