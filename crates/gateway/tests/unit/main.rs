// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit test suite for `gateway` codec, protocol negotiation, range parsing, and reconnect policy.

use std::error::Error;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

mod codec;
mod protocol;
#[cfg(feature = "client")]
mod reconnect;
