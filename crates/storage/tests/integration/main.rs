// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Storage backend conformance and kernel-composition integration test suite.

#[cfg(any(feature = "in-memory", all(feature = "sqlite", feature = "fs")))]
mod conformance;
#[cfg(feature = "fs")]
mod fs_secret;
#[cfg(feature = "in-memory")]
mod in_memory;
#[cfg(any(feature = "in-memory", all(feature = "sqlite", feature = "fs")))]
mod oracle;
#[cfg(all(feature = "sqlite", feature = "fs"))]
mod presentation;
#[cfg(all(feature = "sqlite", feature = "fs"))]
mod sqlite_fs;

#[cfg(any(feature = "in-memory", feature = "fs"))]
pub(crate) type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
