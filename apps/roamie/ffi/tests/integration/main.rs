// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Real SDK and SQLite behind the same native boundary as the generated libraries.

#[path = "../../../core/tests/integration/harness.rs"]
mod harness;

mod host;
mod presentation;
mod sessions;

mod bots;
mod media;
mod native;
mod speech;
