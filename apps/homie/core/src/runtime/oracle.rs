// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 10 (`oracle`) runtime operations forwarding cleanly to `OMachineClient::oracle()`
//! for live provider configuration, failover routes, `models.dev` catalog lookup, and probing.

use std::collections::BTreeMap;

use proto::identity::FieldPatch;
use proto::oracle::{
    CatalogModelSummary, CatalogProviderSummary, DraftProviderProbe, OracleProbeRequest,
    ProbeReport, ProviderOrigin, ProviderPutRequest, ProviderSummary, RoutePutRequest,
    RouteSummary, RouteTarget, WireProtocol,
};

use crate::contract::{
    OracleCatalogModel, OracleCatalogProvider, OracleCatalogQueryInput, OracleCatalogSnapshot,
    OracleOrigin, OracleProbeInput, OracleProbeReport, OracleProviderItem, OracleProviderPutInput,
    OracleRouteItem, OracleRoutePutInput, OracleRouteTarget, OracleSnapshot, OracleWireProtocol,
};
use crate::error::{HomieError, Result};
use crate::runtime::HomieRuntime;

const fn to_proto_protocol(protocol: OracleWireProtocol) -> WireProtocol {
    match protocol {
        OracleWireProtocol::OpenAiChat => WireProtocol::OpenAiChat,
        OracleWireProtocol::OpenAiResponses => WireProtocol::OpenAiResponses,
        OracleWireProtocol::Anthropic => WireProtocol::Anthropic,
        OracleWireProtocol::Gemini => WireProtocol::Gemini,
    }
}

const fn from_proto_protocol(protocol: WireProtocol) -> OracleWireProtocol {
    match protocol {
        WireProtocol::OpenAiChat => OracleWireProtocol::OpenAiChat,
        WireProtocol::OpenAiResponses => OracleWireProtocol::OpenAiResponses,
        WireProtocol::Anthropic => OracleWireProtocol::Anthropic,
        WireProtocol::Gemini => OracleWireProtocol::Gemini,
    }
}

const fn from_proto_origin(origin: ProviderOrigin) -> OracleOrigin {
    match origin {
        ProviderOrigin::Env => OracleOrigin::Env,
        ProviderOrigin::Config => OracleOrigin::Config,
        ProviderOrigin::Managed => OracleOrigin::Managed,
    }
}

fn map_provider(summary: ProviderSummary) -> OracleProviderItem {
    OracleProviderItem {
        id: summary.id,
        protocol: from_proto_protocol(summary.protocol),
        base_url: summary.base_url,
        origin: from_proto_origin(summary.origin),
        overridden: summary.overridden,
        enabled: summary.enabled,
        has_api_key: summary.has_api_key,
        model_override_count: u32::try_from(summary.model_override_count).unwrap_or(u32::MAX),
        catalog_model_count: u32::try_from(summary.catalog_model_count).unwrap_or(u32::MAX),
    }
}

fn map_route(summary: RouteSummary) -> OracleRouteItem {
    OracleRouteItem {
        alias: summary.alias,
        targets: summary
            .targets
            .into_iter()
            .map(|t| OracleRouteTarget {
                provider: t.provider,
                model: t.model,
            })
            .collect(),
        origin: from_proto_origin(summary.origin),
        overridden: summary.overridden,
        enabled: summary.enabled,
    }
}

fn map_catalog_provider(summary: CatalogProviderSummary) -> OracleCatalogProvider {
    OracleCatalogProvider {
        id: summary.id,
        name: summary.name,
        protocol: from_proto_protocol(summary.protocol),
        base_url: summary.base_url,
        model_count: u32::try_from(summary.model_count).unwrap_or(u32::MAX),
        configured: summary.configured,
    }
}

fn map_catalog_model(summary: CatalogModelSummary) -> OracleCatalogModel {
    OracleCatalogModel {
        id: summary.id,
        vendor: summary.vendor,
        max_context_tokens: u64::try_from(summary.max_context_tokens).unwrap_or(u64::MAX),
        max_output_tokens: u64::try_from(summary.max_output_tokens).unwrap_or(u64::MAX),
        supports_reasoning: summary.supports_reasoning,
        supports_tool_call: summary.supports_tool_call,
        deprecated: summary.deprecated,
    }
}

fn map_probe_report(report: ProbeReport) -> OracleProbeReport {
    OracleProbeReport {
        provider: report.provider,
        model: report.model,
        ttft_ms: report.ttft_ms,
        latency_ms: report.latency_ms,
        reply_preview: report.reply_preview,
    }
}

impl HomieRuntime {
    /// Fetches all configured LLM providers and logical failover routes concurrently.
    pub async fn oracle_snapshot(&self) -> Result<OracleSnapshot> {
        let session = self.active_session()?;
        let oracle = session.client.oracle();
        let (providers_res, routes_res) = tokio::join!(oracle.providers(), oracle.routes());
        let providers = providers_res?.into_iter().map(map_provider).collect();
        let routes = routes_res?.into_iter().map(map_route).collect();
        Ok(OracleSnapshot { providers, routes })
    }

