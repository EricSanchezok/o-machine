// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration test suite for `sdk` (`ExtensionClient` / `ExtensionHandler`).

#![cfg(feature = "ext")]

mod extension_client;
mod harness;

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error>>;
