// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Mutual-exclusion Floor Control arbiter backed by atomic `StateStore` CAS `lease_epoch`,
//! full-permission `LiveKit` `UpdateParticipant` synchronization, and `om.floor` Room Metadata
//! mirroring for late-joining participants.

use std::collections::BTreeMap;
use std::sync::Arc;

use proto::{Actor, SourceId, Value};
use sdk::CancelToken;
use tracing::{debug, warn};

use crate::config::{MAX_FLOOR_LEASE_SECS, MIN_FLOOR_LEASE_SECS};
use crate::contract::{
    RealtimeError, RealtimeFloorChangedSignal, RealtimeFloorLease, RealtimeFloorState,
    RealtimeJoinRole, RealtimeParticipantPermissions, RealtimeSessionKind, RealtimeSessionRecord,
    RealtimeSessionStatus, Result,
};
use crate::provider::{ParticipantUpdateSpec, RealtimeProvider};
use crate::state::{RealtimeClock, SessionStore, build_room_metadata_json};

/// Outcome of a Floor Control mutation used to drive `SIGNAL_FLOOR_CHANGED` emission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FloorTransition {
    pub(crate) session_id: String,
    pub(crate) room: String,
    pub(crate) kind: RealtimeSessionKind,
    pub(crate) owner_source_id: SourceId,
    pub(crate) resource_key: Option<String>,
    pub(crate) metadata: Option<Value>,
    pub(crate) floor: RealtimeFloorLease,
    pub(crate) changed: bool,
}

impl FloorTransition {
    #[must_use]
    pub(crate) fn from_session(session: &RealtimeSessionRecord, changed: bool) -> Self {
        Self {
            session_id: session.session_id.clone(),
            room: session.room.clone(),
            kind: session.kind,
            owner_source_id: session.owner_source_id.clone(),
            resource_key: session.resource_key.clone(),
            metadata: session.metadata.clone(),
            floor: session.floor.clone(),
            changed,
        }
    }

    #[must_use]
    pub(crate) fn to_signal(&self) -> RealtimeFloorChangedSignal {
        RealtimeFloorChangedSignal {
            session_id: self.session_id.clone(),
            room: self.room.clone(),
            kind: self.kind,
            owner_source_id: self.owner_source_id.clone(),
            resource_key: self.resource_key.clone(),
            metadata: self.metadata.clone(),
            floor: self.floor.clone(),
        }
    }
}

/// Authoritative identity derived from `ExtensionCallContext::actor()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallerIdentity {
    pub(crate) source_id: SourceId,
    pub(crate) actor_kind: &'static str,
    pub(crate) is_operator: bool,
}

impl CallerIdentity {
    pub(crate) fn from_actor(actor: &Actor) -> Result<Self> {
        match actor {
            Actor::Control { source_id } => Ok(Self {
                source_id: source_id.clone(),
                actor_kind: "control",
                is_operator: true,
            }),
            Actor::Extension { id } => {
                let source_id = SourceId::new(format!("ext:{id}")).map_err(|err| {
                    RealtimeError::InvalidArgument(format!("invalid extension source_id: {err}"))
                })?;
                Ok(Self {
                    source_id,
                    actor_kind: "extension",
                    is_operator: false,
                })
            }
            other => Err(RealtimeError::Unauthorized(format!(
                "realtime control actions require Control or Extension actor (got '{other}')"
            ))),
        }
    }
}

pub(crate) struct PendingParticipantSync {
    identity: String,
    permissions: RealtimeParticipantPermissions,
    display_name: Option<String>,
}

/// Parameters for [`FloorController::acquire`].
pub(crate) struct FloorAcquireInput<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) caller: &'a CallerIdentity,
    pub(crate) participant_identity: &'a str,
    pub(crate) lease_secs: u64,
    pub(crate) force: bool,
}

/// Atomic CAS Floor Control state machine.
pub(crate) struct FloorController {
    store: Arc<SessionStore>,
    clock: Arc<dyn RealtimeClock>,
}

impl FloorController {
    #[must_use]
    pub(crate) fn new(store: Arc<SessionStore>, clock: Arc<dyn RealtimeClock>) -> Self {
        Self { store, clock }
    }

