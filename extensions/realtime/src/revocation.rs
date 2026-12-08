// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sub-second `Signal::TokenRevoked` revocation coordinator.
//!
//! Safety invariants:
//! - Graceful token rotations (`Rotated` / `Expired` while `has_other_active_tokens = true`)
//!   NEVER disconnect live WebRTC participants.
//! - Emergency revocations (`Revoked`, `Replaced`, or final `Rotated`/`Expired` with
//!   `has_other_active_tokens = false`) immediately release any held Floor Control lease, evict
//!   all `<source_id>#*` joins via `RemoveParticipant(revoke_token_ts)` across both active and
//!   draining clusters, emit `SIGNAL_PARTICIPANT_EVICTED`, and retry transient SFU errors with
//!   bounded exponential backoff (`200ms`, `600ms`, `1800ms`).

use std::sync::Arc;
use std::time::Duration;

use proto::SourceId;
use proto::signal::TokenRevocationReason;
use sdk::CancelToken;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::config::MAX_TOKEN_TTL_SECS;
use crate::contract::{
    RealtimeError, RealtimeEvictionReason, RealtimeFloorChangedSignal,
    RealtimeParticipantEvictedSignal, RealtimeSessionStatus, Result, SIGNAL_FLOOR_CHANGED,
    SIGNAL_PARTICIPANT_EVICTED,
};
use crate::floor::FloorController;
use crate::provider::RealtimeProvider;
use crate::reconciler::ClusterRegistry;
use crate::state::{RealtimeClock, RealtimeSignalSink, SessionStore};

/// Retry schedule applied when SFU `RemoveParticipant` hits a transient transport/provider error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationRetryPolicy {
    /// Delay before each retry attempt after the initial attempt fails.
    pub backoffs: Vec<Duration>,
}

impl Default for RevocationRetryPolicy {
    fn default() -> Self {
        Self {
            backoffs: vec![
                Duration::from_millis(200),
                Duration::from_millis(600),
                Duration::from_millis(1_800),
            ],
        }
    }
}

/// Structured outcome of handling a single `Signal::TokenRevoked` fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationOutcome {
    /// `true` when skipped because the event was a graceful rotation with other active tokens.
    pub ignored_graceful_rotation: bool,
    /// Composite participant identities whose eviction was executed (or scheduled for retry).
    pub evicted_identities: Vec<String>,
    /// Number of evictions queued into bounded background retry after an initial transient error.
    pub scheduled_retries: usize,
}

