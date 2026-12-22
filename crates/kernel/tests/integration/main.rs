// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular integration and concurrency test suite for `kernel`.

use std::error::Error;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

mod bot_lifecycle;
mod capability;
mod client_surface;
mod commutativity;
mod compaction;
mod concurrent_foreground;
mod extension_ecosystem;
mod extension_primitives;
mod gateway;
pub(crate) mod harness;
mod inference_guardrails;
mod observability;
mod passive_tape_and_auth;
mod presentation;
mod semantic_errors;
mod skills;
mod turn_loop;
