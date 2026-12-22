// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One durable record per installation and pairing. A new transport epoch starts
//! suspended. Only an authenticated registration can re-arm an installation.

use proto::SourceId;
use serde::{Deserialize, Serialize};

use crate::{
    contract::{
        Destination, FOREGROUND_LEASE_MS, MAX_REGISTRATION_MS, Preferences, Proof, Register,
        Registration, RegistrationState,
    },
    crypto::{Fingerprint, OpaqueId, Secret},
    dispatcher::Delivery,
    listener::Activity,
    policy::{Audience, follows, valid_preferences},
    relay::{Grant, MAX_SEND_LIFETIME_MS, Outcome, SendRequest},
};

const MAX_HISTORY: usize = 64;

#[derive(Clone, Serialize, Deserialize)]
pub struct Device {
    pub(crate) source: SourceId,
    pub(crate) installation: Fingerprint,
    pub(crate) registration: OpaqueId,
    pub(crate) origin: String,
    preferences: Preferences,
    registered_at_ms: i64,
    expires_at_ms: i64,
    sequence: u64,
    invalid_address: bool,
    deliveries: Vec<Delivery>,
    #[serde(skip)]
    authorized: bool,
    #[serde(skip)]
    foreground_until_ms: i64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Credentials {
    pub(crate) grant: Grant,
    pub(crate) hint_key: Secret,
}

impl Device {
    pub fn enroll(
        source: SourceId,
        request: &Register,
        relay_expiry: i64,
        now: i64,
    ) -> Option<Self> {
        let expires_at_ms = request
            .expires_at_ms
            .min(relay_expiry)
            .min(now.saturating_add(MAX_REGISTRATION_MS));
        if expires_at_ms <= now || !valid_preferences(&request.preferences) {
            return None;
        }
        Some(Self {
            source,
            installation: request.installation.fingerprint(),
            registration: request.grant.registration,
            origin: request.relay_origin.clone(),
            preferences: request.preferences.clone(),
            registered_at_ms: now,
            expires_at_ms,
            sequence: 0,
            invalid_address: false,
            deliveries: vec![],
            authorized: true,
            foreground_until_ms: presence_deadline(request.foreground, now),
        })
    }

    pub fn owns(&self, source: &SourceId, proof: &Proof) -> bool {
        self.registration == proof.registration
            && self.source == *source
            && proof.installation.matches(&self.installation)
    }

    pub fn state(&self, now: i64) -> RegistrationState {
        if now >= self.expires_at_ms {
            RegistrationState::Expired
        } else if self.invalid_address {
            RegistrationState::InvalidAddress
        } else if !self.authorized {
            RegistrationState::Paused
        } else {
            RegistrationState::Active
        }
    }

    pub fn summary(&self, now: i64) -> Registration {
        Registration {
            id: self.registration,
            state: self.state(now),
            expires_at_ms: self.expires_at_ms,
            sequence: self.sequence,
        }
    }

    pub fn suspend(&mut self) {
        self.authorized = false;
        self.foreground_until_ms = 0;
        self.deliveries.clear();
    }

    /// Only an exact renewal may keep live deliveries. An address rotation,
    /// authority change or revocation retires all receipts for the previous route.
    pub(crate) fn renew_from(&mut self, old: &Self, now: i64) {
        if old.registration == self.registration && old.origin == self.origin {
            self.sequence = old.sequence;
            if old.state(now) == RegistrationState::Active {
                self.registered_at_ms = old.registered_at_ms;
                self.deliveries.clone_from(&old.deliveries);
            }
        }
    }

    pub fn set_presence(&mut self, sequence: u64, foreground: bool, now: i64) {
        if sequence > self.sequence && self.state(now) == RegistrationState::Active {
            self.sequence = sequence;
            self.foreground_until_ms = presence_deadline(foreground, now);
            if foreground {
                for entry in &mut self.deliveries {
                    entry.suppress();
                }
            }
        }
    }

    pub fn update(&mut self, preferences: Preferences) -> bool {
        if !valid_preferences(&preferences) {
            return false;
        }
        self.deliveries
            .retain(|entry| follows(&preferences, &entry.destination));
        self.preferences = preferences;
        true
    }

    fn audience(&self) -> Audience<'_> {
        Audience {
            source: &self.source,
            preferences: &self.preferences,
            foreground_until_ms: self.foreground_until_ms,
        }
    }

    pub fn enqueue(&mut self, activity: &Activity, now: i64) -> Option<OpaqueId> {
        self.deliveries.retain(|entry| entry.expires_at_ms > now);
        if self.state(now) != RegistrationState::Active
            || activity.occurred_at_ms < self.registered_at_ms
            || activity.occurred_at_ms > now.saturating_add(30_000)
            || now.saturating_sub(activity.occurred_at_ms) >= MAX_SEND_LIFETIME_MS
            || !self
                .audience()
                .eligible(activity.channel.as_ref(), &activity.destination, now)
            || self
                .deliveries
                .iter()
                .any(|entry| entry.suppresses(activity, now))
        {
            return None;
        }
        if self.deliveries.len() >= MAX_HISTORY {
            self.deliveries.remove(0);
        }
        let entry = Delivery::new(activity, now);
        let id = entry.id();
        self.deliveries.push(entry);
        Some(id)
    }

    pub fn due_at(&self, delivery: OpaqueId) -> Option<i64> {
        self.deliveries
            .iter()
            .find_map(|entry| entry.due_at(delivery))
    }

    pub(crate) fn suppress_waiting(&mut self, delivery: OpaqueId) {
        if let Some(entry) = self
            .deliveries
            .iter_mut()
            .find(|entry| entry.id() == delivery)
        {
            entry.suppress();
        }
    }

    pub fn prepare(
        &mut self,
        delivery: OpaqueId,
        grant: Grant,
        hint_key: &Secret,
        now: i64,
    ) -> Option<SendRequest> {
        if grant.registration != self.registration || self.state(now) != RegistrationState::Active {
            return None;
        }
        let index = self
            .deliveries
            .iter()
            .position(|entry| entry.due_at(delivery).is_some_and(|time| time <= now))?;
        let entry = &self.deliveries[index];
        let channel =
            matches!(entry.destination, Destination::Reply { .. }).then_some(&self.source);
        if now >= entry.deadline() || !self.audience().eligible(channel, &entry.destination, now) {
            self.deliveries[index].suppress();
            return None;
        }
        self.deliveries[index]
            .prepare(grant, hint_key, self.expires_at_ms)
            .ok()
    }

    pub fn finish(
        &mut self,
        registration: OpaqueId,
        delivery: OpaqueId,
        outcome: Outcome,
        now: i64,
    ) -> bool {
        if registration != self.registration
            || !self
                .deliveries
                .iter_mut()
                .any(|entry| entry.finish(delivery, outcome, now))
        {
            return false;
        }
        match outcome {
            Outcome::InvalidAddress => {
                self.suspend();
                self.invalid_address = true;
            }
            // A provider outage says nothing about this registration.
            Outcome::Denied => self.suspend(),
            _ => {}
        }
        true
    }

    pub fn consume(&mut self, receipt: OpaqueId, now: i64) -> Option<Destination> {
        if self.state(now) != RegistrationState::Active {
            return None;
        }
        self.deliveries
            .iter_mut()
            .find_map(|entry| entry.consume(receipt, now))
    }
}

fn presence_deadline(foreground: bool, now: i64) -> i64 {
    if foreground {
        now.saturating_add(FOREGROUND_LEASE_MS)
    } else {
        0
    }
}
