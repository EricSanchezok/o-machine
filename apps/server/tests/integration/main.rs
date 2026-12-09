// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for the `o-machine-server` headless daemon, `0600` keystore,
//! startup QR peer onboarding, Device-A → Device-B pairing, and offline KERI key rotation.

use std::error::Error;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

mod extension_ecosystem;
mod extension_host;
mod ops;
mod oracle_host;
mod remote_install;
mod server_lifecycle;
