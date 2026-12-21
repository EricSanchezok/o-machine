// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One user-selected, expiring conversation on this installation. Progress
//! never authorizes a remote action or creates a background connection.

use super::{
    RoamieRuntime, RuntimeError, RuntimeResult, SessionHandle, bot, machine, now_ms,
    server_clock::ServerClock,
    worker::{Resources, Worker},
};
use crate::{
    RoamieError,
    contract::{bot::BotActivity, connection::SynchronizationState},
    storage::{Pairing, ProgressPin},
};
use proto::{BotId, store::BotStatus};
use serde::Serialize;

const PIN_LIFETIME_MS: i64 = 8 * 60 * 60 * 1_000;

/// Only reference, running and timestamps belong on system surfaces. Pairing
/// and recipient are for the foreground app's follow controls.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct ProgressStatus {
    pub reference: String,
    pub pairing: String,
    pub bot_id: Option<BotId>,
    pub observed_at_ms: i64,
    pub expires_at_ms: i64,
    pub running: bool,
}

impl std::fmt::Debug for ProgressStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgressStatus")
            .field("running", &self.running)
            .finish_non_exhaustive()
    }
}

impl From<&ProgressPin> for ProgressStatus {
    fn from(pin: &ProgressPin) -> Self {
        Self {
            reference: pin.reference(),
            pairing: pin.pairing_id(),
            bot_id: pin.bot_id.clone(),
            observed_at_ms: pin.observed_at_ms,
            expires_at_ms: expiry(pin),
            running: pin.running,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProgressDestination {
    Main {
        pairing: String,
        generation: String,
    },
    Bot {
        pairing: String,
        generation: String,
        #[serde(flatten)]
        activity: BotActivity,
    },
}

fn expiry(pin: &ProgressPin) -> i64 {
    pin.started_at_ms.saturating_add(PIN_LIFETIME_MS)
}

// A minor correction to wall time does not revoke an explicit choice. The
// original expiry is fixed, and a significant rollback still fails closed.
fn pin_is_current(pin: &ProgressPin, now: i64) -> bool {
    const CLOCK_TOLERANCE_MS: i64 = 5_000;
    (pin.observed_at_ms.saturating_sub(CLOCK_TOLERANCE_MS)..expiry(pin)).contains(&now)
}

fn main_activity(session: &super::session::Session) -> RuntimeResult<bool> {
    let chat = session.stored.chat()?;
    chat.environment().require_delivery_connection()?;
    if chat.history_progress().synchronization != SynchronizationState::Current {
        return Err(RoamieError::ConnectionUnavailable.into());
    }
    Ok(chat.active_trajectories().next().is_some())
}

impl Resources {
    pub(super) fn clear_progress_owner(&mut self, pairing: &Pairing) {
        if self
            .progress
            .as_ref()
            .is_some_and(|pin| pin.belongs_to(pairing))
        {
            self.progress = None;
        }
    }

    fn require_pin(&self, reference: &str) -> RuntimeResult<&ProgressPin> {
        let now = now_ms()?;
        let Some(pin) = self.progress.as_ref() else {
            return Err(RoamieError::StaleOperation.into());
        };
        if pin.reference() != reference
            || !pin_is_current(pin, now)
            || self
                .store
                .progress_pin()?
                .is_none_or(|stored| stored.reference() != reference)
        {
            return Err(RoamieError::StaleOperation.into());
        }
        Ok(pin)
    }

    pub(super) fn observe_bot_progress(
        &mut self,
        pairing: &Pairing,
        bots: &[BotActivity],
    ) -> RuntimeResult<()> {
        let Some(pin) = self.progress.as_mut().filter(|pin| pin.belongs_to(pairing)) else {
            return Ok(());
        };
        // This is a bounded roster. Absence is not evidence of completion.
        if let Some(id) = &pin.bot_id
            && let Some(bot) = bots.iter().find(|bot| bot.bot_id == *id)
        {
            self.store
                .observe_progress(pin, now_ms()?, bot.status == BotStatus::Running)?;
        }
        Ok(())
    }
}

impl Worker {
    pub(super) fn progress_deadline(&self) -> Option<tokio::time::Instant> {
        let pin = self.resources.progress.as_ref()?;
        let remaining = expiry(pin).saturating_sub(now_ms().ok()?);
        let wait = u64::try_from(remaining.min(PIN_LIFETIME_MS)).unwrap_or(0);
        Some(tokio::time::Instant::now() + std::time::Duration::from_millis(wait))
    }

    pub(super) fn refresh_progress(&mut self) -> RuntimeResult<()> {
        let Some(pin) = self.resources.progress.as_mut() else {
            return Ok(());
        };
        let now = now_ms()?;
        if !pin_is_current(pin, now) {
            let result = self.resources.store.unpin_progress(pin);
            self.resources.progress = None;
            result?;
        } else if pin.bot_id.is_none()
            && let Some(session) = self.selection.active()
            && pin.belongs_to(&session.pairing)
            && let Ok(running) = main_activity(session)
        {
            self.resources.store.observe_progress(pin, now, running)?;
        }
        Ok(())
    }
}

impl SessionHandle {
    /// All decisions carry the previous local reference. A stale dialog must
    /// never replace the pin from a newer explicit action on another screen.
    pub async fn pin_progress(
        &self,
        bot_id: Option<BotId>,
        expected: Option<String>,
    ) -> RuntimeResult<()> {
        let bot_running = if let Some(id) = &bot_id {
            let activity = self
                .control(|client| async move { bot::verified_activity(&client, id).await })
                .await?;
            Some(activity.status == BotStatus::Running)
        } else {
            None
        };
        self.call(move |session, resources| {
            resources.host.require_online()?;
            session
                .stored
                .chat()?
                .environment()
                .require_delivery_connection()?;
            if resources.progress.as_ref().map(ProgressPin::reference) != expected {
                return Err(RoamieError::StaleOperation.into());
            }
            let running = match bot_running {
                Some(value) => value,
                None => main_activity(session)?,
            };
            let pin = resources.store.pin_progress(
                &session.pairing,
                bot_id,
                now_ms()?,
                running,
                resources.progress.as_ref(),
            )?;
            resources.progress = Some(pin);
            Ok(())
        })
        .await
    }
}

impl RoamieRuntime {
    /// Stopping a local surface is always available, even offline.
    pub async fn unpin_progress(&self, reference: String) -> RuntimeResult<()> {
        self.call(move |worker| {
            let resources = &mut worker.resources;
            let Some(pin) = &resources.progress else {
                return Ok(());
            };
            if pin.reference() != reference {
                return Err(RoamieError::StaleOperation.into());
            }
            resources.store.unpin_progress(pin)?;
            resources.progress = None;
            Ok(())
        })
        .await
    }

    /// A reference identifies a local row, never a machine supplied by the OS.
    /// Recheck after network work, before changing the active conversation.
    pub async fn open_progress(&self, reference: String) -> RuntimeResult<ProgressDestination> {
        let (client, pairing, bot_id, selection) = self
            .call({
                let reference = reference.clone();
                move |worker| {
                    let resources = &worker.resources;
                    resources.host.require_online()?;
                    let pin = resources.require_pin(&reference)?;
                    let pairing = resources
                        .store
                        .pairings()?
                        .into_iter()
                        .find(|p| pin.belongs_to(p))
                        .ok_or(RuntimeError::Refused)?;
                    if !pairing.profile().planes.data
                        || (pin.bot_id.is_some() && !pairing.profile().planes.control)
                    {
                        return Err(RuntimeError::PermissionDenied);
                    }
                    let client = machine::client(resources, &pairing)?;
                    Ok((
                        client,
                        pairing,
                        pin.bot_id.clone(),
                        worker.entry_selection(),
                    ))
                }
            })
            .await?;
        let verification = async {
            machine::authenticate(&client, pairing.profile(), &ServerClock::default()).await?;
            match bot_id {
                Some(id) => Ok(Some(bot::verified_activity(&client, &id).await?)),
                None => Ok(None),
            }
        }
        .await;
        let instance = pairing.instance_id();
        let (session_id, activity) = self
            .call(move |worker| {
                worker.resources.require_pin(&reference)?;
                worker.open_verified(&selection, pairing, verification)
            })
            .await?;
        let generation = session_id.generation.into();
        Ok(match activity {
            Some(activity) => ProgressDestination::Bot {
                pairing: instance,
                generation,
                activity,
            },
            None => ProgressDestination::Main {
                pairing: instance,
                generation,
            },
        })
    }
}
