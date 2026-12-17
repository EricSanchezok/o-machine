// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod logging;
mod oauth_loopback;
mod tray_assets;
mod window_controllers;

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
