// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared speech@1.0 Control contract. Mobile and desktop builds use only `client`.

mod contract;
pub use contract::*;
pub mod wave;

#[cfg(feature = "client")]
mod client;
#[cfg(feature = "client")]
pub use client::SpeechClient;

#[cfg(feature = "host")]
pub mod env;
#[cfg(feature = "host")]
mod handler;
#[cfg(feature = "host")]
pub use handler::SpeechService;
#[cfg(feature = "host")]
pub mod provider;
#[cfg(feature = "host")]
mod readings;
