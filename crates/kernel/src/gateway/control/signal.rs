// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Control Plane handlers and runtime guardrails for Channel 2 (`signal.emit` & `signal.list`):
//! bounded causal hop tracking ([`SignalCausalTracker`]) and deterministic per-extension sliding
//! rate limiting ([`SignalEmitLimiter`]).

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use proto::permissions::is_valid_signal_name;
use proto::signal::{
    CustomSignal, DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES, Signal, SignalEmitReceipt, SignalEmitRequest,
};
use proto::{ExtensionId, Value};
use serde_json::json;

use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;

const MAX_TRACKED_SIGNALS: usize = 4_096;
const MINUTE_WINDOW_MS: i64 = 60_000;

#[derive(Clone)]
struct TrackedSignal {
    hop: u8,
    correlation_id: String,
}

#[derive(Default)]
struct CausalTrackerState {
    order: VecDeque<String>,
    entries: HashMap<String, TrackedSignal>,
}

/// Bounded in-memory causal chain tracker assigning monotonic `sig_<n>` IDs, propagating
/// `correlation_id`, and enforcing hot-reloadable `signal_max_hops` across asynchronous reactions.
#[derive(Default)]
pub(crate) struct SignalCausalTracker {
    seq: AtomicU64,
    state: Mutex<CausalTrackerState>,
}

impl std::fmt::Debug for SignalCausalTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tracked = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len();
        f.debug_struct("SignalCausalTracker")
            .field("seq", &self.seq.load(Ordering::Relaxed))
            .field("tracked_signals", &tracked)
            .finish()
    }
}

impl SignalCausalTracker {
    /// Allocates a new `sig_<n>` ID, resolves optional `parent_signal_id` against `max_hops`,
    /// records the new entry in the bounded ring, and returns `(id, hop, parent_id, correlation_id)`.
    pub(crate) fn allocate_and_record(
        &self,
        parent_signal_id: Option<&str>,
        max_hops: u8,
    ) -> Result<(String, u8, Option<String>, String)> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let (hop, normalized_parent, parent_corr) = if let Some(raw_pid) = parent_signal_id {
            let pid = raw_pid.trim();
            if pid.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "'parent_signal_id' must not be empty".to_owned(),
                ));
            }
            let parent = guard.entries.get(pid).cloned().ok_or_else(|| {
                KernelError::InvalidArgument(format!("unknown or expired parent_signal_id '{pid}'"))
            })?;
            let next_hop = parent.hop.saturating_add(1);
            if next_hop > max_hops {
                return Err(KernelError::SignalHopLimitExceeded { max_hops });
            }
            (next_hop, Some(pid.to_owned()), Some(parent.correlation_id))
        } else {
            (0, None, None)
        };

        let seq = self.seq.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let id = format!("sig_{seq}");
        let correlation_id = parent_corr.unwrap_or_else(|| id.clone());

        if guard.entries.len() >= MAX_TRACKED_SIGNALS
            && let Some(oldest) = guard.order.pop_front()
        {
            guard.entries.remove(&oldest);
        }
        guard.order.push_back(id.clone());
        guard.entries.insert(
            id.clone(),
            TrackedSignal {
                hop,
                correlation_id: correlation_id.clone(),
            },
        );
        Ok((id, hop, normalized_parent, correlation_id))
    }
}

/// Deterministic `Clock`-backed per-extension sliding 60-second rate limiter for `"signal.emit"`.
#[derive(Default)]
pub(crate) struct SignalEmitLimiter {
    windows: Mutex<HashMap<ExtensionId, VecDeque<i64>>>,
}

impl std::fmt::Debug for SignalEmitLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("SignalEmitLimiter")
            .field("tracked_extensions", &count)
            .finish()
    }
}

impl SignalEmitLimiter {
    /// Checks and records one emit attempt for `ext_id` against `max_per_minute` (`0` disables).
    pub(crate) fn check_and_record(
        &self,
        ext_id: &ExtensionId,
        max_per_minute: u32,
        now_ms: i64,
    ) -> Result<()> {
        if max_per_minute == 0 {
            return Ok(());
        }
        let cutoff = now_ms.saturating_sub(MINUTE_WINDOW_MS);
        let mut guard = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = guard.entry(ext_id.clone()).or_default();
        while window.front().is_some_and(|&ts| ts <= cutoff) {
            window.pop_front();
        }
        if window.len() >= max_per_minute as usize {
            return Err(KernelError::SignalRateLimited { max_per_minute });
        }
        window.push_back(now_ms);
        Ok(())
    }
}

pub(super) fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    op: &str,
    payload: Value,
) -> Result<Value> {
    match op {
        "signal.list" => Ok(json!({ "signals": gw.list_signal_specs() })),
        "signal.emit" => handle_emit(gw, policy, payload),
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown signal control operation '{op}'"
        ))),
    }
}

fn handle_emit(gw: &Gateway, policy: &TokenPolicy, payload: Value) -> Result<Value> {
    let req: SignalEmitRequest = serde_json::from_value(payload).map_err(|err| {
        KernelError::InvalidArgument(format!("invalid signal.emit payload: {err}"))
    })?;

    if !is_valid_signal_name(&req.name) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid or reserved signal name '{}' (expected non-reserved '<namespace>.<event>')",
            req.name
        )));
    }

    if let Some(perms) = &policy.extension
        && !perms.allows_signal_emit(&req.name)
    {
        return Err(KernelError::Unauthorized(format!(
            "extension '{}' is not authorized to emit signal '{}'",
            perms.extension_id, req.name
        )));
    }

    let payload_bytes = serde_json::to_vec(&req.payload)
        .map_err(|err| {
            KernelError::InvalidArgument(format!("cannot serialize signal payload: {err}"))
        })?
        .len();
    if payload_bytes > DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES {
        return Err(KernelError::InvalidArgument(format!(
            "signal payload ({payload_bytes} bytes) exceeds max {DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES} bytes; store large binaries in BlobStore"
        )));
    }

    let cfg = gw.live_config.snapshot();
    let now_ms = gw.clock.now_ms();
    if let Some(perms) = &policy.extension {
        gw.signal_emit_limiter.check_and_record(
            &perms.extension_id,
            cfg.signal_max_emits_per_minute,
            now_ms,
        )?;
    }

    let (id, hop, parent_signal_id, correlation_id) = gw
        .signal_causal
        .allocate_and_record(req.parent_signal_id.as_deref(), cfg.signal_max_hops)?;

    let source = policy.to_actor();
    tracing::debug!(
        caller = %policy.source_id,
        signal = %req.name,
        signal_id = %id,
        hop,
        correlation_id = %correlation_id,
        "emitting custom signal"
    );

    let delivered_subscribers = gw
        .signals
        .publish_custom(Signal::Custom(Box::new(CustomSignal {
            id: id.clone(),
            name: req.name.clone(),
            source,
            ts_ms: now_ms,
            payload: req.payload,
            hop,
            parent_signal_id,
            correlation_id: Some(correlation_id.clone()),
        })));

    let receipt = SignalEmitReceipt {
        id,
        name: req.name,
        ts_ms: now_ms,
        hop,
        correlation_id,
        delivered_subscribers,
    };
    serde_json::to_value(receipt)
        .map_err(|err| KernelError::InvalidArgument(format!("encode signal.emit receipt: {err}")))
}
