// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Control Plane non-exclusive Signal Bus session lifecycle ([`SignalSession`]) and live custom
//! signal catalog ([`SignalCatalog`]), symmetric with `gateway::data` and `gateway::extension`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use proto::permissions::is_valid_signal_name;
use proto::signal::{
    MAX_SIGNAL_DESCRIPTION_BYTES, MAX_SIGNAL_SCHEMA_BYTES, MAX_SIGNAL_SPECS_PER_EXTENSION,
    RuntimeChangeKind, SignalFilter, SignalSpec, SignalSummary,
};
use proto::{Actor, PresentationFormats, SignalContract, SourceId};

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::control::json_serialized_len_bounded;
use crate::signal::SignalSubscription;

/// Active non-exclusive Control Plane Signal Bus session (`WS /v1/signal`).
///
/// Tracks `RuntimeMetrics::active_signal_sessions` via RAII, mirroring [`super::DataSession`]
/// and [`super::ExtensionSession`].
pub struct SignalSession {
    gateway: Arc<Gateway>,
    source_id: SourceId,
    revoked: CancelToken,
    presentation_formats: Arc<PresentationFormats>,
    closed: bool,
}

impl std::fmt::Debug for SignalSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalSession")
            .field("source_id", &self.source_id)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl SignalSession {
    /// Returns the authenticated operator/device [`SourceId`] bound to this signal stream.
    #[inline]
    pub fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    /// Cancellation token fired immediately if the backing bearer token is revoked or expires.
    #[inline]
    pub fn revoked_token(&self) -> &CancelToken {
        &self.revoked
    }

    /// Validates `filter` and builds a replacement [`SignalSubscription`] bound to this session,
    /// retaining its negotiated [`PresentationFormats`].
    pub fn resubscribe(&self, filter: SignalFilter) -> Result<SignalSubscription> {
        self.gateway.resubscribe_signals_with_formats(
            &self.source_id,
            filter,
            Arc::clone(&self.presentation_formats),
        )
    }

    /// Explicitly disconnects this signal session and decrements `active_signal_sessions`.
    pub fn disconnect(mut self) {
        self.release();
    }

    fn release(&mut self) {
        if !self.closed {
            self.closed = true;
            self.gateway.metrics.dec_active_signal_sessions();
        }
    }
}

impl Drop for SignalSession {
    fn drop(&mut self) {
        self.release();
    }
}

struct SignalSpecEntry {
    owner_node: Option<(SourceId, u64)>,
    contract: Option<SignalContract>,
    description: String,
    payload_schema: Option<proto::Value>,
}

/// Thread-safe registry of online declared custom [`SignalSpec`] entries surfaced via `"signal.list"`.
#[derive(Default)]
pub(super) struct SignalCatalog {
    entries: RwLock<HashMap<String, SignalSpecEntry>>,
}