    /// Acquires exclusive `HumanOwned` floor control for `participant_identity`.
    ///
    /// - Enforces strict CAS mutual exclusion unless `force = true` by an operator or the prior
    ///   lease has expired.
    /// - Preserves every sibling permission (`can_subscribe`, `can_publish`, `allowed_sources`,
    ///   `hidden`, `is_agent`) on every `UpdateParticipant` call.
    /// - Mirrors updated `om.floor` into `LiveKit` `Room.metadata` so late joiners observe it.
    pub(crate) async fn acquire(
        &self,
        provider: &dyn RealtimeProvider,
        input: FloorAcquireInput<'_>,
        cancel: &CancelToken,
    ) -> Result<FloorTransition> {
        let clamped_ttl = validate_lease_secs(input.lease_secs)?;
        let now_ms = self.clock.now_ms();
        let ttl_ms = i64::try_from(clamped_ttl.saturating_mul(1_000)).unwrap_or(i64::MAX);
        let new_expires_at_ms = now_ms.saturating_add(ttl_ms);

        let (updated_session, (syncs, changed)) = self
            .store
            .update_session_cas(input.session_id, |session| {
                apply_floor_acquire(session, &input, now_ms, new_expires_at_ms)
            })
            .await?;

        sync_floor_to_sfu(provider, &updated_session, &syncs, cancel).await?;
        Ok(FloorTransition::from_session(&updated_session, changed))
    }

    /// Extends the active floor lease matching `lease_epoch` without bumping `lease_epoch`.
    pub(crate) async fn renew(
        &self,
        provider: &dyn RealtimeProvider,
        session_id: &str,
        caller: &CallerIdentity,
        lease_epoch: u64,
        lease_secs: u64,
        cancel: &CancelToken,
    ) -> Result<FloorTransition> {
        let clamped_ttl = validate_lease_secs(lease_secs)?;
        let now_ms = self.clock.now_ms();
        let ttl_ms = i64::try_from(clamped_ttl.saturating_mul(1_000)).unwrap_or(i64::MAX);
        let new_expires_at_ms = now_ms.saturating_add(ttl_ms);

        let (updated_session, ()) = self
            .store
            .update_session_cas(session_id, |session| {
                if session.status == RealtimeSessionStatus::Closed {
                    return Err(RealtimeError::Conflict(format!(
                        "cannot renew floor on closed session '{}'",
                        session.session_id
                    )));
                }
                if session.floor.holder_participant_identity.is_none() {
                    return Err(RealtimeError::Conflict(
                        "floor does not currently have an active renewable lease".to_owned(),
                    ));
                }
                if is_lease_expired(&session.floor, now_ms) {
                    return Err(RealtimeError::Conflict(
                        "floor lease has already expired; re-acquire floor control".to_owned(),
                    ));
                }
                if session.floor.lease_epoch != lease_epoch {
                    return Err(RealtimeError::Conflict(format!(
                        "stale lease_epoch {lease_epoch} (current is {})",
                        session.floor.lease_epoch
                    )));
                }
                if !caller.is_operator
                    && session.floor.holder_source_id.as_ref() != Some(&caller.source_id)
                {
                    return Err(RealtimeError::Unauthorized(format!(
                        "caller '{}' does not hold the current floor lease",
                        caller.source_id
                    )));
                }

                session.floor.expires_at_ms = Some(new_expires_at_ms);
                session.floor.updated_at_ms = now_ms;
                session.updated_at_ms = now_ms;
                Ok(())
            })
            .await?;

        sync_floor_to_sfu(provider, &updated_session, &[], cancel).await?;
        Ok(FloorTransition::from_session(&updated_session, false))
    }

    /// Releases `HumanOwned` floor control back to `default_state` and revokes the holder's
    /// temporary `Controller` `can_publish_data` grant while preserving media subscriptions.
    pub(crate) async fn release(
        &self,
        provider: &dyn RealtimeProvider,
        session_id: &str,
        caller: &CallerIdentity,
        expected_epoch: Option<u64>,
        cancel: &CancelToken,
    ) -> Result<FloorTransition> {
        let now_ms = self.clock.now_ms();
        let (updated_session, (syncs, changed)) = self
            .store
            .update_session_cas(session_id, |session| {
                if session.status == RealtimeSessionStatus::Closed {
                    return Err(RealtimeError::Conflict(format!(
                        "cannot release floor on closed session '{}'",
                        session.session_id
                    )));
                }
                if let Some(expected) = expected_epoch
                    && session.floor.lease_epoch != expected
                {
                    return Err(RealtimeError::Conflict(format!(
                        "stale lease_epoch {expected} (current is {})",
                        session.floor.lease_epoch
                    )));
                }
                let authorized = caller.is_operator
                    || session.owner_source_id == caller.source_id
                    || session.floor.holder_source_id.as_ref() == Some(&caller.source_id);
                if !authorized {
                    return Err(RealtimeError::Unauthorized(format!(
                        "caller '{}' is not authorized to release floor on session '{}'",
                        caller.source_id, session.session_id
                    )));
                }

                Ok(reset_floor_to_default(session, now_ms))
            })
            .await?;

        if changed {
            sync_floor_to_sfu(provider, &updated_session, &syncs, cancel).await?;
        }
        Ok(FloorTransition::from_session(&updated_session, changed))
    }

