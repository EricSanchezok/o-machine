// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular offline unit test suite for `om-ext-embodied`.

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

mod cli_ui;
mod contract_and_config;
mod frame_codec;
mod vault_and_layout;
