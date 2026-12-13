// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod agent_skills_and_update;
mod env_and_cli;
mod layout_and_store;
mod stream_and_commands;

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error>>;
