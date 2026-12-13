// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `HttpCustomDriver` passing canonical `CerebellumStepRequest` / `CerebellumStepResponse` JSON
//! envelopes verbatim to third-party or bespoke remote policy servers.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use sdk::CancelToken;
use serde_json::json;

use crate::cerebellum::driver::{
    CerebellumDriver, apply_auth_header, elapsed_ms, run_bounded, truncate_diag,
};
use crate::contract::{
    CerebellumProtocol, CerebellumSpec, CerebellumStepRequest, CerebellumStepResponse,
    CerebellumTestReport, EmbodiedError, Result,
};

/// Remote driver for canonical pass-through `http_custom` endpoints.
pub(crate) struct HttpCustomDriver {
    http: reqwest::Client,
}

impl HttpCustomDriver {
    #[must_use]
    pub(crate) const fn new(http: reqwest::Client) -> Self {
        Self { http }
    }

    fn reset_url(endpoint: &str) -> String {
        format!("{}/reset", endpoint.trim_end_matches('/'))
    }
}

#[async_trait]
impl CerebellumDriver for HttpCustomDriver {
    async fn step(
        &self,
        spec: &CerebellumSpec,
        api_key: Option<&str>,
        req: &CerebellumStepRequest,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<CerebellumStepResponse> {
        let started = Instant::now();
        let builder = apply_auth_header(self.http.post(&spec.endpoint).json(req), spec, api_key);
        let resp = run_bounded(builder.send(), timeout, cancel, "http_custom request").await?;
        let status = resp.status();
        let body_text = run_bounded(resp.text(), timeout, cancel, "http_custom body").await?;
        if !status.is_success() {
            return Err(EmbodiedError::Transport(format!(
                "http_custom HTTP {status}: {}",
                truncate_diag(&body_text)
            )));
        }

        let mut parsed: CerebellumStepResponse =
            serde_json::from_str(&body_text).map_err(|err| {
                EmbodiedError::Transport(format!("invalid http_custom response JSON: {err}"))
            })?;
        if parsed.cerebellum_id.is_empty() {
            parsed.cerebellum_id.clone_from(&spec.id);
        }
        if parsed.latency_ms == 0 {
            parsed.latency_ms = elapsed_ms(started);
        }
        Ok(parsed)
    }

    async fn reset_session(
        &self,
        spec: &CerebellumSpec,
        api_key: Option<&str>,
        session_id: &str,
        timeout: Duration,
    ) -> Result<()> {
        if !spec.stateful_session {
            return Ok(());
        }
        let cancel = CancelToken::new();
        let builder = apply_auth_header(
            self.http
                .post(Self::reset_url(&spec.endpoint))
                .json(&json!({ "session_id": session_id })),
            spec,
            api_key,
        );
        let resp = run_bounded(builder.send(), timeout, &cancel, "http_custom reset").await?;
        if !resp.status().is_success() {
            return Err(EmbodiedError::Transport(format!(
                "http_custom reset HTTP {}",
                resp.status()
            )));
        }
        Ok(())
    }

    async fn probe(
        &self,
        spec: &CerebellumSpec,
        api_key: Option<&str>,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<CerebellumTestReport> {
        let started = Instant::now();
        let health_url = format!("{}/health", spec.endpoint.trim_end_matches('/'));
        let builder = apply_auth_header(self.http.get(&health_url), spec, api_key);
        match run_bounded(builder.send(), timeout, cancel, "http_custom health").await {
            Ok(resp) if resp.status().is_success() => Ok(CerebellumTestReport {
                cerebellum_id: (!spec.id.is_empty()).then(|| spec.id.clone()),
                protocol: CerebellumProtocol::HttpCustom,
                resolved_endpoint: health_url,
                resolved_model: spec.model.clone(),
                ok: true,
                latency_ms: elapsed_ms(started),
                message: format!("http_custom health probe OK (HTTP {})", resp.status()),
            }),
            Ok(resp) => Ok(CerebellumTestReport {
                cerebellum_id: (!spec.id.is_empty()).then(|| spec.id.clone()),
                protocol: CerebellumProtocol::HttpCustom,
                resolved_endpoint: health_url,
                resolved_model: spec.model.clone(),
                ok: false,
                latency_ms: elapsed_ms(started),
                message: format!(
                    "http_custom health endpoint returned HTTP {}",
                    resp.status()
                ),
            }),
            Err(err) => Ok(CerebellumTestReport {
                cerebellum_id: (!spec.id.is_empty()).then(|| spec.id.clone()),
                protocol: CerebellumProtocol::HttpCustom,
                resolved_endpoint: health_url,
                resolved_model: spec.model.clone(),
                ok: false,
                latency_ms: elapsed_ms(started),
                message: err.to_string(),
            }),
        }
    }
}
