// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end local HTTP/SSE mock server integration tests for all four wire protocols and
//! [`oracle::OracleRouter`] (`failover`, `CancelToken`, `ETag` refresh, hot-reload, `Kernel` smoke).

mod anthropic;
mod gemini;
mod mock_server;
mod openai_chat;
mod openai_responses;
mod probe;
mod router;

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
