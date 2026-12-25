// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Versioned interactive answers. Companions compile only the client and optional
//! sandbox features. The extension daemon never evaluates an authored program.

mod compiler;
pub mod contract;
#[cfg(any(feature = "client", feature = "host"))]
mod projection;

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "host")]
pub mod env;
#[cfg(feature = "host")]
pub mod host;
#[cfg(any(feature = "host", feature = "sandbox"))]
mod javascript;
