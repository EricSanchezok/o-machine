// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified Extension Plane session lifecycle ([`ExtensionSession`]), least-privilege Upcall
//! authorization, transactional monotonic `epoch` takeover, and coordination across the three
//! symmetric remote bridges (`capability`, `hook`, `control`) plus unified `Signal` streaming.

mod capability;
mod control;
mod hook;
mod pending;

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use proto::capability::CapabilityGroup;
use proto::control::ControlServiceSpec;
use proto::event::Part;
use proto::hook::{HookMeta, HookOutput};
use proto::signal::{RuntimeChangeKind, SignalSpec};
use proto::skill::RemoteSkillSpec;
use proto::wire::{
    EXTENSION_PROTOCOL_VERSION, ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame,
};
use proto::{ExtensionPermissions, SourceId, UpcallKind, Value};
use tokio::sync::{mpsc, watch};

use self::capability::build_remote_capability_groups;
use self::control::build_remote_control_services;
use self::hook::build_remote_hooks;
use self::pending::PendingExtensionCalls;
use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::signal::SignalSubscription;

const EXTENSION_CHANNEL_CAPACITY: usize = 256;
pub(super) const REMOTE_CANCEL_SEND_TIMEOUT: Duration = Duration::from_millis(50);

struct ActiveExtensionSession {
    epoch: u64,
    token_id: String,
    outbound_tx: mpsc::Sender<ExtensionServerFrame>,
    revoked: CancelToken,
}

/// Extension Plane registry state owned by [`Gateway`] (symmetric with `DataPlaneState`).
pub(super) struct ExtensionPlaneState {
    next_epoch: u64,
    sessions: HashMap<SourceId, ActiveExtensionSession>,
    pending: Arc<PendingExtensionCalls>,
    active_before_input: Arc<RwLock<HashMap<SourceId, usize>>>,
    active_foreground_upcalls: Arc<RwLock<HashMap<SourceId, usize>>>,
    call_seq: Arc<AtomicU64>,
    session_rev_tx: watch::Sender<u64>,
}

impl Default for ExtensionPlaneState {
    fn default() -> Self {
        let (session_rev_tx, _rx) = watch::channel(0_u64);
        Self {
            next_epoch: 0,
            sessions: HashMap::new(),
            pending: Arc::new(PendingExtensionCalls::default()),
            active_before_input: Arc::new(RwLock::new(HashMap::new())),
            active_foreground_upcalls: Arc::new(RwLock::new(HashMap::new())),
            call_seq: Arc::new(AtomicU64::new(1)),
            session_rev_tx,
        }
    }
}

/// RAII re-entrancy guard tracking active in-flight extension upcalls by owning [`SourceId`].
pub(super) struct ActiveSourceGuard {
    active_sources: Arc<RwLock<HashMap<SourceId, usize>>>,
    source_id: SourceId,
}

impl ActiveSourceGuard {
    pub(super) fn enter(
        active_sources: Arc<RwLock<HashMap<SourceId, usize>>>,
        source_id: SourceId,
    ) -> Self {
        {
            let mut map = active_sources
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *map.entry(source_id.clone()).or_insert(0) += 1;
        }
        Self {
            active_sources,
            source_id,
        }
    }
}

impl Drop for ActiveSourceGuard {
    fn drop(&mut self) {
        let mut map = self
            .active_sources
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = map.get_mut(&self.source_id) {
            if *count <= 1 {
                map.remove(&self.source_id);
            } else {
                *count -= 1;
            }
        }
    }
}

impl ExtensionPlaneState {
    fn bump_session_revision(&self) {
        let next = self.session_rev_tx.borrow().saturating_add(1);
        let _ = self.session_rev_tx.send(next);
    }
}

/// Result returned by [`Gateway::handle_extension_frame`].
#[derive(Debug)]
pub enum ExtensionFrameAction {
    /// Normal frame handled (`true` when a pending call or capability state was updated).
    Handled(bool),
    /// Extension updated its live `Signal` subscription (`None` unsubscribes).
    SetSignal(Option<Box<SignalSubscription>>),
}

/// Active Extension Plane session handle returned when a local extension or remote node connects.
pub struct ExtensionSession {
    gateway: Arc<Gateway>,
    source_id: SourceId,
    epoch: u64,
    permissions: Option<ExtensionPermissions>,
    revoked: CancelToken,
    closed: bool,
}

