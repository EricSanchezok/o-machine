// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Preserve a voice across a bounded sequence without retaining text, audio or credentials.
//! A missing or replayed part aborts the sequence instead of silently changing voices.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use sdk::ExtensionHandlerError;

use crate::{MAX_READING_PARTS, ReadingPart};

const MAX_ACTIVE_READINGS: usize = 64;
const MAX_IDLE: Duration = Duration::from_secs(90);

struct Reading {
    actor: String,
    next: ReadingPart,
    voice: String,
    revision: u64,
    last_requested: Instant,
}

#[derive(Default)]
pub(super) struct ActiveReadings(Mutex<Vec<Reading>>);

impl ActiveReadings {
    pub(super) fn select_voice(
        &self,
        actor: &str,
        part: Option<ReadingPart>,
        revision: u64,
        current_revision: u64,
        current_voice: &str,
    ) -> Result<String, ExtensionHandlerError> {
        let Some(mut part) = part else {
            return current(revision, current_revision, current_voice);
        };
        if part.id.len() != 32
            || !part.id.bytes().all(|c| c.is_ascii_hexdigit())
            || !(1..=MAX_READING_PARTS).contains(&part.count)
            || part.index >= part.count
        {
            return Err(ExtensionHandlerError::invalid_argument(
                "Invalid reading part",
            ));
        }
        let mut entries = self
            .0
            .lock()
            .map_err(|_| ExtensionHandlerError::unavailable("Speech is busy"))?;
        entries.retain(|entry| entry.last_requested.elapsed() < MAX_IDLE);
        let existing = entries
            .iter()
            .position(|entry| entry.actor == actor && entry.next.id == part.id);
        let voice = if let Some(index) = existing {
            let entry = &entries[index];
            if entry.next.index != part.index
                || entry.next.count != part.count
                || entry.revision != revision
            {
                return Err(stale());
            }
            entries.swap_remove(index).voice
        } else if part.index == 0 {
            current(revision, current_revision, current_voice)?
        } else {
            return Err(stale());
        };
        part.index += 1;
        if part.index < part.count {
            if entries.len() >= MAX_ACTIVE_READINGS {
                return Err(ExtensionHandlerError::unavailable(
                    "Too many active readings",
                ));
            }
            entries.push(Reading {
                actor: actor.to_owned(),
                next: part,
                voice: voice.clone(),
                revision,
                last_requested: Instant::now(),
            });
        }
        Ok(voice)
    }
}

fn current(revision: u64, active: u64, voice: &str) -> Result<String, ExtensionHandlerError> {
    if revision == active {
        Ok(voice.to_owned())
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
