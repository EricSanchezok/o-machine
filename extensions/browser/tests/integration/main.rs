// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration test suite for `om-ext-browser`:
//! - `e2e_mock`: deterministic loopback `GatewayServer` + `WS /v1/extension` + `/v1/blobs` +
//!   `BeforeInfer` `Zone 3A` hook + `BotStatus::Closed` reaping + `browser.*` Control Plane RPCs.
//! - `e2e_pinchtab`: live `PinchTab` + headless Chrome end-to-end test (enabled when
//!   `OMACHINE_BROWSER_LIVE_TEST=1`).

mod e2e_mock;
mod e2e_pinchtab;
mod harness;
