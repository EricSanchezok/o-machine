// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A live watch is the only delivery route. Dropping either receiver makes
//! its corresponding sender unusable, including on handler cancellation.
use crate::contract::{CoarseFix, FIX_TIMEOUT, Outcome, Permission, Platform, Resolution, Watch};
use proto::{CapabilityOutput, SourceId};
use sdk::ExtensionHandlerError;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    fmt::Write as _,
    time::Duration,
};
use tokio::{sync::oneshot, time::Instant};

use super::{Result, invalid, unauthorized};

const MAX_DEVICES: usize = 16;
const RETENTION: Duration = Duration::from_mins(30);
const CLOCK_TOLERANCE: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Devices(BTreeMap<String, Device>);

pub(super) struct Device {
    pub(super) source: SourceId,
    installation: String,
    pub(super) platform: Platform,
    pub(super) permission: Permission,
    pub(super) coarse: Option<CoarseFix>,
    seen: Instant,
    waiting: Option<oneshot::Sender<String>>,
    pending: Option<Pending>,
}

struct Pending {
    request: String,
    started: Instant,
    reply: oneshot::Sender<Outcome>,
}

impl Device {
    pub(super) fn available(&self) -> bool {
        self.waiting.as_ref().is_some_and(|tx| !tx.is_closed())
    }

    fn owns(&self, source: &SourceId, installation: &str) -> bool {
        self.source == *source && self.installation == installation
    }

    fn remember(&mut self, fix: CoarseFix) {
        if self
            .coarse
            .is_none_or(|old| old.observed_at_ms <= fix.observed_at_ms)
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

fn recent(time: i64, now: i64, max_age: Duration) -> bool {
    let elapsed = now.saturating_sub(time);
    let limit = if elapsed < 0 {
        CLOCK_TOLERANCE
    } else {
        max_age
    };
    Duration::from_millis(elapsed.unsigned_abs()) <= limit
}

impl Devices {
    pub(super) fn revoke(&mut self, source: &SourceId) {
        self.0.retain(|_, phone| phone.source != *source);
    }

    pub(super) fn expire(&mut self, now: i64) {
        self.0.retain(|_, phone| {
            if phone
                .coarse
                .is_some_and(|p| !recent(p.observed_at_ms, now, RETENTION))
            {
                phone.coarse = None;
            }
            if phone
                .pending
                .as_ref()
                .is_some_and(|p| p.reply.is_closed() || p.started.elapsed() >= FIX_TIMEOUT)
            {
                phone.pending = None;
            }
            phone.seen.elapsed() < RETENTION
        });
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&String, &Device)> {
        self.0.iter()
    }

    pub(super) fn watch(
        &mut self,
        source: &SourceId,
        watch: Watch,
        now: i64,
    ) -> Result<oneshot::Receiver<String>> {
        if !crate::contract::valid_id(&watch.installation)
            || watch.coarse.is_some_and(|fix| {
                !watch.permission.can_sample()
                    || !fix.valid()
                    || !recent(fix.observed_at_ms, now, RETENTION)
            })
        {
            return Err(invalid());
        }
        self.expire(now);
        let id = device_id(source, &watch.installation);
        let full = self.0.len() >= MAX_DEVICES;
        let phone = match self.0.entry(id) {
            Entry::Occupied(slot) => {
                let phone = slot.into_mut();
                if !phone.owns(source, &watch.installation) || phone.platform != watch.platform {
                    return Err(invalid());
                }
                phone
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
                seen: Instant::now(),
                waiting: None,
                pending: None,
            }),
        };
        phone.seen = Instant::now();
        phone.permission = watch.permission;
        if !watch.permission.can_sample() {
            phone.coarse = None;
        } else if let Some(fix) = watch.coarse {
            phone.remember(fix);
        }
        // A new wait replaces a lost connection. An old reply cannot complete
        // the next call, even if both connections use the same pairing.
        phone.pending = None;
        let (tx, rx) = oneshot::channel();
        phone.waiting = Some(tx);
        Ok(rx)
    }

    pub(super) fn request(
        &mut self,
        id: &str,
    ) -> std::result::Result<oneshot::Receiver<Outcome>, CapabilityOutput> {
        let Some(phone) = self.0.get_mut(id) else {
            return Err(CapabilityOutput::error_text(
                "unknown_device",
                "Use a listed device ID or ask which phone to use.",
            ));
        };
        if phone.permission == Permission::Denied {
            return Err(denied());
        }
        let offline = || {
            CapabilityOutput::error_text(
                "device_unavailable",
                "No live fix. Ask the user to open Roamie on that phone or provide a place.",
            )
        };
        let request = request_nonce().map_err(|_| offline())?;
        let wait = phone.waiting.take().ok_or_else(offline)?;
        wait.send(request.clone()).map_err(|_| offline())?;
        let (reply, result) = oneshot::channel();
        phone.pending = Some(Pending {
            request,
            started: Instant::now(),
            reply,
        });
        Ok(result)
    }

    pub(super) fn resolve(
        &mut self,
        source: &SourceId,
        result: &Resolution,
        now: i64,
    ) -> Result<()> {
        let phone = self
            .0
            .get_mut(&device_id(source, &result.installation))
            .filter(|d| d.owns(source, &result.installation))
            .ok_or_else(unauthorized)?;
        let pending = phone.pending.as_ref().ok_or_else(unauthorized)?;
        if pending.request != result.request
            || pending.started.elapsed() >= FIX_TIMEOUT
            || pending.reply.is_closed()
        {
            return Err(unauthorized());
        }
        let max_age = pending.started.elapsed() + CLOCK_TOLERANCE;
        let coarse = match &result.outcome {
            Outcome::Precise(fix)
                if phone.permission != Permission::Approximate
                    && fix.valid()
                    && recent(fix.observed_at_ms, now, max_age) =>
            {
                fix.coarse()
            }
            Outcome::Approximate(fix)
                if fix.valid() && recent(fix.observed_at_ms, now, max_age) =>
            {
                Some(*fix)
            }
            Outcome::Denied | Outcome::Unavailable => None,
            _ => return Err(invalid()),
        };
        let pending = phone.pending.take().ok_or_else(unauthorized)?;
        let denied = matches!(result.outcome, Outcome::Denied);
        pending
            .reply
            .send(result.outcome)
            .map_err(|_| unauthorized())?;
        if denied {
            phone.permission = Permission::Denied;
            phone.coarse = None;
        } else if let Some(fix) = coarse {
            phone.remember(fix);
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
