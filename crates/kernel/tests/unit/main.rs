// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular unit test suite for `kernel` foundational primitives, ordered leases, and queues.

use std::error::Error;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

mod cancel;
mod clock;
mod context;
mod error;
mod guard;
mod lease;
mod oracle;
mod queue;
mod telemetry;
