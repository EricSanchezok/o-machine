// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party hot-pluggable real-time session and media control broker for O-Machine
//! (`om-ext-realtime`).
//!
//! Architecture boundaries:
//! - Pure-Rust `ExtensionPlane` control broker (`oms-ext-realtime`) built atop official
//!   zero-`libwebrtc` `livekit-api` behind an internal `RealtimeProvider` seam
//!   (`unsafe_code = "forbid"`, zero `kernel`/`gateway`/`axum`/`libwebrtc`/`openssl` production
//!   dependencies).
//! - Companion CLI (`om-realtime`) and lightweight typed [`RealtimeControlClient`] (`client`
//!   feature, zero `LiveKit` dependencies).

#![forbid(unsafe_code)]

#[cfg(feature = "client")]
pub mod cli;
pub mod client;
#[cfg(feature = "host")]
pub mod config;
pub mod contract;
pub mod env;
#[cfg(feature = "host")]
pub(crate) mod floor;
#[cfg(feature = "host")]
pub mod handler;
#[cfg(feature = "host")]
pub mod provider;
#[cfg(feature = "host")]
pub(crate) mod reconciler;
#[cfg(feature = "host")]
pub(crate) mod revocation;
#[cfg(feature = "host")]
pub mod state;

pub use client::{RealtimeControlClient, RealtimeControlHandle, RealtimeControlTransport};
#[cfg(feature = "host")]
pub use config::RealtimeRuntimeConfig;
pub use contract::*;
#[cfg(feature = "host")]
pub use handler::{
    GatewaySignalSink, GatewayStateBackend, RealtimeClock, RealtimeManager, RealtimeManagerInit,
    RealtimeSignalSink, ReconcileReport, RevocationOutcome, RevocationRetryPolicy,
    SystemRealtimeClock,
};
#[cfg(feature = "host")]
pub use provider::RealtimeProvider;
#[cfg(feature = "host")]
pub use state::RealtimeStateBackend;