/// Coordinates immediate participant eviction on `Signal::TokenRevoked`.
pub(crate) struct RevocationCoordinator {
    store: Arc<SessionStore>,
    floor: Arc<FloorController>,
    registry: Arc<ClusterRegistry>,
    clock: Arc<dyn RealtimeClock>,
    signals: Arc<dyn RealtimeSignalSink>,
    retry_policy: RevocationRetryPolicy,
    shutdown: CancelToken,
    retry_tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl RevocationCoordinator {
    #[must_use]
    pub(crate) fn new(
        store: Arc<SessionStore>,
        floor: Arc<FloorController>,
        registry: Arc<ClusterRegistry>,
        clock: Arc<dyn RealtimeClock>,
        signals: Arc<dyn RealtimeSignalSink>,
        retry_policy: RevocationRetryPolicy,
    ) -> Self {
        Self {
            store,
            floor,
            registry,
            clock,
            signals,
            retry_policy,
            shutdown: CancelToken::new(),
            retry_tasks: Mutex::new(Vec::new()),
        }
    }

    /// Evaluates `Signal::TokenRevoked` and evicts every active `<source_id>#*` join when required.
    pub(crate) async fn handle_token_revoked(
        &self,
        token_id: &str,
        source_id: &SourceId,
        reason: TokenRevocationReason,
        has_other_active_tokens: bool,
        cancel: &CancelToken,
    ) -> Result<RevocationOutcome> {
        if has_other_active_tokens
            && matches!(
                reason,
                TokenRevocationReason::Rotated | TokenRevocationReason::Expired
            )
        {
            debug!(
                token_id = %token_id,
                source_id = %source_id,
                reason = %reason,
                "ignoring graceful token rotation/expiry while source retains active bearer tokens"
            );
            return Ok(RevocationOutcome {
                ignored_graceful_rotation: true,
                evicted_identities: Vec::new(),
                scheduled_retries: 0,
            });
        }

        let indexed = self.store.get_source_joins(source_id).await?;
        if indexed.is_empty() {
            return Ok(RevocationOutcome {
                ignored_graceful_rotation: false,
                evicted_identities: Vec::new(),
                scheduled_retries: 0,
            });
        }

        let revoke_token_ts_ms = self.clock.now_ms();
        let mut evicted_identities = Vec::new();
        let mut scheduled_retries = 0usize;

        info!(
            token_id = %token_id,
            source_id = %source_id,
            reason = %reason,
            sessions = indexed.len(),
            "evicting live realtime participants after TokenRevoked"
        );

        for (session_id, identities) in indexed {
            if identities.is_empty() {
                continue;
            }
            let (evicted, retries) = self
                .evict_session_participants(
                    source_id,
                    &session_id,
                    identities,
                    revoke_token_ts_ms,
                    cancel,
                )
                .await?;
            evicted_identities.extend(evicted);
            scheduled_retries += retries;
        }

        Ok(RevocationOutcome {
            ignored_graceful_rotation: false,
            evicted_identities,
            scheduled_retries,
        })
    }

    async fn evict_session_participants(
        &self,
        source_id: &SourceId,
        session_id: &str,
        identities: Vec<String>,
        revoke_token_ts_ms: i64,
        cancel: &CancelToken,
    ) -> Result<(Vec<String>, usize)> {
        let Some(session) = self.store.get_session(session_id).await? else {
            let _ = self
                .store
                .index_remove_identities(source_id, session_id, &identities)
                .await;
            return Ok((Vec::new(), 0));
        };
        if session.status == RealtimeSessionStatus::Closed {
            let _ = self
                .store
                .index_remove_identities(source_id, session_id, &identities)
                .await;
            return Ok((Vec::new(), 0));
        }

        let Some(provider) = self
            .registry
            .provider_for_cluster(&session.cluster_fingerprint)
        else {
            warn!(
                session_id = %session_id,
                cluster = %session.cluster_fingerprint,
                "no provider available to evict participant on TokenRevoked"
            );
            return Ok((Vec::new(), 0));
        };

        // 1. Release Floor Control immediately if held by any evicted identity.
        if let Ok(Some(transition)) = self
            .floor
            .release_if_held_by(provider.as_ref(), session_id, &identities, cancel)
            .await
        {
            let payload = serde_json::to_value(&RealtimeFloorChangedSignal {
                session_id: transition.session_id,
                room: transition.room,
                floor: transition.floor,
            })
            .unwrap_or_default();
            if let Err(err) = self.signals.emit(SIGNAL_FLOOR_CHANGED, payload).await {
                warn!(
                    session_id = %session_id,
                    error = %err,
                    "failed to emit floor.changed during TokenRevoked eviction"
                );
            }
        }

        // 2. Remove joins from session record, record `revoked_joins` guard window (for OSS
        //    livekit-server cached-JWT re-eviction), and prune source index atomically.
        let ids_clone = identities.clone();
        let now_ms = self.clock.now_ms();
        let guard_until_ms = now_ms.saturating_add(
            i64::try_from(MAX_TOKEN_TTL_SECS.saturating_mul(1_000)).unwrap_or(i64::MAX),
        );
        let _ = self
            .store
            .update_session_cas(session_id, |rec| {
                rec.revoked_joins.retain(|_, exp| *exp > now_ms);
                for id in &ids_clone {
                    rec.joins.remove(id);
                    rec.revoked_joins.insert(id.clone(), guard_until_ms);
                }
                rec.updated_at_ms = now_ms;
                Ok(())
            })
            .await;
        let _ = self
            .store
            .index_remove_identities(source_id, session_id, &identities)
            .await;

        // 3. Evict each identity on the SFU with `revoke_token_ts` and retry transient failures.
        let mut evicted = Vec::with_capacity(identities.len());
        let mut scheduled_retries = 0usize;
        for identity in identities {
            let retried = self
                .evict_one_identity(
                    &provider,
                    session_id,
                    &session.room,
                    source_id,
                    &identity,
                    revoke_token_ts_ms,
                    cancel,
                )
                .await?;
            if retried {
                scheduled_retries += 1;
            }
            evicted.push(identity);
        }
        Ok((evicted, scheduled_retries))
    }

    #[allow(clippy::too_many_arguments)]
    async fn evict_one_identity(
        &self,
        provider: &Arc<dyn RealtimeProvider>,
        session_id: &str,
        room: &str,
        source_id: &SourceId,
        identity: &str,
        revoke_token_ts_ms: i64,
        cancel: &CancelToken,
    ) -> Result<bool> {
        let mut retried = false;
        match provider
            .remove_participant(room, identity, revoke_token_ts_ms, cancel)
            .await
        {
            Ok(()) => {}
            Err(RealtimeError::Cancelled(_)) => {
                return Err(RealtimeError::Cancelled(
                    "TokenRevoked eviction cancelled".to_owned(),
                ));
            }
            Err(err) => {
                warn!(
                    session_id = %session_id,
                    room = %room,
                    participant = %identity,
                    error = %err,
                    "initial SFU remove_participant failed; scheduling bounded retry"
                );
                self.spawn_retry(
                    Arc::clone(provider),
                    room.to_owned(),
                    identity.to_owned(),
                    revoke_token_ts_ms,
                )
                .await;
                retried = true;
            }
        }

        let payload = serde_json::to_value(&RealtimeParticipantEvictedSignal {
            session_id: session_id.to_owned(),
            room: room.to_owned(),
            source_id: source_id.clone(),
            participant_identity: identity.to_owned(),
            reason: RealtimeEvictionReason::TokenRevoked,
        })
        .unwrap_or_default();
        if let Err(err) = self.signals.emit(SIGNAL_PARTICIPANT_EVICTED, payload).await {
            warn!(
                session_id = %session_id,
                error = %err,
                "failed to emit realtime.participant.evicted signal"
            );
        }
        Ok(retried)
    }

    async fn spawn_retry(
        &self,
        provider: Arc<dyn RealtimeProvider>,
        room: String,
        identity: String,
        revoke_token_ts_ms: i64,
    ) {
        let backoffs = self.retry_policy.backoffs.clone();
        let shutdown = self.shutdown.clone();
        let handle = tokio::spawn(async move {
            for (idx, delay) in backoffs.iter().enumerate() {
                if shutdown
                    .run_until_cancelled(tokio::time::sleep(*delay))
                    .await
                    .is_none()
                {
                    return;
                }
                match provider
                    .remove_participant(&room, &identity, revoke_token_ts_ms, &shutdown)
                    .await
                {
                    Ok(()) => {
                        info!(
                            room = %room,
                            participant = %identity,
                            retry_attempt = idx + 1,
                            "deferred SFU remove_participant retry succeeded"
                        );
                        return;
                    }
                    Err(RealtimeError::Cancelled(_)) => return,
                    Err(err) => {
                        warn!(
                            room = %room,
                            participant = %identity,
                            retry_attempt = idx + 1,
                            error = %err,
                            "deferred SFU remove_participant retry failed"
                        );
                    }
                }
            }
            warn!(
                room = %room,
                participant = %identity,
                "exhausted SFU remove_participant retries; short-lived JWT TTL remains secondary bound"
            );
        });

        let mut tasks = self.retry_tasks.lock().await;
        tasks.retain(|h| !h.is_finished());
        tasks.push(handle);
    }

    /// Cancels and awaits all in-flight background revocation retry tasks cleanly.
    pub(crate) async fn shutdown(&self) {
        self.shutdown.cancel();
        let handles: Vec<JoinHandle<()>> = {
            let mut tasks = self.retry_tasks.lock().await;
            std::mem::take(&mut *tasks)
        };
        for handle in handles {
            let _ = handle.await;
        }
    }
}
