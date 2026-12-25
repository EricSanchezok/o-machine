// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Preserve synthesis settings across a bounded sequence without retaining text, audio or credentials.
//! A missing or replayed part aborts the sequence instead of silently changing destinations.

use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use sdk::ExtensionHandlerError;

use super::{ReadingPart, route::SynthesisPlan};

const MAX_ACTIVE_READINGS: usize = 64;
const MAX_READINGS_PER_ACTOR: usize = 8;
const MAX_IDLE: Duration = Duration::from_secs(90);

type Result<T> = std::result::Result<T, ExtensionHandlerError>;

struct Reading {
    actor: String,
    next: ReadingPart,
    plan: SynthesisPlan,
    revision: u64,
    last_activity: Instant,
    in_flight: Option<Arc<()>>,
}

#[derive(Clone, Default)]
pub(super) struct ActiveReadings(Arc<Mutex<Vec<Reading>>>);

/// A dropped provider future retires its sequence. Ticket identity fences a late
/// completion from a new reading even if a client reuses the same ID.
pub(super) struct ReadingPartGuard {
    pub(super) plan: SynthesisPlan,
    readings: ActiveReadings,
    ticket: Option<Arc<()>>,
}

impl ActiveReadings {
    fn entries(&self) -> Result<MutexGuard<'_, Vec<Reading>>> {
        self.0
            .lock()
            .map_err(|_| ExtensionHandlerError::unavailable("Speech is busy"))
    }

    pub(super) fn begin_part(
        &self,
        actor: &str,
        part: Option<ReadingPart>,
        revision: u64,
        current_revision: u64,
        current_plan: Result<SynthesisPlan>,
    ) -> Result<ReadingPartGuard> {
        let Some(part) = part else {
            return Ok(ReadingPartGuard {
                plan: current(revision, current_revision, current_plan?)?,
                readings: self.clone(),
                ticket: None,
            });
        };
        let mut entries = self.entries()?;
        entries.retain(|reading| {
            reading.in_flight.is_some() || reading.last_activity.elapsed() < MAX_IDLE
        });
        // Take the existing sequence first. A replay or a malformed continuation
        // must invalidate it, including a synthesis still running for that ID.
        let previous = entries
            .iter()
            .position(|reading| reading.actor == actor && reading.next.id == part.id)
            .map(|index| entries.remove(index));
        if !part.is_valid() {
            return Err(ExtensionHandlerError::invalid_argument(
                "Invalid reading part",
            ));
        }
        let plan = current_plan?;
        let plan = if let Some(reading) = previous {
            if reading.in_flight.is_some()
                || reading.next.index != part.index
                || reading.next.count != part.count
                || reading.revision != revision
                || reading.plan.destination != plan.destination
            {
                return Err(stale());
            }
            reading.plan
        } else if part.index == 0 {
            current(revision, current_revision, plan)?
        } else {
            return Err(stale());
        };
        // A one-part reading can itself span multiple audio blocks.
        make_room(&mut entries, actor)?;
        let ticket = Arc::new(());
        entries.push(Reading {
            actor: actor.to_owned(),
            next: part,
            plan: plan.clone(),
            revision,
            last_activity: Instant::now(),
            in_flight: Some(ticket.clone()),
        });
        Ok(ReadingPartGuard {
            plan,
            readings: self.clone(),
            ticket: Some(ticket),
        })
    }
}

fn make_room(entries: &mut Vec<Reading>, actor: &str) -> Result<()> {
    if entries.len() < MAX_ACTIVE_READINGS
        && entries
            .iter()
            .filter(|reading| reading.actor == actor)
            .count()
            < MAX_READINGS_PER_ACTOR
    {
        return Ok(());
    }
    // A client that interrupted playback can replace its own oldest idle
    // sequence, but cannot displace another client or an active provider call.
    let (index, _) = entries
        .iter()
        .enumerate()
        .filter(|(_, reading)| reading.actor == actor && reading.in_flight.is_none())
        .min_by_key(|(_, reading)| reading.last_activity)
        .ok_or_else(|| ExtensionHandlerError::unavailable("Too many active readings"))?;
    entries.remove(index);
    Ok(())
}

impl ReadingPartGuard {
    pub(super) fn check_active(&self) -> Result<()> {
        if let Some(ticket) = &self.ticket
            && !self
                .readings
                .entries()?
                .iter()
                .any(|reading| reading.owns(ticket))
        {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) fn complete(mut self) -> Result<String> {
        if let Some(ticket) = self.ticket.take() {
            let mut entries = self.readings.entries()?;
            let index = entries
                .iter()
                .position(|reading| reading.owns(&ticket))
                .ok_or_else(stale)?;
            let reading = &mut entries[index];
            reading.next.index += 1;
            if reading.next.index == reading.next.count {
                entries.remove(index);
            } else {
                reading.in_flight = None;
                reading.last_activity = Instant::now();
            }
        }
        Ok(std::mem::take(&mut self.plan.voice))
    }
}

impl Drop for ReadingPartGuard {
    fn drop(&mut self) {
        if let Some(ticket) = &self.ticket
            && let Ok(mut entries) = self.readings.entries()
        {
            entries.retain(|reading| !reading.owns(ticket));
        }
    }
}

impl Reading {
    fn owns(&self, ticket: &Arc<()>) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, ticket))
    }
}

fn current(revision: u64, active: u64, plan: SynthesisPlan) -> Result<SynthesisPlan> {
    if revision == active {
        Ok(plan)
    } else {
        Err(stale())
    }
}

fn stale() -> ExtensionHandlerError {
    ExtensionHandlerError::new(
        "revision_changed",
        "Refresh Speech settings before continuing",
    )
}
