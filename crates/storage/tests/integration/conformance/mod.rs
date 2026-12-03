// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Backend-agnostic black-box conformance suites verifying every persistence contract defined in
//! `crates/kernel`.
//!
//! Every future storage backend (`sqlite`, `fs`, `postgres`, `s3`) plugs directly into these
//! five modules so behavioral parity is proven identically across engines.

pub(crate) mod blob_store;
pub(crate) mod bot_store;
pub(crate) mod event_store;
pub(crate) mod state_store;
pub(crate) mod telemetry;
