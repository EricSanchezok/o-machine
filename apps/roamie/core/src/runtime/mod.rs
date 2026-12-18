// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stateful async `RoamieRuntime` orchestrating all 11 mobile domains atop `crates/sdk`.

pub mod blob;
pub mod bot;
pub mod chat;
pub mod extension;
pub mod image_compress;
pub mod lifecycle;
pub mod machine;
pub mod oracle;
pub mod push;
pub mod reducer;
pub mod session;
pub mod telemetry;
pub mod voice;
