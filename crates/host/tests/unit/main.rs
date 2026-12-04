// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[cfg(feature = "tui")]
mod env_and_ui;
#[cfg(feature = "bundle")]
mod extension;
mod fs;
#[cfg(feature = "migrate")]
mod migrate;
#[cfg(feature = "process")]
mod process;

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error>>;