    /// Reaps an expired `HumanOwned` lease back to `default_state` (called by `SessionReconciler`).
    pub(crate) async fn reap_expired_lease(
        &self,
        provider: &dyn RealtimeProvider,
        session_id: &str,
        cancel: &CancelToken,
    ) -> Result<Option<FloorTransition>> {
        let now_ms = self.clock.now_ms();
        let (updated_session, (syncs, changed)) = self
            .store
            .update_session_cas(session_id, |session| {
                if session.status == RealtimeSessionStatus::Closed
                    || !is_lease_expired(&session.floor, now_ms)
                {
                    return Ok((Vec::new(), false));
                }
                Ok(reset_floor_to_default(session, now_ms))
            })
            .await?;

        if !changed {
            return Ok(None);
        }
        if let Err(err) = sync_floor_to_sfu(provider, &updated_session, &syncs, cancel).await {
            warn!(
                session_id = %updated_session.session_id,
                error = %err,
                "failed to sync expired floor lease to SFU"
            );
        }
        Ok(Some(FloorTransition::from_session(&updated_session, true)))
    }

    /// Releases floor control if any participant in `evicted_identities` currently holds the floor.
    pub(crate) async fn release_if_held_by(
        &self,
        provider: &dyn RealtimeProvider,
        session_id: &str,
        evicted_identities: &[String],
        cancel: &CancelToken,
    ) -> Result<Option<FloorTransition>> {
        if evicted_identities.is_empty() {
            return Ok(None);
        }
        let now_ms = self.clock.now_ms();
        let (updated_session, (syncs, changed)) = self
            .store
            .update_session_cas(session_id, |session| {
                if session.status == RealtimeSessionStatus::Closed {
                    return Ok((Vec::new(), false));
                }
                let held_by_evicted = session
                    .floor
                    .holder_participant_identity
                    .as_deref()
                    .is_some_and(|holder| evicted_identities.iter().any(|id| id == holder));
                if !held_by_evicted {
                    return Ok((Vec::new(), false));
                }
                Ok(reset_floor_to_default(session, now_ms))
            })
            .await?;

        if !changed {
            return Ok(None);
        }
        if let Err(err) = sync_floor_to_sfu(provider, &updated_session, &syncs, cancel).await {
            warn!(
                session_id = %updated_session.session_id,
                error = %err,
                "failed to sync evicted floor holder reset to SFU"
            );
        }
        Ok(Some(FloorTransition::from_session(&updated_session, true)))
    }
}

fn apply_floor_acquire(
    session: &mut RealtimeSessionRecord,
    input: &FloorAcquireInput<'_>,
    now_ms: i64,
    new_expires_at_ms: i64,
) -> Result<(Vec<PendingParticipantSync>, bool)> {
    if session.status != RealtimeSessionStatus::Active {
        return Err(RealtimeError::Conflict(format!(
            "cannot acquire floor on {} session '{}'",
            session.status, session.session_id
        )));
    }
    let Some(target) = session.joins.get(input.participant_identity) else {
        return Err(RealtimeError::NotFound(format!(
            "participant '{}' is not tracked in session '{}'",
            input.participant_identity, session.session_id
        )));
    };
    if !input.caller.is_operator
        && (session.owner_source_id != input.caller.source_id
            || target.owner_source_id != input.caller.source_id)
    {
        return Err(RealtimeError::Unauthorized(format!(
            "caller '{}' is not authorized to acquire floor for participant '{}' in session '{}'",
            input.caller.source_id, input.participant_identity, session.session_id
        )));
    }
    if target.role == RealtimeJoinRole::Viewer {
        return Err(RealtimeError::Unauthorized(
            "participants with 'viewer' role cannot acquire floor control".to_owned(),
        ));
    }

    let target_owner = target.owner_source_id.clone();
    let target_state = if target.role == RealtimeJoinRole::Agent || target.actor_kind == "extension"
    {
        RealtimeFloorState::AgentOwned
    } else {
        RealtimeFloorState::HumanOwned
    };
    let active_lease = has_active_lease(&session.floor, now_ms);
    let same_holder = active_lease
        && session.floor.holder_participant_identity.as_deref() == Some(input.participant_identity)
        && session.floor.state == target_state;

    if active_lease && !same_holder {
        if !input.force {
            let holder = session
                .floor
                .holder_participant_identity
                .as_deref()
                .unwrap_or("unknown");
            return Err(RealtimeError::Conflict(format!(
                "floor is already held by '{holder}' (epoch {})",
                session.floor.lease_epoch
            )));
        }
        if !input.caller.is_operator {
            return Err(RealtimeError::Unauthorized(
                "force floor preemption requires operator control privileges".to_owned(),
            ));
        }
    }

    let mut syncs = Vec::new();
    let prior_holder_id = session.floor.holder_participant_identity.clone();
    if let Some(ref prior_id) = prior_holder_id
        && prior_id != input.participant_identity
        && let Some(prior_join) = session.joins.get_mut(prior_id)
        && prior_join.role == RealtimeJoinRole::Controller
        && prior_join.permissions.can_publish_data
    {
        prior_join.permissions.can_publish_data = false;
        syncs.push(PendingParticipantSync {
            identity: prior_join.participant_identity.clone(),
            permissions: prior_join.permissions.clone(),
            display_name: prior_join.display_name.clone(),
        });
    }

    if let Some(target_join) = session.joins.get_mut(input.participant_identity) {
        target_join.permissions.can_publish_data = true;
        syncs.push(PendingParticipantSync {
            identity: target_join.participant_identity.clone(),
            permissions: target_join.permissions.clone(),
            display_name: target_join.display_name.clone(),
        });
    }

    let changed = !same_holder;
    if changed {
        session.floor.lease_epoch = session.floor.lease_epoch.saturating_add(1);
    }
    session.floor.state = target_state;
    session.floor.holder_source_id = Some(target_owner);
    session.floor.holder_participant_identity = Some(input.participant_identity.to_owned());
    session.floor.expires_at_ms = Some(new_expires_at_ms);
    session.floor.updated_at_ms = now_ms;
    session.updated_at_ms = now_ms;

    Ok((syncs, changed))
}

