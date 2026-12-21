// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration test suite over real loopback `GatewayServer`,
//! `TokenPolicy::extension(manifest.to_permissions())`, `WS /v1/extension`, real `axum` Mock
//! Cerebellum HTTP servers (`DJev`, `OpenAI`, `ActionChunk`, Custom), real Reverse-WS + `OMBF` Binary
//! Mock Body clients, and managed `StdioTransport` subprocesses.

mod control_order;
mod decision_options;
mod emergency_control;
mod handoff;
mod harness;
mod lease;
mod notifications;
mod scenarios;
