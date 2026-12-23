// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for `gateway` across real loopback TCP/HTTP/WebSocket connections.

#![cfg(all(feature = "server", feature = "client"))]

use std::error::Error;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

mod blob_download;
mod blob_previews;
mod control_and_blobs;
mod data_plane;
mod extension_plane;
pub(crate) mod harness;
mod http_failover;
mod identity_and_pairing;
#[cfg(all(feature = "iroh-server", feature = "iroh-client"))]
mod iroh_transport;
mod presentation;
mod preview_cache;
mod resilience;
mod signal_plane;
