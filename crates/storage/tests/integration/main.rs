// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Storage backend conformance and kernel-composition integration test suite.

#[cfg(feature = "in-memory")]
mod conformance;
#[cfg(feature = "in-memory")]
mod in_memory;

#[cfg(feature = "in-memory")]
pub(crate) type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
