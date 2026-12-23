// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular unit and golden wire contract test suite for `proto`.

use std::error::Error;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

mod attachment;
mod capability;
mod ecosystem;
mod event;
mod extension;
mod id;
mod identity;
mod oracle;
mod policy;
mod presentation;
mod skill;
mod time;
mod transport;
mod wire;