impl std::fmt::Debug for ExtensionSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionSession")
            .field("source_id", &self.source_id)
            .field("epoch", &self.epoch)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl ExtensionSession {
    /// Returns the authenticated [`SourceId`] bound to this extension session.
    #[inline]
    pub fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    /// Returns the monotonic `epoch` assigned to this connection.
    #[inline]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Returns the least-privilege [`ExtensionPermissions`] bound to this session (`None` = full device/operator token).
    #[inline]
    pub const fn permissions(&self) -> Option<&ExtensionPermissions> {
        self.permissions.as_ref()
    }

    /// Cancellation token fired immediately if the bearer token is revoked or superseded by a newer epoch.
    #[inline]
    pub fn revoked_token(&self) -> &CancelToken {
        &self.revoked
    }

    /// Explicitly disconnects this session and atomically cleans up all Upcall registries.
    pub fn disconnect(mut self) {
        self.closed = true;
        if let Some(owner) = self
            .gateway
            .disconnect_extension_epoch(&self.source_id, self.epoch)
        {
            self.gateway.spawn_clear_remote_skill_pins(owner);
        }
    }
}

impl Drop for ExtensionSession {
    fn drop(&mut self) {
        if !self.closed
            && let Some(owner) = self
                .gateway
                .disconnect_extension_epoch(&self.source_id, self.epoch)
        {
            self.gateway.spawn_clear_remote_skill_pins(owner);
        }
    }
}

struct MountUpcallRequest<'a> {
    source_id: &'a SourceId,
    epoch: u64,
    prepared_groups: Vec<(String, CapabilityGroup)>,
    hooks: Vec<HookMeta>,
    control_services: Vec<ControlServiceSpec>,
    signal_specs: Vec<SignalSpec>,
    outbound_tx: &'a mpsc::Sender<ExtensionServerFrame>,
    pending: &'a PendingExtensionCalls,
    active_before_input: &'a Arc<RwLock<HashMap<SourceId, usize>>>,
    active_foreground_upcalls: &'a Arc<RwLock<HashMap<SourceId, usize>>>,
    call_seq: &'a Arc<AtomicU64>,
}

impl Gateway {
    /// Returns `true` when `source_id` currently has an in-flight `HookPoint::BeforeInput`
    /// invocation, used by `timeline.submit` to prevent synchronous re-entrancy deadlocks.
    pub(super) fn is_source_in_before_input(&self, source_id: &SourceId) -> bool {
        let active = Arc::clone(
            &self
                .extension_plane
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active_before_input,
        );
        let guard = active
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.contains_key(source_id)
    }

    /// Returns `true` when `source_id` currently has an in-flight Foreground hook or capability
    /// upcall (while `ForegroundDriver` holds `foreground_tape_lock`), preventing synchronous
    /// re-entrant deadlocks on `event.append("foreground")`.
    pub(super) fn is_source_in_foreground_upcall(&self, source_id: &SourceId) -> bool {
        let active = Arc::clone(
            &self
                .extension_plane
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active_foreground_upcalls,
        );
        let guard = active
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.contains_key(source_id)
    }

    /// Looks up an active in-flight remote Control Plane call frame by `call_id`.
    pub(super) fn lookup_active_control_frame(
        &self,
        call_id: &str,
    ) -> Option<pending::ActiveControlFrame> {
        self.pending_calls().lookup_control_frame(call_id)
    }

