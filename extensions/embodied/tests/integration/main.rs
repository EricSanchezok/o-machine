// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration test suite over real loopback `GatewayServer`,
//! `TokenPolicy::extension(manifest.to_permissions())`, `WS /v1/extension`, real `axum` Mock
//! Cerebellum HTTP servers (`DJev`, `OpenAI`, `ActionChunk`, Custom), real Reverse-WS + `OMBF` Binary
//! Mock Body clients, and managed `StdioTransport` subprocesses covering all 10 Spec 0025
//! acceptance scenarios.

mod harness;
mod notifications;
mod scenarios;
