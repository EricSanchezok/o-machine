// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Resolves an active [`ConnectionTarget`] (`OMachineClient`, authoritative [`SourceId`], and
//! optional machine profile identity) from either stateless ad-hoc overrides
//! (`--endpoint` / `--token`) or the local [`MachineStore`] (`--machine` > `OMACHINE_MACHINE` >
//! `active_machine`).

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use proto::{MachineId, SourceId};
use sdk::{ClientConfig, GatewayError, OMachineClient, is_secure_or_loopback_endpoint};
use zeroize::Zeroizing;

use crate::env::{OMACHINE_SOURCE_ID, process_var, resolve_iroh_relay};
use crate::error::{CliError, Result};
use crate::layout::ClientLayout;
use crate::store::MachineStore;

const DEFAULT_ADHOC_SOURCE_ID: &str = "cli";

/// Global connection selection options parsed by top-level CLI flags and env vars.
///
/// Implements custom [`fmt::Debug`] so bearer tokens are never leaked in logs or diagnostics.
#[derive(Clone)]
pub struct TargetOptions {
    /// Local client home directory (`--cli-dir` / `OMACHINE_CLI_DIR`, default `~/.o-machine`).
    pub cli_dir: PathBuf,
    /// Optional explicit paired machine alias (`--machine` / `OMACHINE_MACHINE`).
    pub machine: Option<String>,
    /// Optional stateless ad-hoc server HTTP(S) endpoint (`--endpoint` / `OMACHINE_ENDPOINT`).
    pub endpoint: Option<String>,
    /// Optional stateless ad-hoc bearer token (`--token` / `OMACHINE_TOKEN`).
    pub token: Option<String>,
    /// Explicitly permits transmitting bearer tokens over non-loopback plaintext `http://`/`ws://`.
    pub allow_insecure_http: bool,
}

impl fmt::Debug for TargetOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TargetOptions")
            .field("cli_dir", &self.cli_dir)
            .field("machine", &self.machine)
            .field("endpoint", &self.endpoint)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("allow_insecure_http", &self.allow_insecure_http)
            .finish()
    }
}

/// Resolved raw endpoints + bearer credentials injected into external `om-<name>` companion CLIs.
///
/// Implements custom [`fmt::Debug`] so bearer tokens are never printed in logs or diagnostics.
pub struct ResolvedCredentials {
    /// Ordered candidate server HTTP(S) base URLs used for multi-endpoint failover.
    pub endpoints: Vec<String>,
    /// Active bearer token (zeroized on drop).
    pub token: Zeroizing<String>,
    /// Optional cryptographically pinned [`MachineId`] from `machines.toml`.
    pub machine_id: Option<MachineId>,
    /// Optional local paired machine alias from `machines.toml`.
    pub machine_name: Option<String>,
    /// Effective insecure plaintext HTTP opt-in inherited by companion `om-<name>` CLIs.
    pub allow_insecure_http: bool,
}

impl fmt::Debug for ResolvedCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedCredentials")
            .field("endpoints", &self.endpoints)
            .field("token", &"[REDACTED]")
            .field("machine_id", &self.machine_id)
            .field("machine_name", &self.machine_name)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .finish()
    }
}

/// Ready-to-use authenticated connection target for Data and Control Plane commands.
#[derive(Debug, Clone)]
pub struct ConnectionTarget {
    /// Authenticated, endpoint-failover-capable [`OMachineClient`].
    pub client: OMachineClient,
    /// Authoritative [`SourceId`] bound to the active bearer token.
    pub source_id: SourceId,
    /// Human-readable server target label (paired profile alias/display name or active endpoint URL).
    pub machine_label: String,
    /// Local profile alias when resolved from [`MachineStore`] (`None` in stateless ad-hoc mode).
    pub machine_name: Option<String>,
    /// Cryptographically pinned [`MachineId`] when loaded from [`MachineStore`].
    pub machine_id: Option<MachineId>,
    /// Server-assigned token identifier recorded for the loaded profile (`None` in ad-hoc mode).
    pub token_id: Option<String>,
}

impl ConnectionTarget {
    /// Resolves raw endpoint and bearer token credentials for delegating to an external `om-<name>` CLI.
    pub fn resolve_credentials(opts: &TargetOptions) -> Result<ResolvedCredentials> {
        let endpoint = normalize_opt(opts.endpoint.as_deref());
        let token = normalize_opt(opts.token.as_deref());

        match (endpoint, token) {
            (Some(ep), Some(tok)) => {
                let endpoints =
                    filter_credentials_endpoints(split_endpoints(ep)?, opts.allow_insecure_http)?;
                Ok(ResolvedCredentials {
                    endpoints,
                    token: Zeroizing::new(tok.to_owned()),
                    machine_id: None,
                    machine_name: None,
                    allow_insecure_http: opts.allow_insecure_http,
                })
            }
            (Some(_), None) => Err(CliError::InvalidArgument(
                "--endpoint / OMACHINE_ENDPOINT also requires --token / OMACHINE_TOKEN".to_owned(),
            )),
            (None, Some(_)) => Err(CliError::InvalidArgument(
                "--token / OMACHINE_TOKEN also requires --endpoint / OMACHINE_ENDPOINT".to_owned(),
            )),
            (None, None) => {
                let store = MachineStore::from_layout(&ClientLayout::new(&opts.cli_dir));
                let loaded = store.load_machine(normalize_opt(opts.machine.as_deref()))?;
                if loaded.profile.endpoints.is_empty() {
                    return Err(CliError::Config(format!(
                        "paired machine profile '{}' has no endpoints",
                        loaded.name
                    )));
                }
                let allow_insecure = opts.allow_insecure_http || loaded.profile.allow_insecure_http;
                let endpoints =
                    filter_credentials_endpoints(loaded.profile.endpoints, allow_insecure)?;
                Ok(ResolvedCredentials {
                    endpoints,
                    token: Zeroizing::new(loaded.token.as_str().to_owned()),
                    machine_id: Some(loaded.profile.machine_id),
                    machine_name: Some(loaded.name),
                    allow_insecure_http: allow_insecure,
                })
            }
        }
    }