    /// Authenticates an Extension Plane connection, enforces least-privilege [`ExtensionPermissions`],
    /// transactionally validates and mounts all declared Upcalls across the kernel registries,
    /// and returns the session handle, outbound receiver (seeded with `Registered`), and optional
    /// `Signal` subscription.
    pub async fn connect_extension(
        self: &Arc<Self>,
        token: &str,
        registration: ExtensionRegistration,
    ) -> Result<(
        ExtensionSession,
        mpsc::Receiver<ExtensionServerFrame>,
        Option<SignalSubscription>,
    )> {
        let auth = self.authenticate_extension_registration(token, &registration)?;
        let (token_id, policy, token_revoked) = (auth.id, auth.policy, auth.revoked);

        // Validate remote skill manifests and check BlobStore existence off-lock before acquiring
        // the Extension Plane session write lock.
        let prepared_skills = if registration.skills.is_empty() {
            Vec::new()
        } else {
            self.skills
                .prepare_remote_skills(registration.skills)
                .await?
        };

        let source_id = registration.source.id.clone();
        let (outbound_tx, outbound_rx) = mpsc::channel(EXTENSION_CHANNEL_CAPACITY);
        // Derive from the backing token's live revocation handle so a token revoked/replaced
        // during the async `prepare_remote_skills` window can never establish a zombie session.
        let revoked = token_revoked.child();

        // Serialize registration validation + registry swap under `extension_plane` write lock so
        // concurrent reconnects cannot race between pre-validation and registry replacement.
        let (epoch, pending, superseded) = {
            let mut plane = self
                .extension_plane
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            if token_revoked.is_cancelled() {
                return Err(KernelError::Unauthorized(
                    "bearer token has been revoked or expired".to_owned(),
                ));
            }

            let prepared_groups = self
                .capabilities
                .validate_remote_groups(&source_id, registration.capability_groups)?;
            self.hooks
                .validate_remote_hooks(&source_id, &registration.hooks)?;
            self.validate_remote_control_services(&source_id, &registration.control_services)?;
            self.validate_remote_signal_specs(&source_id, &registration.signal_specs)?;
            if let Some(filter) = &registration.signal_filter {
                filter.validate().map_err(KernelError::InvalidArgument)?;
            }

            plane.next_epoch += 1;
            let epoch = plane.next_epoch;
            let pending = Arc::clone(&plane.pending);

            self.mount_extension_upcalls(MountUpcallRequest {
                source_id: &source_id,
                epoch,
                prepared_groups,
                hooks: registration.hooks,
                control_services: registration.control_services,
                signal_specs: registration.signal_specs,
                outbound_tx: &outbound_tx,
                pending: &pending,
                active_before_input: &plane.active_before_input,
                active_foreground_upcalls: &plane.active_foreground_upcalls,
                call_seq: &plane.call_seq,
            })?;

            let prev = plane.sessions.insert(
                source_id.clone(),
                ActiveExtensionSession {
                    epoch,
                    token_id,
                    outbound_tx: outbound_tx.clone(),
                    revoked: revoked.clone(),
                },
            );
            self.metrics
                .set_active_extension_sessions(plane.sessions.len());
            plane.bump_session_revision();
            (epoch, pending, prev)
        };

        if let Some(old) = superseded {
            self.teardown_superseded_extension(&source_id, old, &pending)
                .await;
        }

        if !prepared_skills.is_empty()
            && let Err(err) = self
                .skills
                .replace_remote_skills(&source_id, epoch, prepared_skills, || {
                    self.extension_session_epoch(&source_id) == Some(epoch)
                })
                .await
        {
            if let Some(owner) = self.disconnect_extension_epoch(&source_id, epoch) {
                self.skills.clear_remote_skill_pins(&owner).await;
            }
            return Err(err);
        }

        let subscriber_actor = policy.to_actor();
        let signal_sub = registration
            .signal_filter
            .map(|f| self.signals.subscribe_for(f, Some(subscriber_actor)));
        let _ = outbound_tx.try_send(ExtensionServerFrame::Registered {
            protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
            epoch,
        });

        let session = ExtensionSession {
            gateway: Arc::clone(self),
            source_id,
            epoch,
            permissions: policy.extension,
            revoked,
            closed: false,
        };
        Ok((session, outbound_rx, signal_sub))
    }

    async fn teardown_superseded_extension(
        &self,
        source_id: &SourceId,
        old: ActiveExtensionSession,
        pending: &PendingExtensionCalls,
    ) {
        old.revoked.cancel();
        pending.fail_epoch(source_id, old.epoch);
        self.capabilities
            .release_remote_epoch_leases(source_id, old.epoch);
        if let Some(old_owner) = self
            .skills
            .unregister_remote_epoch_sync(source_id, old.epoch)
        {
            self.skills.clear_remote_skill_pins(&old_owner).await;
        }
    }

