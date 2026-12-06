// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-endpoint pool with sticky active selection, dual loopback/remote HTTP clients
//! (preventing OS proxy blackholing on loopback addresses), and parallel Happy-Eyeballs probing.

use std::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use proto::MachineId;
use tokio::task::JoinSet;

use super::{HealthStatus, map_reqwest_err};
use crate::error::{GatewayError, Result};
use crate::protocol::{
    PATH_HEALTHZ, is_loopback_endpoint, is_secure_or_loopback_endpoint, normalize_endpoint_url,
};

/// Enforces the client plaintext-HTTP guardrail before transmitting bearer tokens or pairing codes.
pub(super) fn ensure_endpoint_transport_allowed(
    endpoint: &str,
    allow_insecure_http: bool,
) -> Result<()> {
    if allow_insecure_http || is_secure_or_loopback_endpoint(endpoint) {
        return Ok(());
    }
    Err(GatewayError::InsecureEndpoint(format!(
        "refusing to transmit credentials over non-loopback plaintext endpoint '{endpoint}'; \
         use HTTPS/WSS or explicitly opt in via allow_insecure_http / --allow-insecure-http"
    )))
}

pub(super) struct EndpointPool {
    endpoints: RwLock<Vec<String>>,
    active_idx: AtomicUsize,
    verified_endpoint: RwLock<Option<String>>,
    loopback_http: reqwest::Client,
    remote_http: reqwest::Client,
}

