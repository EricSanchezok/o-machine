// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Estimate server deadlines for one verified transport. A wall-clock reading
//! only detects discontinuities, never how much time a ticket has left.

use super::{RuntimeError, RuntimeResult};
use sdk::OMachineClient;
use std::time::{Duration, SystemTime};
use tokio::{sync::Mutex, time::Instant};

const MAX_SAMPLE_AGE: Duration = Duration::from_mins(5);
const CLOCK_TOLERANCE: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct ServerClock {
    sample: Mutex<Option<ClockSample>>,
}

#[derive(Clone, Copy)]
pub(super) struct ClockSample {
    started: Instant,
    wall_started: SystemTime,
    signed_at_ms: i64,
}

impl ServerClock {
    /// Authentication takes the first sample. Concurrent renewals share a fresh
    /// challenge if the device slept, its clock jumped or the sample aged out.
    pub(super) async fn sample(&self, client: &OMachineClient) -> RuntimeResult<ClockSample> {
        let mut current = self.sample.lock().await;
        if let Some(sample) = *current
            && sample.started.elapsed() < MAX_SAMPLE_AGE
            && sample.continuous()
        {
            return Ok(sample);
        }
        let started = Instant::now();
        let wall_started = SystemTime::now();
        let snapshot = client.identity().fetch(true).await?;
        let signed_at_ms = snapshot.proof.ok_or(RuntimeError::Protocol)?.signed_at;
        let sample = ClockSample {
            started,
            wall_started,
            signed_at_ms,
        };
        *current = Some(sample);
        Ok(sample)
    }
}

impl ClockSample {
    pub(super) fn continuous(self) -> bool {
        self.wall_started
            .elapsed()
            .is_ok_and(|elapsed| elapsed.abs_diff(self.started.elapsed()) < CLOCK_TOLERANCE)
    }

    pub(super) fn remaining(self, expires_at_ms: i64) -> Duration {
        // Charge the full challenge round trip to the ticket. Anchoring at
        // receipt instead could extend a shortened bearer by response latency.
        let remaining_ms = expires_at_ms.saturating_sub(self.signed_at_ms);
        Duration::from_millis(u64::try_from(remaining_ms).unwrap_or_default())
            .saturating_sub(self.started.elapsed())
    }
}