    fn authenticate_extension_registration(
        &self,
        token: &str,
        registration: &ExtensionRegistration,
    ) -> Result<crate::gateway::auth::AuthenticatedToken> {
        let auth = self
            .tokens
            .authenticate_with_revocation(token, self.clock.now_ms())?;
        let policy = &auth.policy;
        if !policy.planes.extension {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks extension-plane permission",
                policy.source_id
            )));
        }
        policy.validate().map_err(KernelError::Unauthorized)?;
        if policy.source_id != registration.source.id {
            return Err(KernelError::Unauthorized(format!(
                "token bound to '{}' cannot register extension as '{}'",
                policy.source_id, registration.source.id
            )));
        }
        if registration.protocol_version != EXTENSION_PROTOCOL_VERSION {
            return Err(KernelError::InvalidArgument(format!(
                "unsupported extension protocol_version '{}' (expected '{EXTENSION_PROTOCOL_VERSION}')",
                registration.protocol_version
            )));
        }
        authorize_registration(policy.extension.as_ref(), registration)?;
        Ok(auth)
    }

    fn mount_extension_upcalls(&self, req: MountUpcallRequest<'_>) -> Result<()> {
        let cap_groups = build_remote_capability_groups(
            req.source_id,
            req.epoch,
            req.prepared_groups,
            req.outbound_tx,
            req.pending,
            req.active_foreground_upcalls,
            req.call_seq,
        );
        let hook_entries = build_remote_hooks(
            req.source_id,
            req.epoch,
            req.hooks,
            req.outbound_tx,
            req.pending,
            req.active_before_input,
            req.active_foreground_upcalls,
            req.call_seq,
        );
        let control_entries = build_remote_control_services(
            req.source_id,
            req.epoch,
            req.control_services,
            req.outbound_tx,
            req.pending,
            req.call_seq,
        );
        let caps_changed =
            self.capabilities
                .replace_remote_groups(req.source_id, req.epoch, cap_groups)?;
        if let Err(err) = self
            .hooks
            .replace_remote_hooks(req.source_id, req.epoch, hook_entries)
        {
            let _ = self
                .capabilities
                .unregister_remote_epoch(req.source_id, req.epoch);
            return Err(err);
        }
        if let Err(err) =
            self.replace_remote_control_services(req.source_id, req.epoch, control_entries)
        {
            let _ = self
                .capabilities
                .unregister_remote_epoch(req.source_id, req.epoch);
            let _ = self.hooks.unregister_remote_epoch(req.source_id, req.epoch);
            return Err(err);
        }
        self.replace_remote_signal_specs(req.source_id, req.epoch, req.signal_specs);
        if caps_changed {
            self.notify_runtime_changed(RuntimeChangeKind::Capabilities);
        }
        Ok(())
    }

    /// Processes an inbound client frame from an authenticated [`ExtensionSession`].
    pub async fn handle_extension_frame(
        &self,
        session: &ExtensionSession,
        frame: ExtensionClientFrame,
    ) -> Result<ExtensionFrameAction> {
        let src = session.source_id();
        let epoch = session.epoch();
        match frame {
            ExtensionClientFrame::Register(_) => Err(KernelError::InvalidArgument(
                "initial registration already completed; reconnect or use capabilities_sync / skills_sync / signal_subscribe"
                    .to_owned(),
            )),
            ExtensionClientFrame::CapabilitiesSync { groups } => {
                if let Some(perms) = session.permissions()
                    && !perms.allows_upcall(UpcallKind::Capability)
                {
                    return Err(KernelError::Unauthorized(format!(
                        "extension '{}' lacks 'capability' upcall permission",
                        perms.extension_id
                    )));
                }
                self.sync_extension_capabilities(src, epoch, groups)?;
                Ok(ExtensionFrameAction::Handled(true))
            }
            ExtensionClientFrame::SkillsSync { skills } => {
                if let Some(perms) = session.permissions()
                    && !perms.allows_upcall(UpcallKind::Skill)
                {
                    return Err(KernelError::Unauthorized(format!(
                        "extension '{}' lacks 'skill' upcall permission",
                        perms.extension_id
                    )));
                }
                let updated = self.sync_extension_skills(src, epoch, skills).await?;
                Ok(ExtensionFrameAction::Handled(updated))
            }
            ExtensionClientFrame::CapabilityProgress { call_id, .. } => {
                let touched = self
                    .pending_calls()
                    .capabilities
                    .touch_heartbeat(src, epoch, &call_id);
                Ok(ExtensionFrameAction::Handled(touched))
            }
            ExtensionClientFrame::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let done = self.complete_capability_call(src, epoch, &call_id, parts, is_error);
                Ok(ExtensionFrameAction::Handled(done))
            }
            ExtensionClientFrame::HookProgress { call_id, .. } => {
                let touched = self
                    .pending_calls()
                    .hooks
                    .touch_heartbeat(src, epoch, &call_id);
                Ok(ExtensionFrameAction::Handled(touched))
            }
            ExtensionClientFrame::HookResult {
                call_id,
                output,
                error,
            } => {
                let done = self.complete_hook_call(src, epoch, &call_id, output, error);
                Ok(ExtensionFrameAction::Handled(done))
            }
            ExtensionClientFrame::SignalSubscribe { filter } => {
                if let Some(f) = &filter {
                    f.validate().map_err(KernelError::InvalidArgument)?;
                    if let Some(perms) = session.permissions() {
                        f.authorize_for_extension(perms)
                            .map_err(KernelError::Unauthorized)?;
                    }
                }
                let subscriber_actor = match session.permissions() {
                    Some(perms) => proto::Actor::Extension {
                        id: perms.extension_id.clone(),
                    },
                    None => proto::Actor::Control {
                        source_id: src.clone(),
                    },
                };
                let next_sub = filter
                    .map(|f| Box::new(self.signals.subscribe_for(f, Some(subscriber_actor))));
                Ok(ExtensionFrameAction::SetSignal(next_sub))
            }
            ExtensionClientFrame::ControlResult {
                call_id,
                ok,
                payload,
            } => {
                let done = self.complete_control_call(src, epoch, &call_id, ok, payload);
                Ok(ExtensionFrameAction::Handled(done))
            }
        }
    }

    /// Returns the active monotonic `epoch` if `source_id` currently has a live Extension Plane session.
    #[must_use]
    pub fn extension_session_epoch(&self, source_id: &SourceId) -> Option<u64> {
        self.extension_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .get(source_id)
            .map(|s| s.epoch)
    }

    /// Subscribes to monotonic Extension Plane session-revision changes (`connect`, `supersede`,
    /// `disconnect`) for event-driven readiness probing without polling.
    #[must_use]
    pub fn subscribe_extension_sessions(&self) -> watch::Receiver<u64> {
        self.extension_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .session_rev_tx
            .subscribe()
    }

    /// Sends a graceful [`ExtensionServerFrame::Shutdown`] frame to the currently connected
    /// Extension Plane session for `source_id` **without** revoking its bearer token so the
    /// extension can flush final Syscalls before exiting.
    ///
    /// Returns `true` when an active session accepted the shutdown notice.
    #[must_use]
    pub fn notify_extension_shutdown(&self, source_id: &SourceId, reason: &str) -> bool {
        let tx = self
            .extension_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .get(source_id)
            .map(|s| s.outbound_tx.clone());
        tx.is_some_and(|outbound| {
            outbound
                .try_send(ExtensionServerFrame::Shutdown {
                    reason: reason.to_owned(),
                })
                .is_ok()
        })
    }

    /// Sends a lightweight [`ExtensionServerFrame::ConfigChanged`] notification on the active
    /// extension session's high-priority WS lane (zero secret payload on the wire).
    ///
    /// Returns `true` when an active session accepted the notice.
    #[must_use]
    pub fn notify_extension_config_changed(&self, source_id: &SourceId, revision: u64) -> bool {
        let tx = self
            .extension_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .get(source_id)
            .map(|s| s.outbound_tx.clone());
        tx.is_some_and(|outbound| {
            outbound
                .try_send(ExtensionServerFrame::ConfigChanged { revision })
                .is_ok()
        })
    }

    pub(super) fn extension_session_revoked(&self, source_id: &SourceId) -> Option<CancelToken> {
        self.extension_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .get(source_id)
            .map(|s| s.revoked.clone())
    }

    fn sync_extension_capabilities(
        &self,
        source_id: &SourceId,
        epoch: u64,
        groups: Vec<CapabilityGroup>,
    ) -> Result<()> {
        let (outbound_tx, pending, active_foreground_upcalls, call_seq) = {
            let plane = self
                .extension_plane
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(active) = plane.sessions.get(source_id) else {
                return Err(KernelError::ExtensionDisconnected {
                    source_id: source_id.clone(),
                    call_id: "capabilities_sync".to_owned(),
                });
            };
            if active.epoch != epoch {
                return Ok(());
            }
            (
                active.outbound_tx.clone(),
                Arc::clone(&plane.pending),
                Arc::clone(&plane.active_foreground_upcalls),
                Arc::clone(&plane.call_seq),
            )
        };

        let prepared = self
            .capabilities
            .validate_remote_groups(source_id, groups)?;
        let built = build_remote_capability_groups(
            source_id,
            epoch,
            prepared,
            &outbound_tx,
            &pending,
            &active_foreground_upcalls,
            &call_seq,
        );
        let changed = self
            .capabilities
            .replace_remote_groups(source_id, epoch, built)?;
        if changed {
            self.notify_runtime_changed(RuntimeChangeKind::Capabilities);
        }
        Ok(())
    }

    async fn sync_extension_skills(
        &self,
        source_id: &SourceId,
        epoch: u64,
        skills: Vec<RemoteSkillSpec>,
    ) -> Result<bool> {
        match self.extension_session_epoch(source_id) {
            None => {
                return Err(KernelError::ExtensionDisconnected {
                    source_id: source_id.clone(),
                    call_id: "skills_sync".to_owned(),
                });
            }
            Some(active_epoch) if active_epoch != epoch => return Ok(false),
            Some(_) => {}
        }
        let prepared = self.skills.prepare_remote_skills(skills).await?;
        let _ = self
            .skills
            .replace_remote_skills(source_id, epoch, prepared, || {
                self.extension_session_epoch(source_id) == Some(epoch)
            })
            .await?;
        Ok(true)
    }

    fn complete_capability_call(
        &self,
        source_id: &SourceId,
        epoch: u64,
        call_id: &str,
        parts: Vec<Part>,
        is_error: bool,
    ) -> bool {
        let Some(entry) = self
            .pending_calls()
            .capabilities
            .take_for_epoch(source_id, epoch, call_id)
        else {
            return false;
        };
        let outcome = if is_error {
            let text_segments: Vec<&str> = parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text { text } if !text.is_empty() => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            let msg = if text_segments.is_empty() {
                format!("remote capability error on '{call_id}'")
            } else {
                text_segments.join("\n")
            };
            Err(KernelError::CapabilityFailed(msg))
        } else {
            Ok(parts)
        };
        let _ = entry.tx.send(outcome);
        true
    }

    fn complete_hook_call(
        &self,
        source_id: &SourceId,
        epoch: u64,
        call_id: &str,
        output: Option<HookOutput>,
        error: Option<String>,
    ) -> bool {
        let Some(entry) = self
            .pending_calls()
            .hooks
            .take_for_epoch(source_id, epoch, call_id)
        else {
            return false;
        };
        let outcome = match (output, error) {
            (_, Some(err)) => Err(KernelError::HookFailed {
                hook_id: call_id.to_owned(),
                message: err,
            }),
            (Some(out), None) => Ok(out),
            (None, None) => Err(KernelError::HookFailed {
                hook_id: call_id.to_owned(),
                message: "remote hook returned neither output nor error".to_owned(),
            }),
        };
        let _ = entry.tx.send(outcome);
        true
    }

    fn complete_control_call(
        &self,
        source_id: &SourceId,
        epoch: u64,
        call_id: &str,
        ok: bool,
        payload: Value,
    ) -> bool {
        let Some(entry) = self
            .pending_calls()
            .controls
            .take_for_epoch(source_id, epoch, call_id)
        else {
            return false;
        };
        let _ = entry.tx.send(Ok((ok, payload)));
        true
    }

    pub(super) fn disconnect_extension_epoch(
        &self,
        source_id: &SourceId,
        epoch: u64,
    ) -> Option<String> {
        let pending = {
            let mut plane = self
                .extension_plane
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if plane
                .sessions
                .get(source_id)
                .is_some_and(|s| s.epoch == epoch)
            {
                if let Some(removed) = plane.sessions.remove(source_id) {
                    removed.revoked.cancel();
                }
                self.metrics
                    .set_active_extension_sessions(plane.sessions.len());
                plane.bump_session_revision();
            }
            Arc::clone(&plane.pending)
        };

        let caps_removed = self.capabilities.unregister_remote_epoch(source_id, epoch);
        let _ = self.hooks.unregister_remote_epoch(source_id, epoch);
        let _ = self.unregister_remote_control_services(source_id, epoch);
        let _ = self.unregister_remote_signal_specs(source_id, epoch);
        if caps_removed {
            self.notify_runtime_changed(RuntimeChangeKind::Capabilities);
        }
        let pin_owner = self.skills.unregister_remote_epoch_sync(source_id, epoch);
        pending.fail_epoch(source_id, epoch);
        pin_owner
    }

    pub(super) fn spawn_clear_remote_skill_pins(&self, owner: String) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let skills = Arc::clone(&self.skills);
            handle.spawn(async move {
                skills.clear_remote_skill_pins(&owner).await;
            });
        }
    }

    pub(super) fn disconnect_extension_sessions_for_token(
        &self,
        token_id: &str,
    ) -> (usize, Vec<String>) {
        let (evicted, pending) = {
            let mut plane = self
                .extension_plane
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let matches: Vec<(SourceId, u64, CancelToken)> = plane
                .sessions
                .iter()
                .filter(|(_, s)| s.token_id == token_id)
                .map(|(src, s)| (src.clone(), s.epoch, s.revoked.clone()))
                .collect();
            for (src, _, _) in &matches {
                plane.sessions.remove(src);
            }
            if !matches.is_empty() {
                self.metrics
                    .set_active_extension_sessions(plane.sessions.len());
                plane.bump_session_revision();
            }
            (matches, Arc::clone(&plane.pending))
        };

        let count = evicted.len();
        let mut pin_owners = Vec::new();
        for (src, epoch, revoked) in evicted {
            revoked.cancel();
            if self.capabilities.unregister_remote_epoch(&src, epoch) {
                self.notify_runtime_changed(RuntimeChangeKind::Capabilities);
            }
            let _ = self.hooks.unregister_remote_epoch(&src, epoch);
            let _ = self.unregister_remote_control_services(&src, epoch);
            let _ = self.unregister_remote_signal_specs(&src, epoch);
            if let Some(owner) = self.skills.unregister_remote_epoch_sync(&src, epoch) {
                pin_owners.push(owner);
            }
            pending.fail_epoch(&src, epoch);
        }
        (count, pin_owners)
    }

    fn pending_calls(&self) -> Arc<PendingExtensionCalls> {
        Arc::clone(
            &self
                .extension_plane
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pending,
        )
    }
}