    /// Creates or hot-updates an LLM provider and encrypted vault credentials (`oracle.provider.put`).
    pub async fn oracle_put_provider(
        &self,
        input: &OracleProviderPutInput,
    ) -> Result<OracleSnapshot> {
        let session = self.active_session()?;
        let id = input.id.trim();
        if id.is_empty() {
            return Err(HomieError::InvalidArgument(
                "provider id must not be empty".to_owned(),
            ));
        }
        let base_url = input.base_url.trim();
        if base_url.is_empty() {
            return Err(HomieError::InvalidArgument(
                "provider base_url must not be empty".to_owned(),
            ));
        }

        let api_key = if input.clear_api_key {
            FieldPatch::Clear
        } else if let Some(ref key) = input.api_key {
            let trimmed = key.trim();
            if trimmed.is_empty() {
                FieldPatch::Unchanged
            } else {
                FieldPatch::Set(trimmed.to_owned())
            }
        } else {
            FieldPatch::Unchanged
        };

        let req = ProviderPutRequest {
            id: id.to_owned(),
            protocol: to_proto_protocol(input.protocol),
            base_url: base_url.to_owned(),
            api_key,
            headers: None,
            secret_headers: None,
            models: None,
            enabled: input.enabled,
        };
        let _ = session.client.oracle().put_provider(&req).await?;
        self.oracle_snapshot().await
    }

    /// Deletes a managed provider or tombstones a bootstrap provider (`oracle.provider.delete`).
    pub async fn oracle_delete_provider(&self, id: &str) -> Result<OracleSnapshot> {
        let session = self.active_session()?;
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(HomieError::InvalidArgument(
                "provider id must not be empty".to_owned(),
            ));
        }
        let _ = session.client.oracle().delete_provider(trimmed).await?;
        self.oracle_snapshot().await
    }

    /// Clears runtime overlays/tombstones for a provider (`oracle.provider.reset`).
    pub async fn oracle_reset_provider(&self, id: &str) -> Result<OracleSnapshot> {
        let session = self.active_session()?;
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(HomieError::InvalidArgument(
                "provider id must not be empty".to_owned(),
            ));
        }
        let _ = session.client.oracle().reset_provider(trimmed).await?;
        self.oracle_snapshot().await
    }

    /// Creates or updates a logical failover route alias (`oracle.route.put`).
    pub async fn oracle_put_route(&self, input: &OracleRoutePutInput) -> Result<OracleSnapshot> {
        let session = self.active_session()?;
        let alias = input.alias.trim();
        if alias.is_empty() {
            return Err(HomieError::InvalidArgument(
                "route alias must not be empty".to_owned(),
            ));
        }
        let targets: Vec<RouteTarget> = input
            .targets
            .iter()
            .filter_map(|t| {
                let provider = t.provider.trim();
                let model = t.model.trim();
                if provider.is_empty() || model.is_empty() {
                    None
                } else {
                    Some(RouteTarget::new(provider, model))
                }
            })
            .collect();
        if targets.is_empty() {
            return Err(HomieError::InvalidArgument(
                "route must contain at least one (provider, model) target".to_owned(),
            ));
        }
        let req = RoutePutRequest {
            alias: alias.to_owned(),
            targets,
        };
        let _ = session.client.oracle().put_route(&req).await?;
        self.oracle_snapshot().await
    }

    /// Deletes or tombstones a logical failover route alias (`oracle.route.delete`).
    pub async fn oracle_delete_route(&self, alias: &str) -> Result<OracleSnapshot> {
        let session = self.active_session()?;
        let trimmed = alias.trim();
        if trimmed.is_empty() {
            return Err(HomieError::InvalidArgument(
                "route alias must not be empty".to_owned(),
            ));
        }
        let _ = session.client.oracle().delete_route(trimmed).await?;
        self.oracle_snapshot().await
    }

    /// Searches known vendors and optional vendor models in the live `models.dev` catalog.
    pub async fn oracle_catalog(
        &self,
        input: &OracleCatalogQueryInput,
    ) -> Result<OracleCatalogSnapshot> {
        let session = self.active_session()?;
        let oracle = session.client.oracle();
        let query = input
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let provider_id = input
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let providers = oracle
            .catalog_providers(if provider_id.is_some() { None } else { query })
            .await?
            .into_iter()
            .map(map_catalog_provider)
            .collect();

        let models = if let Some(pid) = provider_id {
            oracle
                .catalog_models(pid, query, false)
                .await?
                .into_iter()
                .map(map_catalog_model)
                .collect()
        } else {
            Vec::new()
        };

        Ok(OracleCatalogSnapshot { providers, models })
    }

    /// Runs a live connectivity probe against a saved route/model or an unsaved draft provider.
    pub async fn oracle_probe(&self, input: &OracleProbeInput) -> Result<OracleProbeReport> {
        let session = self.active_session()?;
        let model = input.model.trim();
        if model.is_empty() {
            return Err(HomieError::InvalidArgument(
                "probe model must not be empty".to_owned(),
            ));
        }
        let draft_provider = match (input.draft_protocol, input.draft_base_url.as_deref()) {
            (Some(protocol), Some(base_url)) if !base_url.trim().is_empty() => {
                let api_key = match input.draft_api_key.as_deref().map(str::trim) {
                    Some(k) if !k.is_empty() => FieldPatch::Set(k.to_owned()),
                    _ => FieldPatch::Unchanged,
                };
                Some(DraftProviderProbe {
                    protocol: to_proto_protocol(protocol),
                    base_url: base_url.trim().to_owned(),
                    api_key,
                    reuse_secrets_from_provider: input
                        .reuse_secrets_from_provider
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                    headers: BTreeMap::new(),
                    secret_headers: BTreeMap::new(),
                })
            }
            _ => None,
        };
        let req = OracleProbeRequest {
            model: model.to_owned(),
            timeout_ms: Some(15_000),
            draft_provider,
        };
        let report = session.client.oracle().probe(&req).await?;
        Ok(map_probe_report(report))
    }
}
