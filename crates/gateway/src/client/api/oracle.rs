// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host `oracle.*` remote LLM provider, route, catalog, and connectivity probe sub-client.

use proto::oracle::{
    CatalogModelSummary, CatalogProviderSummary, CatalogRefreshResult, OracleProbeRequest,
    ProbeReport, ProviderDeleteResult, ProviderDetail, ProviderPutRequest, ProviderPutResult,
    ProviderResetResult, ProviderSummary, RouteDeleteResult, RoutePutRequest, RoutePutResult,
    RouteResetResult, RouteSummary,
};
use serde_json::json;

use super::{decode_field, decode_value};
use crate::client::OMachineClient;
use crate::error::{GatewayError, Result};

/// Zero-cost borrowed sub-client for host `oracle.*` Control Plane RPCs.
#[derive(Debug, Clone, Copy)]
pub struct OracleApi<'a>(pub(super) &'a OMachineClient);

impl OracleApi<'_> {
    /// Lists all configured and tombstoned providers without exposing secrets (`"oracle.provider.list"`).
    pub async fn providers(&self) -> Result<Vec<ProviderSummary>> {
        let payload = self.0.control_ok("oracle.provider.list", json!({})).await?;
        decode_field("oracle.provider.list", payload, "providers")
    }

    /// Inspects non-secret provider metadata, headers, and model overrides (`"oracle.provider.get"`).
    pub async fn provider(&self, id: &str) -> Result<ProviderDetail> {
        let payload = self
            .0
            .control_ok("oracle.provider.get", json!({ "id": id }))
            .await?;
        decode_field("oracle.provider.get", payload, "provider")
    }

    /// Creates or hot-updates a provider overlay and encrypted vault credentials (`"oracle.provider.put"`).
    pub async fn put_provider(&self, req: &ProviderPutRequest) -> Result<ProviderPutResult> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize ProviderPutRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("oracle.provider.put", body).await?;
        decode_value("oracle.provider.put", payload)
    }

    /// Deletes a managed provider or tombstones a bootstrap (`env`/`config`) provider (`"oracle.provider.delete"`).
    pub async fn delete_provider(&self, id: &str) -> Result<ProviderDeleteResult> {
        let payload = self
            .0
            .control_ok("oracle.provider.delete", json!({ "id": id }))
            .await?;
        decode_value("oracle.provider.delete", payload)
    }

    /// Clears runtime overlays/tombstones for a provider, restoring its bootstrap baseline if any (`"oracle.provider.reset"`).
    pub async fn reset_provider(&self, id: &str) -> Result<ProviderResetResult> {
        let payload = self
            .0
            .control_ok("oracle.provider.reset", json!({ "id": id }))
            .await?;
        decode_value("oracle.provider.reset", payload)
    }

    /// Lists all failover route aliases and their override/enabled state (`"oracle.route.list"`).
    pub async fn routes(&self) -> Result<Vec<RouteSummary>> {
        let payload = self.0.control_ok("oracle.route.list", json!({})).await?;
        decode_field("oracle.route.list", payload, "routes")
    }

    /// Creates or hot-updates a failover route alias (`"oracle.route.put"`).
    pub async fn put_route(&self, req: &RoutePutRequest) -> Result<RoutePutResult> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize RoutePutRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("oracle.route.put", body).await?;
        decode_value("oracle.route.put", payload)
    }

    /// Deletes a managed route or tombstones a bootstrap route alias (`"oracle.route.delete"`).
    pub async fn delete_route(&self, alias: &str) -> Result<RouteDeleteResult> {
        let payload = self
            .0
            .control_ok("oracle.route.delete", json!({ "alias": alias }))
            .await?;
        decode_value("oracle.route.delete", payload)
    }

    /// Clears runtime overlays/tombstones for a route alias, restoring its config baseline if any (`"oracle.route.reset"`).
    pub async fn reset_route(&self, alias: &str) -> Result<RouteResetResult> {
        let payload = self
            .0
            .control_ok("oracle.route.reset", json!({ "alias": alias }))
            .await?;
        decode_value("oracle.route.reset", payload)
    }

    /// Searches providers known to the live `models.dev` metadata catalog (`"oracle.catalog.providers"`).
    pub async fn catalog_providers(
        &self,
        query: Option<&str>,
    ) -> Result<Vec<CatalogProviderSummary>> {
        let payload = self
            .0
            .control_ok("oracle.catalog.providers", json!({ "query": query }))
            .await?;
        decode_field("oracle.catalog.providers", payload, "providers")
    }

    /// Lists models for a provider from the live `models.dev` metadata catalog (`"oracle.catalog.models"`).
    pub async fn catalog_models(
        &self,
        provider_id: &str,
        query: Option<&str>,
        include_deprecated: bool,
    ) -> Result<Vec<CatalogModelSummary>> {
        let payload = self
            .0
            .control_ok(
                "oracle.catalog.models",
                json!({
                    "provider": provider_id,
                    "query": query,
                    "include_deprecated": include_deprecated,
                }),
            )
            .await?;
        decode_field("oracle.catalog.models", payload, "models")
    }

    /// Performs an ETag-conditional refresh of the `models.dev` catalog (`"oracle.catalog.refresh"`).
    pub async fn refresh_catalog(&self) -> Result<CatalogRefreshResult> {
        let payload = self
            .0
            .control_ok("oracle.catalog.refresh", json!({}))
            .await?;
        decode_value("oracle.catalog.refresh", payload)
    }

    /// Runs a live connectivity probe against a saved model/route or unsaved draft provider (`"oracle.probe"`).
    pub async fn probe(&self, req: &OracleProbeRequest) -> Result<ProbeReport> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize OracleProbeRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("oracle.probe", body).await?;
        decode_value("oracle.probe", payload)
    }
}