impl EndpointPool {
    pub(super) fn new_with_policy(
        raw_endpoints: &[String],
        connect_timeout: Duration,
        request_timeout: Duration,
        allow_insecure_http: bool,
    ) -> Result<Self> {
        let normalized = normalize_allowed_list(raw_endpoints, allow_insecure_http)?;
        let loopback_http = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .timeout(request_timeout)
            .tcp_nodelay(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|err| GatewayError::Http {
                status: 0,
                message: format!("build loopback HTTP client failed: {err}"),
            })?;
        let remote_http = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .timeout(request_timeout)
            .tcp_nodelay(true)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| GatewayError::Http {
                status: 0,
                message: format!("build remote HTTP client failed: {err}"),
            })?;
        Ok(Self {
            endpoints: RwLock::new(normalized),
            active_idx: AtomicUsize::new(0),
            verified_endpoint: RwLock::new(None),
            loopback_http,
            remote_http,
        })
    }

    pub(super) fn with_http_client_policy(
        raw_endpoints: &[String],
        http: reqwest::Client,
        allow_insecure_http: bool,
    ) -> Result<Self> {
        let normalized = normalize_allowed_list(raw_endpoints, allow_insecure_http)?;
        Ok(Self {
            endpoints: RwLock::new(normalized),
            active_idx: AtomicUsize::new(0),
            verified_endpoint: RwLock::new(None),
            loopback_http: http.clone(),
            remote_http: http,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.endpoints
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub(super) fn endpoints_snapshot(&self) -> Vec<String> {
        self.endpoints
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn active_endpoint(&self) -> String {
        let list = self
            .endpoints
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let idx = self.active_idx.load(Ordering::Acquire);
        list.get(idx)
            .or_else(|| list.first())
            .cloned()
            .unwrap_or_default()
    }

    pub(super) fn http_for(&self, endpoint: &str) -> &reqwest::Client {
        if is_loopback_endpoint(endpoint) {
            &self.loopback_http
        } else {
            &self.remote_http
        }
    }

    /// Merges newly advertised valid endpoints from a verified `SignedIdentityProfile` without duplicates,
    /// skipping non-loopback plaintext HTTP entries unless `allow_insecure_http` is enabled.
    pub(super) fn merge_endpoints(&self, advertised: &[String], allow_insecure_http: bool) {
        let mut list = self
            .endpoints
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for raw in advertised {
            if let Ok(norm) = normalize_endpoint_url(raw)
                && (allow_insecure_http || is_secure_or_loopback_endpoint(&norm))
                && !list.iter().any(|existing| existing == &norm)
            {
                list.push(norm);
            }
        }
    }

    /// Promotes newly verified signed endpoints during domain migration while retaining the
    /// currently working active endpoint as a trailing fallback if it is not yet listed, returning
    /// the effective transport-policy-filtered endpoint list.
    pub(super) fn apply_verified_endpoints(
        &self,
        advertised: &[String],
        allow_insecure_http: bool,
    ) -> Vec<String> {
        let mut promoted = Vec::new();
        for raw in advertised {
            if let Ok(norm) = normalize_endpoint_url(raw)
                && (allow_insecure_http || is_secure_or_loopback_endpoint(&norm))
                && !promoted.iter().any(|existing| existing == &norm)
            {
                promoted.push(norm);
            }
        }
        let mut list = self
            .endpoints
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if promoted.is_empty() {
            return list.clone();
        }
        let current_idx = self.active_idx.load(Ordering::Acquire);
        let current_active = list.get(current_idx).cloned();
        if let Some(active) = current_active.as_ref()
            && !promoted.iter().any(|ep| ep == active)
        {
            promoted.push(active.clone());
        }
        let next_idx = current_active
            .as_deref()
            .and_then(|active| promoted.iter().position(|ep| ep == active))
            .unwrap_or(0);
        list.clone_from(&promoted);
        self.active_idx.store(next_idx, Ordering::Release);
        promoted
    }

    /// Clears the sticky verified endpoint marker so the next authenticated request re-verifies
    /// `expected_machine_id` before transmitting bearer credentials.
    pub(super) fn invalidate_verified(&self) {
        *self
            .verified_endpoint
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Ensures the active endpoint has been verified against `expected_machine_id` via an
    /// unauthenticated `GET /healthz` probe before any bearer credential is transmitted.
    ///
    /// When `expected_machine_id` is `None` or the active endpoint is already verified, returns
    /// immediately with zero network RTT. If the active endpoint fails or mismatches and multiple
    /// candidate endpoints are configured, races all endpoints via [`Self::probe_and_select`].
    pub(super) async fn ensure_verified_active(
        &self,
        expected_machine_id: Option<&MachineId>,
        probe_timeout: Duration,
    ) -> Result<String> {
        let active = self.active_endpoint();
        let Some(expected) = expected_machine_id else {
            return Ok(active);
        };
        if self
            .verified_endpoint
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_deref()
            == Some(active.as_str())
        {
            return Ok(active);
        }

        let http = self.http_for(&active).clone();
        let probe = tokio::time::timeout(
            probe_timeout,
            probe_single_endpoint(&http, &active, Some(expected)),
        )
        .await;
        match probe {
            Ok(Ok(())) => {
                *self
                    .verified_endpoint
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(active.clone());
                Ok(active)
            }
            Ok(Err(err)) => {
                if self.len() > 1 {
                    self.probe_and_select(Some(expected), probe_timeout).await
                } else {
                    Err(err)
                }
            }
            Err(_) => {
                if self.len() > 1 {
                    self.probe_and_select(Some(expected), probe_timeout).await
                } else {
                    Err(GatewayError::Timeout(format!(
                        "endpoint identity verification probe timed out for '{active}'"
                    )))
                }
            }
        }
    }

    /// Races lightweight `GET /healthz` probes across all candidate endpoints in parallel,
    /// electing the fastest healthy match (optionally pinned to `expected_machine_id`).
    pub(super) async fn probe_and_select(
        &self,
        expected_machine_id: Option<&MachineId>,
        probe_timeout: Duration,
    ) -> Result<String> {
        let candidates = self.endpoints_snapshot();
        if candidates.is_empty() {
            return Err(GatewayError::InvalidArgument(
                "endpoint pool has no configured endpoints".to_owned(),
            ));
        }

        let mut set = JoinSet::new();
        for ep in &candidates {
            let http = self.http_for(ep).clone();
            let ep_url = ep.clone();
            let expected = expected_machine_id.cloned();
            set.spawn(async move {
                let res = tokio::time::timeout(
                    probe_timeout,
                    probe_single_endpoint(&http, &ep_url, expected.as_ref()),
                )
                .await;
                match res {
                    Ok(Ok(())) => Ok(ep_url),
                    Ok(Err(err)) => Err(err),
                    Err(_) => Err(GatewayError::Timeout(format!(
                        "endpoint health probe timed out for '{ep_url}'"
                    ))),
                }
            });
        }

        let mut mismatch: Option<GatewayError> = None;
        let mut last_err: Option<GatewayError> = None;
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(Ok(ep_url)) => {
                    // Re-resolve the winning endpoint's index against the live list in case a
                    // concurrent `apply_verified_endpoints` reordered endpoints mid-probe.
                    let live_idx = {
                        let list = self
                            .endpoints
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        list.iter().position(|ep| ep == &ep_url)
                    };
                    if let Some(idx) = live_idx {
                        let prev = self.active_idx.swap(idx, Ordering::AcqRel);
                        if prev != idx {
                            tracing::warn!(endpoint = %ep_url, "client failed over to healthy endpoint");
                        }
                    }
                    if expected_machine_id.is_some() {
                        *self
                            .verified_endpoint
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(ep_url.clone());
                    }
                    set.abort_all();
                    return Ok(ep_url);
                }
                Ok(Err(err @ GatewayError::IdentityMismatch { .. })) => {
                    mismatch = Some(err);
                }
                Ok(Err(err)) => {
                    last_err = Some(err);
                }
                Err(join_err) => {
                    last_err = Some(GatewayError::Http {
                        status: 0,
                        message: format!("probe task failed: {join_err}"),
                    });
                }
            }
        }

        Err(mismatch.or(last_err).unwrap_or_else(|| GatewayError::Http {
            status: 0,
            message: "all configured gateway endpoints failed health probe".to_owned(),
        }))
    }
}

async fn probe_single_endpoint(
    http: &reqwest::Client,
    endpoint: &str,
    expected_machine_id: Option<&MachineId>,
) -> Result<()> {
    let url = format!("{endpoint}{PATH_HEALTHZ}");
    let resp = http
        .get(url)
        .send()
        .await
        .map_err(|e| map_reqwest_err(&e))?;
    if !resp.status().is_success() {
        return Err(GatewayError::Http {
            status: resp.status().as_u16(),
            message: format!("health probe returned HTTP {}", resp.status().as_u16()),
        });
    }
    let bytes = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
    let status: HealthStatus = serde_json::from_slice(&bytes)
        .map_err(|err| GatewayError::Codec(format!("decode /healthz failed: {err}")))?;
    if let Some(expected) = expected_machine_id {
        match status.machine_id.as_ref() {
            Some(actual) if actual == expected => {}
            Some(actual) => {
                return Err(GatewayError::IdentityMismatch {
                    expected: expected.to_string(),
                    actual: actual.to_string(),
                });
            }
            None => {
                return Err(GatewayError::IdentityVerification(
                    "endpoint did not advertise a machine_id on /healthz".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

fn normalize_allowed_list(
    raw_endpoints: &[String],
    allow_insecure_http: bool,
) -> Result<Vec<String>> {
    let mut normalized = Vec::new();
    for raw in raw_endpoints {
        let norm = normalize_endpoint_url(raw)?;
        if !normalized.iter().any(|existing| existing == &norm) {
            normalized.push(norm);
        }
    }
    if normalized.is_empty() {
        return Err(GatewayError::InvalidArgument(
            "ClientConfig.endpoints must contain at least one valid URL".to_owned(),
        ));
    }
    if allow_insecure_http {
        return Ok(normalized);
    }
    let allowed: Vec<String> = normalized
        .iter()
        .filter(|ep| is_secure_or_loopback_endpoint(ep))
        .cloned()
        .collect();
    if allowed.is_empty() {
        ensure_endpoint_transport_allowed(&normalized[0], false)?;
    }
    Ok(allowed)
}
