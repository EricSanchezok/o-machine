// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Offline unit tests for `crates/oracle` (`catalog`, `error`, `media`, `retry`, `sse`).

mod catalog;
mod error;
mod media;
mod retry;
mod sse;

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