fn authorize_registration(
    permissions: Option<&ExtensionPermissions>,
    reg: &ExtensionRegistration,
) -> Result<()> {
    let Some(perms) = permissions else {
        return Ok(());
    };
    let ext_id = &perms.extension_id;
    if !reg.capability_groups.is_empty() && !perms.allows_upcall(UpcallKind::Capability) {
        return Err(KernelError::Unauthorized(format!(
            "extension '{ext_id}' lacks 'capability' upcall permission"
        )));
    }
    if !reg.skills.is_empty() && !perms.allows_upcall(UpcallKind::Skill) {
        return Err(KernelError::Unauthorized(format!(
            "extension '{ext_id}' lacks 'skill' upcall permission"
        )));
    }
    if !reg.hooks.is_empty() {
        if !perms.allows_upcall(UpcallKind::Hook) {
            return Err(KernelError::Unauthorized(format!(
                "extension '{ext_id}' lacks 'hook' upcall permission"
            )));
        }
        for hook in &reg.hooks {
            if !perms.allows_hook_point(hook.point) {
                return Err(KernelError::Unauthorized(format!(
                    "extension '{ext_id}' is not authorized to register hook at '{}'",
                    hook.point.as_str()
                )));
            }
        }
    }
    if let Some(filter) = &reg.signal_filter {
        filter
            .authorize_for_extension(perms)
            .map_err(KernelError::Unauthorized)?;
    }
    for spec in &reg.signal_specs {
        if !perms.allows_signal_emit(&spec.name) {
            return Err(KernelError::Unauthorized(format!(
                "extension '{ext_id}' is not authorized to declare signal '{}'",
                spec.name
            )));
        }
    }
    if !reg.control_services.is_empty() {
        if !perms.allows_upcall(UpcallKind::Control) {
            return Err(KernelError::Unauthorized(format!(
                "extension '{ext_id}' lacks 'control' upcall permission"
            )));
        }
        for svc in &reg.control_services {
            if !perms.allows_control_provide(&svc.namespace) {
                return Err(KernelError::Unauthorized(format!(
                    "extension '{ext_id}' is not authorized to provide control namespace '{}'",
                    svc.namespace
                )));
            }
        }
    }
    Ok(())
}
