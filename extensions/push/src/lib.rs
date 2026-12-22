// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lightweight push@1.0 and relay contracts have no daemon or provider dependency.

pub mod contract;
pub mod crypto;
pub mod relay;

#[cfg(feature = "client")]
pub mod cli;
#[cfg(feature = "ext-client")]
pub mod client;
#[cfg(any(feature = "host", feature = "client"))]
pub mod env;

#[cfg(any(feature = "ext-client", feature = "host"))]
mod provider;

#[cfg(feature = "host")]
mod catalog;
#[cfg(feature = "host")]
pub mod config;
#[cfg(feature = "host")]
mod dispatcher;
#[cfg(feature = "host")]
pub mod listener;
#[cfg(feature = "host")]
pub mod policy;
#[cfg(feature = "host")]
mod registry;
#[cfg(feature = "host")]
pub mod state;

#[cfg(feature = "host")]
mod handler;
#[cfg(feature = "host")]
mod worker;
#[cfg(feature = "host")]
pub use handler::PushService;
