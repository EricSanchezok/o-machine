// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A live watch is the only delivery route. Dropping either receiver makes
//! its corresponding sender unusable, including on handler cancellation.
use crate::contract::{
    CoarseLocationFix, DEFAULT_WATCH_WAIT_MS, FIX_TIMEOUT, LocationFix, LocationOutcome,
    LocationPermission, LocationPlatform, LocationResolution, LocationWatchRequest,
    MAX_WATCH_WAIT_MS, RETENTION, is_valid_location_id,
};
use proto::{CapabilityOutput, SourceId};
use sdk::ExtensionHandlerError;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    fmt::Write as _,
    time::Duration,
};
use tokio::{
    sync::{oneshot, watch},
    time::Instant,
};

use super::{Result, invalid, unauthorized};

const MAX_DEVICES: usize = 16;
const ROLLOVER_GRACE: Duration = Duration::from_secs(2);

pub(super) struct Devices {
    entries: BTreeMap<String, Device>,
    changes: watch::Sender<u64>,
}

impl Default for Devices {
    fn default() -> Self {
        let (changes, _) = watch::channel(0);
        Self {
            entries: BTreeMap::new(),
            changes,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct StoredCoarseFix {
    pub(super) latitude_e2: i16,
    pub(super) longitude_e2: i16,
    pub(super) accuracy_km: u16,
    pub(super) observed_at_ms: i64,
    expires_at: Instant,
}

impl StoredCoarseFix {
    fn anchor(fix: CoarseLocationFix, now_ms: i64, now: Instant) -> Self {
        let age = Duration::from_millis(fix.observed_age_ms);
        let observed_at_ms =
            now_ms.saturating_sub(i64::try_from(fix.observed_age_ms).unwrap_or(i64::MAX));
        Self {
            latitude_e2: fix.latitude_e2,
            longitude_e2: fix.longitude_e2,
            accuracy_km: fix.accuracy_km,
            observed_at_ms,
            expires_at: now + RETENTION.saturating_sub(age),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct AnchoredLocationFix {
    pub(super) latitude: f64,
    pub(super) longitude: f64,
    pub(super) accuracy_m: f64,
    pub(super) observed_at_ms: i64,
}

impl AnchoredLocationFix {
    fn anchor(fix: LocationFix, now_ms: i64) -> Self {
        Self {
            latitude: fix.latitude,
            longitude: fix.longitude,
            accuracy_m: fix.accuracy_m,
            observed_at_ms: now_ms
                .saturating_sub(i64::try_from(fix.observed_age_ms).unwrap_or(i64::MAX)),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum PendingOutcome {
    Precise(AnchoredLocationFix),
    Approximate(StoredCoarseFix),
    Denied,
    Unavailable,
    Invalid,
}

pub(super) enum RequestAttempt {
    Assigned(oneshot::Receiver<PendingOutcome>),
    WaitForWatch {
        changes: watch::Receiver<u64>,
        until: Instant,
    },
    Failed(CapabilityOutput),
}

pub(super) struct Device {
    pub(super) source: SourceId,
    installation: String,
    pub(super) platform: LocationPlatform,
    pub(super) permission: LocationPermission,
    pub(super) coarse: Option<StoredCoarseFix>,
    seen: Instant,
    rollover_until: Option<Instant>,
    waiting: Option<oneshot::Sender<String>>,
    pending: Option<Pending>,
}

struct Pending {
    request: String,
    started: Instant,
    reply: oneshot::Sender<PendingOutcome>,
}

impl Device {
    pub(super) fn available(&self) -> bool {
        self.waiting.as_ref().is_some_and(|tx| !tx.is_closed())
    }

    pub(super) fn live(&self, now: Instant) -> bool {
        self.available() || self.in_rollover_grace(now)
    }

    fn in_rollover_grace(&self, now: Instant) -> bool {
        self.rollover_until.is_some_and(|until| now < until)
    }

    fn owns(&self, source: &SourceId, installation: &str) -> bool {
        self.source == *source && self.installation == installation
    }

    fn remember(&mut self, fix: StoredCoarseFix) {
        if self
            .coarse
            .is_none_or(|old| old.expires_at <= fix.expires_at)
        {
            self.coarse = Some(fix);
        }
    }
}

// Keep the handle stable across service restarts without storing a device
// directory. A handle is only a lookup key. Always check full ownership.
fn device_id(source: &SourceId, installation: &str) -> String {
    let digest = Sha256::new()
        .chain_update(b"omachine/location/device/v1\0")
        .chain_update(installation)
        .chain_update(source.as_str())
        .finalize();
    let mut id = String::with_capacity(12);
    for byte in &digest[..6] {
        let _ = write!(id, "{byte:02x}");
    }
    id
}

fn request_nonce() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)
        .map_err(|_| ExtensionHandlerError::unavailable("Cannot allocate a location request"))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

fn offline() -> CapabilityOutput {
    CapabilityOutput::error_text(
        "device_unavailable",
        "No live fix. Ask the user to open Roamie on that phone or provide a place.",
    )
}

enum ResolutionUpdate {
    Precise(AnchoredLocationFix, StoredCoarseFix),
    Approximate(StoredCoarseFix),
    Denied,
    Unavailable,
}

impl Devices {
    fn notify_change(&self) {
        self.changes.send_modify(|version| {
            *version = version.wrapping_add(1);
        });
    }

    pub(super) fn reset(&mut self) {
        self.entries.clear();
        self.notify_change();
    }

    pub(super) fn revoke(&mut self, source: &SourceId) {
        let before = self.entries.len();
        self.entries.retain(|_, device| device.source != *source);
        if self.entries.len() != before {
            self.notify_change();
        }
    }

    pub(super) fn expire(&mut self, now: Instant) {
        let before = self.entries.len();
        self.entries.retain(|_, device| {
            if device.coarse.is_some_and(|fix| now >= fix.expires_at) {
                device.coarse = None;
            }
            if device.pending.as_ref().is_some_and(|pending| {
                pending.reply.is_closed()
                    || now.saturating_duration_since(pending.started) >= FIX_TIMEOUT
            }) {
                device.pending = None;
            }
            if !device.in_rollover_grace(now) {
                device.rollover_until = None;
            }
            let retain = device.available()
                || device.pending.is_some()
                || device.in_rollover_grace(now)
                || device.coarse.is_some();
            retain && now.saturating_duration_since(device.seen) < RETENTION
        });
        if self.entries.len() != before {
            self.notify_change();
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&String, &Device)> {
        self.entries.iter()
    }

    pub(super) fn watch(
        &mut self,
        source: &SourceId,
        watch: LocationWatchRequest,
        now_ms: i64,
        now: Instant,
    ) -> Result<(String, oneshot::Receiver<String>, Duration)> {
        if !is_valid_location_id(&watch.installation)
            || watch
                .coarse
                .is_some_and(|fix| !watch.permission.can_sample() || !fix.valid())
        {
            return Err(invalid());
        }
        let wait = match watch.wait_ms {
            None => Duration::from_millis(DEFAULT_WATCH_WAIT_MS),
            Some(ms) if (1..=MAX_WATCH_WAIT_MS).contains(&ms) => Duration::from_millis(ms),
            Some(_) => return Err(invalid()),
        };
        self.expire(now);
        let id = device_id(source, &watch.installation);
        let full = self.entries.len() >= MAX_DEVICES;
        let device = match self.entries.entry(id.clone()) {
            Entry::Occupied(slot) => {
                let device = slot.into_mut();
                if !device.owns(source, &watch.installation) || device.platform != watch.platform {
                    return Err(invalid());
                }
                device
            }
            Entry::Vacant(_) if full => {
                return Err(ExtensionHandlerError::unavailable(
                    "Too many registered phones",
                ));
            }
            Entry::Vacant(slot) => slot.insert(Device {
                source: source.clone(),
                installation: watch.installation,
                platform: watch.platform,
                permission: watch.permission,
                coarse: None,
                seen: now,
                rollover_until: None,
                waiting: None,
                pending: None,
            }),
        };
        device.seen = now;
        device.rollover_until = None;
        device.permission = watch.permission;
        if !watch.permission.can_sample() {
            device.coarse = None;
        } else if let Some(fix) = watch.coarse {
            device.remember(StoredCoarseFix::anchor(fix, now_ms, now));
        }
        // A new wait replaces a lost connection. An old reply cannot complete
        // the next call, even if both connections use the same pairing.
        device.pending = None;
        let (tx, rx) = oneshot::channel();
        device.waiting = Some(tx);
        self.notify_change();
        Ok((id, rx, wait))
    }

    pub(super) fn begin_rollover(&mut self, id: &str, now: Instant) {
        if let Some(device) = self.entries.get_mut(id)
            && !device.available()
        {
            device.rollover_until = Some(now + ROLLOVER_GRACE);
        }
    }

    pub(super) fn try_request(
        &mut self,
        id: &str,
        now: Instant,
        allow_grace: bool,
    ) -> Result<RequestAttempt> {
        self.expire(now);
        let Some(device) = self.entries.get_mut(id) else {
            return Ok(RequestAttempt::Failed(CapabilityOutput::error_text(
                "unknown_device",
                "Use a listed device ID from <device_locations> or ask which phone to use.",
            )));
        };
        if device.permission == LocationPermission::Denied {
            return Ok(RequestAttempt::Failed(denied()));
        }
        if device.available() {
            let request = request_nonce()?;
            if let Some(wait) = device.waiting.take()
                && wait.send(request.clone()).is_ok()
            {
                let (reply, result) = oneshot::channel();
                device.rollover_until = None;
                device.pending = Some(Pending {
                    request,
                    started: now,
                    reply,
                });
                return Ok(RequestAttempt::Assigned(result));
            }
        }
        if allow_grace && let Some(until) = device.rollover_until.filter(|&until| now < until) {
            return Ok(RequestAttempt::WaitForWatch {
                changes: self.changes.subscribe(),
                until,
            });
        }
        Ok(RequestAttempt::Failed(offline()))
    }

    pub(super) fn resolve(
        &mut self,
        source: &SourceId,
        result: &LocationResolution,
        now_ms: i64,
        now: Instant,
    ) -> Result<()> {
        let device = self
            .entries
            .get_mut(&device_id(source, &result.installation))
            .filter(|d| d.owns(source, &result.installation))
            .ok_or_else(unauthorized)?;
        let pending = device.pending.as_ref().ok_or_else(unauthorized)?;
        if pending.request != result.request
            || now.saturating_duration_since(pending.started) >= FIX_TIMEOUT
            || pending.reply.is_closed()
        {
            return Err(unauthorized());
        }
        let max_age = now.saturating_duration_since(pending.started);
        // The single-use request nonce belongs to this authenticated device.
        // Consume pending immediately so an invalid fix never leaks the slot.
        let pending = device.pending.take().ok_or_else(unauthorized)?;
        let update = match result.outcome {
            LocationOutcome::Precise(fix)
                if device.permission != LocationPermission::Approximate
                    && fix.valid()
                    && Duration::from_millis(fix.observed_age_ms) <= max_age =>
            {
                let Some(coarse) = fix
                    .coarse()
                    .map(|c| StoredCoarseFix::anchor(c, now_ms, now))
                else {
                    let _ = pending.reply.send(PendingOutcome::Invalid);
                    return Err(invalid());
                };
                ResolutionUpdate::Precise(AnchoredLocationFix::anchor(fix, now_ms), coarse)
            }
            LocationOutcome::Approximate(fix)
                if fix.valid() && Duration::from_millis(fix.observed_age_ms) <= max_age =>
            {
                ResolutionUpdate::Approximate(StoredCoarseFix::anchor(fix, now_ms, now))
            }
            LocationOutcome::Denied => ResolutionUpdate::Denied,
            LocationOutcome::Unavailable => ResolutionUpdate::Unavailable,
            _ => {
                let _ = pending.reply.send(PendingOutcome::Invalid);
                return Err(invalid());
            }
        };
        let outcome = match update {
            ResolutionUpdate::Precise(fix, _) => PendingOutcome::Precise(fix),
            ResolutionUpdate::Approximate(fix) => PendingOutcome::Approximate(fix),
            ResolutionUpdate::Denied => PendingOutcome::Denied,
            ResolutionUpdate::Unavailable => PendingOutcome::Unavailable,
        };
        pending.reply.send(outcome).map_err(|_| unauthorized())?;
        device.seen = now;
        match update {
            ResolutionUpdate::Denied => {
                device.permission = LocationPermission::Denied;
                device.coarse = None;
                device.rollover_until = None;
                self.notify_change();
            }
            ResolutionUpdate::Precise(_, coarse) => {
                device.permission = LocationPermission::Precise;
                device.remember(coarse);
                device.rollover_until = Some(now + ROLLOVER_GRACE);
            }
            ResolutionUpdate::Approximate(coarse) => {
                device.permission = LocationPermission::Approximate;
                device.remember(coarse);
                device.rollover_until = Some(now + ROLLOVER_GRACE);
            }
            ResolutionUpdate::Unavailable => {
                device.rollover_until = Some(now + ROLLOVER_GRACE);
            }
        }
        Ok(())
    }
}

pub(super) fn denied() -> CapabilityOutput {
    CapabilityOutput::error_text(
        "permission_denied",
        "Location is unavailable by permission. Ask for a place instead.",
    )
}