pub(crate) fn reset_floor_to_default(
    session: &mut RealtimeSessionRecord,
    now_ms: i64,
) -> (Vec<PendingParticipantSync>, bool) {
    if session.floor.state == session.floor.default_state
        && session.floor.holder_participant_identity.is_none()
        && session.floor.expires_at_ms.is_none()
    {
        return (Vec::new(), false);
    }

    let mut syncs = Vec::new();
    if let Some(ref prior_id) = session.floor.holder_participant_identity
        && let Some(prior_join) = session.joins.get_mut(prior_id)
        && prior_join.role == RealtimeJoinRole::Controller
        && prior_join.permissions.can_publish_data
    {
        prior_join.permissions.can_publish_data = false;
        syncs.push(PendingParticipantSync {
            identity: prior_join.participant_identity.clone(),
            permissions: prior_join.permissions.clone(),
            display_name: prior_join.display_name.clone(),
        });
    }

    session.floor.state = session.floor.default_state;
    session.floor.lease_epoch = session.floor.lease_epoch.saturating_add(1);
    session.floor.holder_source_id = None;
    session.floor.holder_participant_identity = None;
    session.floor.expires_at_ms = None;
    session.floor.updated_at_ms = now_ms;
    session.updated_at_ms = now_ms;

    (syncs, true)
}

pub(crate) async fn sync_floor_to_sfu(
    provider: &dyn RealtimeProvider,
    session: &RealtimeSessionRecord,
    syncs: &[PendingParticipantSync],
    cancel: &CancelToken,
) -> Result<()> {
    for sync in syncs {
        let update = ParticipantUpdateSpec {
            permissions: sync.permissions.clone(),
            attributes: BTreeMap::new(),
            display_name: sync.display_name.clone(),
        };
        match provider
            .update_participant(&session.room, &sync.identity, &update, cancel)
            .await
        {
            Ok(()) => {}
            // Participant may not have completed WebRTC dial yet; subsequent refresh_token mints
            // from the updated tracked permissions.
            Err(RealtimeError::NotFound(_)) => {
                debug!(
                    room = %session.room,
                    participant = %sync.identity,
                    "participant not yet connected to SFU during floor permission sync"
                );
            }
            Err(err) => return Err(err),
        }
    }

    let metadata_json = build_room_metadata_json(session)?;
    match provider
        .update_room_metadata(&session.room, &metadata_json, cancel)
        .await
    {
        Ok(()) => Ok(()),
        Err(RealtimeError::NotFound(_)) => {
            debug!(
                room = %session.room,
                "room absent on SFU during floor metadata sync"
            );
            Ok(())
        }
        Err(err) => Err(err),
    }
}

#[must_use]
pub(crate) fn is_lease_expired(floor: &RealtimeFloorLease, now_ms: i64) -> bool {
    floor.holder_participant_identity.is_some() && floor.is_expired_at(now_ms)
}

#[must_use]
pub(crate) fn has_active_lease(floor: &RealtimeFloorLease, now_ms: i64) -> bool {
    floor.holder_participant_identity.is_some() && !is_lease_expired(floor, now_ms)
}

fn validate_lease_secs(lease_secs: u64) -> Result<u64> {
    if !(MIN_FLOOR_LEASE_SECS..=MAX_FLOOR_LEASE_SECS).contains(&lease_secs) {
        return Err(RealtimeError::InvalidArgument(format!(
            "lease_secs {lease_secs} out of bounds ({MIN_FLOOR_LEASE_SECS}..={MAX_FLOOR_LEASE_SECS})"
        )));
    }
    Ok(lease_secs)
}
