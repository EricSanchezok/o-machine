// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-plane `Gateway`, constant-time SHA-256 `TokenPolicy` authentication, and Control Plane RPC.

mod auth;
mod control;
mod pairing;
mod session;

pub use auth::{TokenPolicy, TokenSummary};
pub use pairing::{DEFAULT_PAIRING_TTL, MAX_PAIRING_TTL, MIN_PAIRING_TTL, PairingPolicy};
pub use session::{DataSession, Gateway};

pub(crate) use session::{GatewayInit, pending_channel_key};
