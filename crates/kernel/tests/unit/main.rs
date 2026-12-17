// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular unit test suite for `kernel` foundational primitives, guardrails, alignment, and `PriorityInbox`.

use std::error::Error;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

mod align;
mod clock;
mod commutativity;
mod error;
mod guard;
mod hook;
mod identity;
mod inbox;
mod lease;
mod media_prune;
mod oracle;
mod skill;
mod telemetry;
mod trajectory;
