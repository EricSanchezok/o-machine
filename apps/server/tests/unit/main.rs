// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `o-machine-server`: 4-tier config, partitioned `ServerLayout` isolation,
//! `Keystore` offline ops, rolling file appender, onboarding mode routing, and terminal UI.

use std::error::Error;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

mod config;
mod keystore_and_ui;
mod layout;
mod logging_and_cli;
mod secrets_and_probe;
