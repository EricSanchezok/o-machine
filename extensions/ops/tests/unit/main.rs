// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod guard;
mod runner;
mod skills_and_handler;

pub type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
