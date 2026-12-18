// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party hot-pluggable OS push notification broker extension (`om-ext-push`).
//!
//! Exposes `push@1.0` and `signal:push@1.0` with zero LLM tools and zero compile-time coupling
//! to `crates/kernel`.

#[cfg(feature = "client")]
pub mod cli;
pub mod client;
#[cfg(feature = "host")]
pub mod config;
pub mod contract;
#[cfg(feature = "host")]
pub mod crypto;
#[cfg(feature = "host")]
pub mod dispatcher;
pub mod env;
#[cfg(feature = "host")]
pub mod handler;
#[cfg(feature = "host")]
pub mod listener;
#[cfg(feature = "host")]
pub mod policy;
#[cfg(feature = "host")]
pub mod provider;
#[cfg(feature = "host")]
pub mod state;
