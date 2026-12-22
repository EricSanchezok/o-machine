// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The OS supplies only a versioned hint. Resolve and verify the authoritative
//! destination before switching machines. Never trust a URI's routing parameters.

use super::{Installation, RoamieRuntime, RuntimeError, RuntimeResult, broker::trusted};
use crate::{
    contract::{bot::BotActivity, push::NotificationEntry},
    runtime::{bot, machine, selection::EntrySelection, server_clock::ServerClock},
    storage::{Pairing, SecretVault, VaultSlot},
};
use om_ext_push::{
    contract::{Destination, Resolve},
    crypto::{Hint, OpaqueId, Receipt},
};
use proto::{
    control::EventGetRequest,
    event::{EventKind, EventStream},
};
use sdk::OMachineClient;
use std::sync::Arc;

/// Preliminary check for app-rendered notifications. Requires no database or
/// network. A match permits only neutral text. A tap always runs `accept_notification`.
pub fn recognizes_notification(
    vault: &dyn SecretVault,
    instance_id: &str,
    encoded: &str,
    trusted_origins: &[String],
) -> bool {
    let Ok(hint) = Hint::parse(encoded) else {
        return false;
    };
    let Some(slot) = VaultSlot::push_for_instance(instance_id) else {
        return false;
    };
    let Ok(Some(bytes)) = vault.read(&slot) else {
        return false;
    };
    let Ok(device) = Installation::decode(&bytes) else {
        return false;
    };
    let Ok(now) = super::now_ms() else {
        return false;
    };
    if !trusted(&device.broker.origin, trusted_origins) {
        return false;
    }
    match &hint {
        Hint::Challenge { registration, .. } => device.pending.is_some_and(|route| {
            route.grant.registration == *registration && route.pending_at(now)
        }),
        Hint::Notification { .. } => device.active.is_some_and(|route| {
            route.registered_until.is_some_and(|expiry| expiry > now)
                && Receipt::open(&hint, route.grant.registration, &route.hint_key, now).is_ok()
        }),
    }
}

enum VerifiedDestination {
    Reply(u64),
    Bot(BotActivity),
}

struct Recipient {
    device: Installation,
    pairing: Pairing,
    client: Arc<OMachineClient>,
    selected: EntrySelection,
}

impl RoamieRuntime {
    /// Native notification callbacks call this only after unlock and foreground.
    /// A challenge may finish enrollment but may never activate a conversation.
    pub async fn accept_notification(
        &self,
        encoded: &str,
        trusted_origins: Vec<String>,
    ) -> RuntimeResult<NotificationEntry> {
        let hint = Hint::parse(encoded).map_err(|_| RuntimeError::Refused)?;
        let change = self.notifications.begin_change().await;
        let challenge = matches!(hint, Hint::Challenge { .. });
        let recipient = self.recipient(hint.registration(), challenge).await?;
        let device = &recipient.device;
        if !trusted(&device.broker.origin, &trusted_origins) {
            return Err(RuntimeError::PermissionDenied);
        }
        let pairing = recipient.pairing.instance_id();
        if let Hint::Challenge { challenge, .. } = hint {
            let confirmation = self
                .confirm_push(
                    &recipient.client,
                    &recipient.pairing,
                    recipient.device,
                    challenge,
                )
                .await;
            if let Err(error) = confirmation {
                if error.ends_authentication() {
                    self.call(move |worker| {
                        worker.record_pairing_denial(&recipient.pairing, error)
                    })
                    .await?;
                }
                return Err(error);
            }
            drop(change);
            self.synchronize_visibility().await;
            return Ok(NotificationEntry::Confirmed { pairing });
        }

        let verification = recipient.resolve(&hint).await;
        let (session_id, destination) = self
            .call(move |worker| {
                worker.open_verified(&recipient.selected, recipient.pairing, verification)
            })
            .await?;
        let generation = session_id.generation.into();
        Ok(match destination {
            VerifiedDestination::Reply(event_id) => NotificationEntry::Reply {
                generation,
                pairing,
                event_id: event_id.to_string(),
            },
            VerifiedDestination::Bot(activity) => NotificationEntry::Bot {
                generation,
                pairing,
                activity,
            },
        })
    }

    async fn recipient(&self, registration: OpaqueId, challenge: bool) -> RuntimeResult<Recipient> {
        self.call(move |worker| {
            let resources = &worker.resources;
            resources.host.require_online()?;
            if !resources.host.device.notifications_permitted {
                return Err(RuntimeError::PermissionDenied);
            }
            for pairing in resources.store.pairings()? {
                if pairing.blocked_outbox_count().is_some() {
                    continue;
                }
                let Some(device) = Installation::read(resources, &pairing)? else {
                    continue;
                };
                let route = if challenge {
                    device.pending.as_ref()
                } else {
                    device.active.as_ref()
                };
                if route.is_some_and(|route| route.grant.registration == registration) {
                    return Ok(Recipient {
                        device,
                        client: machine::client(resources, &pairing)?,
                        pairing,
                        selected: worker.entry_selection(),
                    });
                }
            }
            Err(RuntimeError::Refused)
        })
        .await
    }
}

impl Recipient {
    async fn resolve(&self, hint: &Hint) -> RuntimeResult<VerifiedDestination> {
        let route = self.device.active.as_ref().ok_or(RuntimeError::Refused)?;
        // Authenticate the ciphertext before any network work. Use the paired
        // server's signed clock for expiry, including after a clock adjustment.
        let receipt = Receipt::open(hint, route.grant.registration, &route.hint_key, i64::MIN)
            .map_err(|_| RuntimeError::Refused)?;
        let clock = ServerClock::default();
        machine::authenticate(&self.client, self.pairing.profile(), &clock).await?;
        let sample = clock.sample(&self.client).await?;
        if sample.remaining(receipt.expires_at_ms).is_zero() || !sample.continuous() {
            return Err(RuntimeError::Refused);
        }
        let request = Resolve {
            proof: self.device.proof(route),
            receipt: receipt.id,
        };
        let broker = self.device.broker.connect(&self.client).await?;
        match broker.resolve(&request).await? {
            Destination::Reply { event_id } => {
                self.require_reply(event_id).await?;
                Ok(VerifiedDestination::Reply(event_id))
            }
            Destination::Bot { bot_id } => {
                if !self.device.preferences.followed_bots.contains(&bot_id) {
                    return Err(RuntimeError::Refused);
                }
                let activity = bot::verified_activity(&self.client, &bot_id).await?;
                Ok(VerifiedDestination::Bot(activity))
            }
        }
    }

    async fn require_reply(&self, event_id: u64) -> RuntimeResult<()> {
        if !self.device.preferences.replies || event_id == 0 {
            return Err(RuntimeError::Refused);
        }
        let source = &self.pairing.channel().source_id;
        let result = self
            .client
            .timeline()
            .event_get(&EventGetRequest {
                timeline: format!("channel:{source}"),
                event_id,
                around: 0,
            })
            .await?;
        let event = result.event.ok_or(RuntimeError::Refused)?;
        if event.id != event_id
            || event.interrupted
            || !matches!(event.stream, EventStream::Channel(ref channel) if channel == source)
            || !matches!(event.kind, EventKind::Assistant(ref reply) if reply.calls.is_empty())
        {
            return Err(RuntimeError::Refused);
        }
        Ok(())
    }
}