    /// Resolves a [`ConnectionTarget`] from global [`TargetOptions`].
    ///
    /// Precedence:
    /// 1. Stateless ad-hoc mode when either `--endpoint` or `--token` is provided (requires both).
    /// 2. Paired profile from [`MachineStore`] (`--machine` > `OMACHINE_MACHINE` > `active_machine`).
    pub fn resolve(opts: &TargetOptions) -> Result<Self> {
        let endpoint = normalize_opt(opts.endpoint.as_deref());
        let token = normalize_opt(opts.token.as_deref());
        let (iroh_relay_mode, iroh_relay_urls) = resolve_iroh_relay()?;

        match (endpoint, token) {
            (Some(ep), Some(tok)) => {
                let raw_source = process_var(OMACHINE_SOURCE_ID)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| DEFAULT_ADHOC_SOURCE_ID.to_owned());
                let source_id = SourceId::new(raw_source)?;
                let endpoints = split_endpoints(ep)?;
                let mut cfg = ClientConfig::with_endpoints(endpoints, tok);
                cfg.allow_insecure_http = opts.allow_insecure_http;
                cfg.iroh_relay_mode = iroh_relay_mode;
                cfg.iroh_relay_urls = iroh_relay_urls;
                let client = OMachineClient::new(cfg)?;
                let machine_label = client.active_endpoint();
                Ok(Self {
                    client,
                    source_id,
                    machine_label,
                    machine_name: None,
                    machine_id: None,
                    token_id: None,
                })
            }
            (Some(_), None) => Err(CliError::InvalidArgument(
                "--endpoint / OMACHINE_ENDPOINT also requires --token / OMACHINE_TOKEN".to_owned(),
            )),
            (None, Some(_)) => Err(CliError::InvalidArgument(
                "--token / OMACHINE_TOKEN also requires --endpoint / OMACHINE_ENDPOINT".to_owned(),
            )),
            (None, None) => {
                let store = MachineStore::from_layout(&ClientLayout::new(&opts.cli_dir));
                let loaded = store.load_machine(normalize_opt(opts.machine.as_deref()))?;
                let mut cfg = ClientConfig::with_endpoints(
                    loaded.profile.endpoints.clone(),
                    loaded.token.as_str(),
                );
                cfg.expected_machine_id = Some(loaded.profile.machine_id.clone());
                cfg.allow_insecure_http =
                    opts.allow_insecure_http || loaded.profile.allow_insecure_http;
                cfg.known_profile_version = loaded.profile.profile_version;
                cfg.iroh_relay_mode = iroh_relay_mode;
                cfg.iroh_relay_urls = iroh_relay_urls;
                let hook_store = store.clone();
                let hook_alias = loaded.name.clone();
                cfg.on_identity_updated = Some(Arc::new(move |signed, effective_endpoints| {
                    let _ = hook_store.refresh_identity_metadata(
                        &hook_alias,
                        signed.profile.display_name.clone(),
                        signed.profile.handle.clone(),
                        effective_endpoints,
                        Some(signed.profile.version),
                    );
                }));
                let client = OMachineClient::new(cfg)?;
                let machine_label = loaded.profile.display_name.as_deref().map_or_else(
                    || loaded.name.clone(),
                    |dn| format!("{} ({dn})", loaded.name),
                );
                Ok(Self {
                    client,
                    source_id: loaded.profile.source_id,
                    machine_label,
                    machine_name: Some(loaded.name),
                    machine_id: Some(loaded.profile.machine_id),
                    token_id: Some(loaded.profile.token_id),
                })
            }
        }
    }

    /// Returns the local [`MachineStore`] for `opts.cli_dir`.
    #[must_use]
    pub fn store_for(opts: &TargetOptions) -> MachineStore {
        MachineStore::from_layout(&ClientLayout::new(&opts.cli_dir))
    }
}

fn normalize_opt(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn filter_credentials_endpoints(
    endpoints: Vec<String>,
    allow_insecure_http: bool,
) -> Result<Vec<String>> {
    if allow_insecure_http {
        return Ok(endpoints);
    }
    let sample = endpoints
        .first()
        .cloned()
        .unwrap_or_else(|| "<empty>".to_owned());
    let allowed: Vec<String> = endpoints
        .into_iter()
        .filter(|ep| is_secure_or_loopback_endpoint(ep))
        .collect();
    if allowed.is_empty() {
        return Err(CliError::Gateway(GatewayError::InsecureEndpoint(format!(
            "refusing to pass credentials to companion CLI over non-loopback plaintext endpoint '{sample}'; \
             use HTTPS/WSS/iroh:// or pass --allow-insecure-http"
        ))));
    }
    Ok(allowed)
}

fn split_endpoints(raw: &str) -> Result<Vec<String>> {
    let list: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if list.is_empty() {
        return Err(CliError::InvalidArgument(
            "--endpoint / OMACHINE_ENDPOINT must contain at least one URL".to_owned(),
        ));
    }
    Ok(list)
}
