// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration test suite for `om-ext-browser`:
//! - `e2e_mock`: deterministic loopback `GatewayServer` + `WS /v1/extension` + `/v1/blobs` +
//!   `BeforeInfer` `Zone 3A` hook + `BotStatus::Closed` reaping + `browser.*` Control Plane RPCs.
//! - `action_receipts` (Unix): local HTTP responses and supervised process cleanup.
//! - `activation`, `tab_navigation` and `e2e_pinchtab`: live Chrome tests run with `--ignored`.

#[cfg(unix)]
mod action_receipts;
mod activation;
mod e2e_mock;
mod e2e_pinchtab;
mod harness;
mod tab_navigation;