impl SignalCatalog {
    /// Lists all online declared custom signal specs sorted deterministically by signal name.
    pub(super) fn list(&self) -> Vec<SignalSummary> {
        let mut out: Vec<SignalSummary> = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(name, entry)| SignalSummary {
                name: name.clone(),
                contract: entry.contract.clone(),
                owner: entry.owner_node.as_ref().map(|(src, _)| src.clone()),
                description: entry.description.clone(),
                payload_schema: entry.payload_schema.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Validates cardinality, syntax, metadata ceilings, and ownership conflicts for `specs`.
    pub(super) fn validate_remote(&self, source_id: &SourceId, specs: &[SignalSpec]) -> Result<()> {
        if specs.len() > MAX_SIGNAL_SPECS_PER_EXTENSION {
            return Err(KernelError::InvalidArgument(format!(
                "signal_specs exceeds maximum of {MAX_SIGNAL_SPECS_PER_EXTENSION} entries per extension"
            )));
        }
        let mut seen = HashSet::with_capacity(specs.len());
        let map = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for spec in specs {
            if !is_valid_signal_name(&spec.name) {
                return Err(KernelError::InvalidArgument(format!(
                    "invalid or reserved signal name '{}' in registration",
                    spec.name
                )));
            }
            if spec.description.trim().len() > MAX_SIGNAL_DESCRIPTION_BYTES {
                return Err(KernelError::InvalidArgument(format!(
                    "signal '{}' description exceeds maximum of {MAX_SIGNAL_DESCRIPTION_BYTES} bytes",
                    spec.name
                )));
            }
            if let Some(schema) = &spec.payload_schema
                && json_serialized_len_bounded(schema, MAX_SIGNAL_SCHEMA_BYTES).is_err()
            {
                return Err(KernelError::InvalidArgument(format!(
                    "signal '{}' payload_schema exceeds maximum of {MAX_SIGNAL_SCHEMA_BYTES} bytes",
                    spec.name
                )));
            }
            if !seen.insert(spec.name.as_str()) {
                return Err(KernelError::InvalidArgument(format!(
                    "duplicate signal spec '{}' in registration",
                    spec.name
                )));
            }
            if let Some(existing) = map.get(&spec.name) {
                let owned_by_same =
                    matches!(&existing.owner_node, Some((owner, _)) if owner == source_id);
                if !owned_by_same {
                    return Err(KernelError::InvalidArgument(format!(
                        "signal '{}' is already declared by another provider",
                        spec.name
                    )));
                }
            }
        }
        Ok(())
    }

    /// Atomically replaces all [`SignalSpec`] entries owned by `source_id`, returning `true` if changed.
    pub(super) fn replace_remote(
        &self,
        source_id: &SourceId,
        epoch: u64,
        specs: Vec<SignalSpec>,
    ) -> bool {
        let mut map = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let had_existing = map
            .values()
            .any(|entry| matches!(&entry.owner_node, Some((owner, _)) if owner == source_id));
        let has_new = !specs.is_empty();
        map.retain(|_, entry| !matches!(&entry.owner_node, Some((owner, _)) if owner == source_id));
        for spec in specs {
            map.insert(
                spec.name,
                SignalSpecEntry {
                    owner_node: Some((source_id.clone(), epoch)),
                    contract: spec.contract,
                    description: spec.description.trim().to_owned(),
                    payload_schema: spec.payload_schema,
                },
            );
        }
        had_existing || has_new
    }

    /// Atomically removes every [`SignalSpec`] owned by `(source_id, epoch)`.
    pub(super) fn unregister_remote(&self, source_id: &SourceId, epoch: u64) -> usize {
        let mut map = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = map.len();
        map.retain(|_, entry| {
            !matches!(
                &entry.owner_node,
                Some((owner, ep)) if owner == source_id && *ep == epoch
            )
        });
        before.saturating_sub(map.len())
    }
}

impl Gateway {
    /// Lists all online declared custom signal specs (`"signal.list"`), sorted by signal name.
    #[must_use]
    pub fn list_signal_specs(&self) -> Vec<SignalSummary> {
        self.signal_catalog.list()
    }

    /// Opens a non-exclusive Control Plane signal stream (`WS /v1/signal`) backed by an RAII
    /// [`SignalSession`] handle tracking `RuntimeMetrics::active_signal_sessions`.
    ///
    /// Defaults to legacy text-only presentation projection; use
    /// [`Gateway::open_signal_stream_with_formats`] to negotiate presentation formats.
    ///
    /// Requires an operator or paired-device token with `planes.control == true` and rejects
    /// extension tokens (extensions use least-privilege `WS /v1/extension`).
    pub fn open_signal_stream(
        self: &Arc<Self>,
        token: &str,
        filter: SignalFilter,
    ) -> Result<(SignalSession, SignalSubscription)> {
        self.open_signal_stream_with_formats(token, filter, PresentationFormats::default())
    }

    /// Opens a non-exclusive Control Plane signal stream (`WS /v1/signal`) with negotiated
    /// [`PresentationFormats`] gated by `auth.policy.allows_presentations()`.
    pub fn open_signal_stream_with_formats(
        self: &Arc<Self>,
        token: &str,
        filter: SignalFilter,
        formats: PresentationFormats,
    ) -> Result<(SignalSession, SignalSubscription)> {
        let auth = self
            .tokens
            .authenticate_with_revocation(token, self.clock.now_ms())?;
        if !auth.policy.planes.control || auth.policy.extension.is_some() {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks control signal stream permission",
                auth.policy.source_id
            )));
        }
        filter.validate().map_err(KernelError::InvalidArgument)?;
        let presentation_formats = Arc::new(if auth.policy.allows_presentations() {
            formats
        } else {
            PresentationFormats::default()
        });
        let actor = auth.policy.to_actor();
        let sub = self
            .signals
            .subscribe_for(filter, Some(actor))
            .with_presentation_formats(Arc::clone(&presentation_formats));
        self.metrics.inc_active_signal_sessions();
        let session = SignalSession {
            gateway: Arc::clone(self),
            source_id: auth.policy.source_id,
            revoked: auth.revoked,
            presentation_formats,
            closed: false,
        };
        Ok((session, sub))
    }

    /// Replaces the [`SignalFilter`] on an already-authenticated Control Plane signal stream
    /// with default legacy text-only presentation projection.
    pub fn resubscribe_signals(
        &self,
        source_id: &SourceId,
        filter: SignalFilter,
    ) -> Result<SignalSubscription> {
        self.resubscribe_signals_with_formats(
            source_id,
            filter,
            Arc::new(PresentationFormats::default()),
        )
    }

    fn resubscribe_signals_with_formats(
        &self,
        source_id: &SourceId,
        filter: SignalFilter,
        presentation_formats: Arc<PresentationFormats>,
    ) -> Result<SignalSubscription> {
        filter.validate().map_err(KernelError::InvalidArgument)?;
        Ok(self
            .signals
            .subscribe_for(
                filter,
                Some(Actor::Control {
                    source_id: source_id.clone(),
                }),
            )
            .with_presentation_formats(presentation_formats))
    }

    pub(super) fn validate_remote_signal_specs(
        &self,
        source_id: &SourceId,
        specs: &[SignalSpec],
    ) -> Result<()> {
        self.signal_catalog.validate_remote(source_id, specs)
    }

    pub(super) fn replace_remote_signal_specs(
        &self,
        source_id: &SourceId,
        epoch: u64,
        specs: Vec<SignalSpec>,
    ) {
        if self.signal_catalog.replace_remote(source_id, epoch, specs) {
            self.notify_runtime_changed(RuntimeChangeKind::Signals);
        }
    }

    pub(super) fn unregister_remote_signal_specs(&self, source_id: &SourceId, epoch: u64) -> usize {
        let removed = self.signal_catalog.unregister_remote(source_id, epoch);
        if removed > 0 {
            self.notify_runtime_changed(RuntimeChangeKind::Signals);
        }
        removed
    }
}
