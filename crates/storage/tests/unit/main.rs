// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit test suite for `crates/storage` shared primitives (`digest`, `bundle`).

mod bundle;
mod digest;
#[cfg(feature = "sqlite")]
mod sqlite_codec;

#[cfg(feature = "in-memory")]
pub(crate) type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
