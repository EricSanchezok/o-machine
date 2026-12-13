// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Kernel-owned single-track `ext.*` Control Plane router uniting locally supervised extensions
//! (via optional [`crate::gateway::ExtensionSupervisor`]), externally provisioned tokens
//! (`TokenStore`), and live/historical `WS /v1/extension` handshake metadata.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use proto::control::{ControlActionSpec, ControlServiceSummary};
use proto::{
    Actor, ContractId, ContractVersion, EXT_CONTROL_NAMESPACE, ExtensionConfigPatchRequest,
    ExtensionConfigTestRequest, ExtensionDependencyGraph, ExtensionDependencyNode, ExtensionDetail,
    ExtensionId, ExtensionInstallRequest, ExtensionManagement, ExtensionSummary,
    ExtensionTrustAddRequest, InterfaceContract, InterfaceFilter, Value,
};
use serde::Deserialize;
use serde_json::json;

use crate::error::{KernelError, Result, StoreErrorKind};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;
use crate::gateway::control::ControlContext;
use crate::gateway::extension::ExtensionSupervisor;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdPayload {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdForcePayload {
    id: String,
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyIdPayload {
    key_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryWatermarkPayload {
    registry_url: String,
    sequence: u64,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtListFilter {
    #[serde(default)]
    interface: Option<String>,
    #[serde(default)]
    connected: Option<bool>,
}

/// Built-in declarative [`ControlServiceSummary`] advertising the unified `ext.*` surface in
/// `"status"` and `"control.list"` regardless of whether a local [`ExtensionSupervisor`] is attached.
#[must_use]
pub(crate) fn ext_control_service_summary() -> ControlServiceSummary {
    ControlServiceSummary {
        namespace: EXT_CONTROL_NAMESPACE.to_owned(),
        interface: InterfaceContract::new(EXT_CONTROL_NAMESPACE, ContractVersion::new(1, 0)).ok(),
        owner: None,
        description: Some(
            "Unified extension directory (supervised + external/remote) and host lifecycle control"
                .to_owned(),
        ),
        actions: vec![
            ControlActionSpec::new(
                "list",
                "List all supervised and external/remote extensions with live connectivity and versioned interfaces",
            ),
            ControlActionSpec::new(
                "get",
                "Inspect summary, permissions, contracts, and optional manifest/stderr of one extension",
            ),
            ControlActionSpec::new(
                "install",
                "Install or upgrade a host-supervised extension bundle from blob or HTTPS URL",
            ),
            ControlActionSpec::new(
                "remove",
                "Stop, uninstall, and wipe state/slots/secrets/config of a supervised extension",
            ),
            ControlActionSpec::new("enable", "Enable and start a supervised extension daemon"),
            ControlActionSpec::new(
                "disable",
                "Gracefully stop and disable a supervised extension daemon",
            ),
            ControlActionSpec::new(
                "reload",
                "Restart a supervised extension daemon with a fresh bearer token",
            ),
            ControlActionSpec::new(
                "rollback",
                "Restore a supervised extension's bundle, private data, and StateStore keys from .last-good/",
            ),
            ControlActionSpec::new(
                "graph",
                "Inspect the resolved inter-extension contract dependency graph, boot order, and missing contracts",
            ),
            ControlActionSpec::new(
                "lock",
                "Export the host's authoritative reproducible extensions.lock snapshot",
            ),
            ControlActionSpec::new(
                "trust.list",
                "List trusted Ed25519 publisher/registry keys and registry sequence watermarks",
            ),
            ControlActionSpec::new(
                "trust.add",
                "Add or update a trusted Ed25519 publisher or registry key",
            ),
            ControlActionSpec::new("trust.remove", "Remove a trusted Ed25519 key by key_id"),
            ControlActionSpec::new(
                "trust.watermark",
                "Monotonically advance the anti-rollback sequence watermark for a verified registry URL",
            ),
            ControlActionSpec::new(
                "config.get",
                "Inspect a supervised extension's config schema, stored values, redacted secrets, and suggestions",
            ),
            ControlActionSpec::new(
                "config.patch",
                "Atomically set or unset a supervised extension's managed configuration and secrets",
            ),
            ControlActionSpec::new(
                "config.self",
                "Read the calling extension's own resolved configuration and decrypted secrets",
            ),
            ControlActionSpec::new(
                "config.test",
                "Invoke a supervised extension's declared config.test_action connectivity probe",
            ),
        ],
    }
}

pub(super) async fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    op: &str,
    payload: Value,
    ctx: ControlContext,
) -> Result<Value> {
    let action = op.strip_prefix("ext.").unwrap_or(op);
    match action {
        "list" => handle_list(gw, payload),
        "get" => handle_get(gw, policy, payload),
        "graph" => handle_graph(gw, &payload),
        "install" => {
            let sup = require_supervisor(gw, action)?;
            let req: ExtensionInstallRequest = decode_payload(action, payload)?;
            let mut res = sup.install(req).await?;
            res.extension = gw.enrich_extension_summary(res.extension);
            to_json_value(res)
        }
        "remove" => {
            let sup = require_supervisor(gw, action)?;
            let (id, force) = parse_id_force_payload(action, payload)?;
            reject_if_external_only(gw, sup.as_ref(), &id, action)?;
            let res = sup.remove(&id, force).await?;
            gw.clear_extension_peer_state(&id).await;
            to_json_value(res)
        }
        "enable" | "disable" => {
            let sup = require_supervisor(gw, action)?;
            let (id, force) = parse_id_force_payload(action, payload)?;
            reject_if_external_only(gw, sup.as_ref(), &id, action)?;
            let ext = sup.set_enabled(&id, action == "enable", force).await?;
            Ok(json!({ "extension": gw.enrich_extension_summary(ext) }))
        }
        "reload" => {
            let sup = require_supervisor(gw, action)?;
            let id = parse_id_payload(action, payload)?;
            reject_if_external_only(gw, sup.as_ref(), &id, action)?;
            let ext = sup.reload(&id).await?;
            Ok(json!({ "extension": gw.enrich_extension_summary(ext) }))
        }
        "rollback" => {
            let sup = require_supervisor(gw, action)?;
            let (id, force) = parse_id_force_payload(action, payload)?;
            reject_if_external_only(gw, sup.as_ref(), &id, action)?;
            let mut res = sup.rollback(&id, force).await?;
            res.extension = gw.enrich_extension_summary(res.extension);
            to_json_value(res)
        }
        "lock" => {
            let sup = require_supervisor(gw, action)?;
            require_empty_object(action, &payload)?;
            to_json_value(sup.lockfile()?)
        }
        "trust.list" => {
            let sup = require_supervisor(gw, action)?;
            require_empty_object(action, &payload)?;
            to_json_value(sup.trust_list()?)
        }
        "trust.add" => {
            let sup = require_supervisor(gw, action)?;
            let req: ExtensionTrustAddRequest = decode_payload(action, payload)?;
            let key = sup.trust_add(req).await?;
            Ok(json!({ "key": key }))
        }
        "trust.remove" => {
            let sup = require_supervisor(gw, action)?;
            let req: KeyIdPayload = decode_payload(action, payload)?;
            let removed = sup.trust_remove(req.key_id.trim()).await?;
            Ok(json!({ "key_id": req.key_id.trim(), "removed": removed }))
        }
        "trust.watermark" => {
            let sup = require_supervisor(gw, action)?;
            let req: RegistryWatermarkPayload = decode_payload(action, payload)?;
            let url = req.registry_url.trim();
            let sequence = sup.trust_record_watermark(url, req.sequence).await?;
            Ok(json!({ "registry_url": url, "sequence": sequence }))
        }
        "config.get" => {
            let sup = require_supervisor(gw, action)?;
            let id = parse_id_payload(action, payload)?;
            reject_if_external_only(gw, sup.as_ref(), &id, action)?;
            to_json_value(sup.config_get(&id).await?)
        }
        "config.patch" => {
            let sup = require_supervisor(gw, action)?;
            let req: ExtensionConfigPatchRequest = decode_payload(action, payload)?;
            reject_if_external_only(gw, sup.as_ref(), &req.id, action)?;
            let mut res = sup.config_patch(req).await?;
            res.extension = gw.enrich_extension_summary(res.extension);
            to_json_value(res)
        }
        "config.self" => handle_config_self(gw, &payload, ctx).await,
        "config.test" => {
            let sup = require_supervisor(gw, action)?;
            let req: ExtensionConfigTestRequest = decode_payload(action, payload)?;
            reject_if_external_only(gw, sup.as_ref(), &req.id, action)?;
            to_json_value(sup.config_test(&req.id, ctx).await?)
        }
        other => Err(KernelError::InvalidArgument(format!(
            "unknown ext control action '{other}'"
        ))),
    }
}

fn handle_list(gw: &Gateway, payload: Value) -> Result<Value> {
    let filter: ExtListFilter = if payload.is_null() {
        ExtListFilter::default()
    } else {
        decode_payload("list", payload)?
    };
    let parsed_iface = match filter.interface.as_deref() {
        Some(raw) => Some(InterfaceFilter::parse(raw).map_err(|err| {
            KernelError::InvalidArgument(format!(
                "invalid ext.list interface filter '{raw}': {err}"
            ))
        })?),
        None => None,
    };
    let mut extensions = gw.list_all_extensions();
    if let Some(iface_filter) = &parsed_iface {
        extensions.retain(|ext| {
            ext.interfaces
                .iter()
                .any(|candidate| iface_filter.matches(candidate))
        });
    }
    if let Some(connected) = filter.connected {
        extensions.retain(|ext| ext.connected == connected);
    }
    Ok(json!({ "extensions": extensions }))
}

fn handle_get(gw: &Gateway, policy: &TokenPolicy, payload: Value) -> Result<Value> {
    let id = parse_id_payload("get", payload)?;
    let mut detail = gw
        .get_extension_detail(&id)
        .ok_or_else(|| KernelError::NotFound(format!("extension '{id}' not found")))?;
    // Prevent cross-extension leakage of local supervised daemon stderr logs.
    if policy.extension.is_some() {
        detail.stderr_tail.clear();
    }
    Ok(json!({ "extension": detail }))
}

fn handle_graph(gw: &Gateway, payload: &Value) -> Result<Value> {
    require_empty_object("graph", payload)?;
    if let Some(sup) = gw.extension_supervisor() {
        return to_json_value(sup.dependency_graph()?);
    }
    // Fallback when running kernel without a local supervisor: build view from connected external peers.
    let nodes = gw
        .list_all_extensions()
        .into_iter()
        .map(|ext| {
            let mut provides: BTreeSet<ContractId> = ext.provides.into_iter().collect();
            for iface in ext.interfaces {
                provides.insert(ContractId::Interface(iface));
            }
            for sig in ext.signal_contracts {
                provides.insert(ContractId::Signal(sig));
            }
            ExtensionDependencyNode {
                id: ext.id,
                package: ext.package,
                enabled: true,
                running: ext.connected,
                provides,
                requires: ext.requires.into_iter().collect(),
                optional: BTreeSet::new(),
            }
        })
        .collect::<Vec<_>>();
    to_json_value(ExtensionDependencyGraph::build(nodes).to_view())
}

async fn handle_config_self(gw: &Gateway, payload: &Value, ctx: ControlContext) -> Result<Value> {
    require_empty_object("config.self", payload)?;
    let Actor::Extension { id } = ctx.actor else {
        return Err(KernelError::Unauthorized(
            "ext.config.self is strictly restricted to extension tokens; operators must use ext.config.get"
                .to_owned(),
        ));
    };
    let sup = require_supervisor(gw, "config.self")?;
    to_json_value(sup.config_self(&id).await?)
}

fn require_empty_object(action: &str, payload: &Value) -> Result<()> {
    let is_empty = payload.is_null() || payload.as_object().is_some_and(serde_json::Map::is_empty);
    if !is_empty {
        return Err(KernelError::InvalidArgument(format!(
            "ext.{action} accepts an empty object '{{}}' only"
        )));
    }
    Ok(())
}

fn require_supervisor(gw: &Gateway, action: &str) -> Result<Arc<dyn ExtensionSupervisor>> {
    gw.extension_supervisor().ok_or_else(|| {
        KernelError::InvalidArgument(format!(
            "host extension supervision is not enabled on this kernel for 'ext.{action}'"
        ))
    })
}

fn reject_if_external_only(
    gw: &Gateway,
    sup: &dyn ExtensionSupervisor,
    id: &ExtensionId,
    action: &str,
) -> Result<()> {
    if !sup.is_supervised(id) && gw.has_external_extension(id) {
        return Err(KernelError::InvalidArgument(format!(
            "extension '{id}' is externally managed and does not support 'ext.{action}'"
        )));
    }
    Ok(())
}

fn parse_id_payload(action: &str, payload: Value) -> Result<ExtensionId> {
    let req: IdPayload = decode_payload(action, payload)?;
    ExtensionId::new(req.id.trim())
        .map_err(|err| KernelError::InvalidArgument(format!("invalid extension id: {err}")))
}

fn parse_id_force_payload(action: &str, payload: Value) -> Result<(ExtensionId, bool)> {
    let req: IdForcePayload = decode_payload(action, payload)?;
    let id = ExtensionId::new(req.id.trim())
        .map_err(|err| KernelError::InvalidArgument(format!("invalid extension id: {err}")))?;
    Ok((id, req.force))
}

fn decode_payload<T: serde::de::DeserializeOwned>(action: &str, payload: Value) -> Result<T> {
    serde_json::from_value(payload).map_err(|err| {
        KernelError::InvalidArgument(format!("invalid 'ext.{action}' payload: {err}"))
    })
}

fn to_json_value<T: serde::Serialize>(val: T) -> Result<Value> {
    serde_json::to_value(val).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Serialization,
            format!("serialize ext response failed: {err}"),
        )
    })
}

impl Gateway {
    /// Lists all locally supervised and external/remote extensions sorted by [`ExtensionId`].
    #[must_use]
    pub fn list_all_extensions(&self) -> Vec<ExtensionSummary> {
        let mut by_id: BTreeMap<ExtensionId, ExtensionSummary> = BTreeMap::new();
        if let Some(sup) = self.extension_supervisor() {
            for summary in sup.list_supervised() {
                let enriched = self.enrich_extension_summary(summary);
                by_id.insert(enriched.id.clone(), enriched);
            }
        }
        let now_ms = self.clock.now_ms();
        for (id, token_entry) in self.tokens.list_extension_tokens(now_ms) {
            if by_id.contains_key(&id) {
                continue;
            }
            by_id.insert(
                id.clone(),
                self.build_external_extension_summary(&id, token_entry),
            );
        }
        by_id.into_values().collect()
    }

    /// Returns detailed diagnostics for a supervised or external extension by [`ExtensionId`].
    #[must_use]
    pub fn get_extension_detail(&self, id: &ExtensionId) -> Option<ExtensionDetail> {
        if let Some(sup) = self.extension_supervisor()
            && let Some(mut detail) = sup.get_supervised(id)
        {
            detail.summary = self.enrich_extension_summary(detail.summary);
            return Some(detail);
        }
        let now_ms = self.clock.now_ms();
        let token_entry = self.tokens.list_extension_tokens(now_ms).remove(id)?;
        Some(ExtensionDetail {
            summary: self.build_external_extension_summary(id, token_entry),
            manifest: None,
            installed_at_ms: None,
            stderr_tail: Vec::new(),
        })
    }

    pub(super) fn has_external_extension(&self, id: &ExtensionId) -> bool {
        let now_ms = self.clock.now_ms();
        self.tokens.list_extension_tokens(now_ms).contains_key(id)
    }

    pub(super) fn enrich_extension_summary(
        &self,
        mut summary: ExtensionSummary,
    ) -> ExtensionSummary {
        let source_id = summary.id.source_id();
        let (epoch, peer) = self.extension_session_and_peer(&summary.id, &source_id);
        summary.epoch = epoch;
        summary.connected = epoch.is_some();
        if let Some(peer) = peer {
            if summary.name.is_none() {
                summary.name = peer.name;
            }
            if summary.description.is_none() {
                summary.description = peer.description;
            }
            if summary.version.is_none() {
                summary.version = peer.version;
            }
            if summary.api_level.is_none() {
                summary.api_level = peer.api_level;
            }
            summary.platform = peer.platform;
            summary.last_seen_at = Some(peer.last_seen_at);
            summary.control_namespaces = peer.control_namespaces;
            summary.interfaces = peer.interfaces;
            summary.signal_contracts = peer.signal_contracts;
        }
        summary
    }

    fn build_external_extension_summary(
        &self,
        id: &ExtensionId,
        token_entry: crate::gateway::auth::ExternalExtensionTokenEntry,
    ) -> ExtensionSummary {
        let source_id = id.source_id();
        let (epoch, peer) = self.extension_session_and_peer(id, &source_id);
        let (
            name,
            description,
            version,
            platform,
            api_level,
            last_seen_at,
            control_namespaces,
            interfaces,
            signal_contracts,
        ) = match peer {
            Some(p) => (
                p.name,
                p.description,
                p.version,
                p.platform,
                p.api_level,
                Some(p.last_seen_at),
                p.control_namespaces,
                p.interfaces,
                p.signal_contracts,
            ),
            None => (
                None,
                None,
                None,
                None,
                None,
                None,
                Vec::new(),
                Vec::new(),
                Vec::new(),
            ),
        };
        let mut provides: Vec<ContractId> = interfaces
            .iter()
            .cloned()
            .map(ContractId::Interface)
            .chain(signal_contracts.iter().cloned().map(ContractId::Signal))
            .collect();
        provides.sort();
        provides.dedup();
        ExtensionSummary {
            id: id.clone(),
            package: None,
            name: name.or(token_entry.label),
            description,
            version,
            platform,
            api_level,
            connected: epoch.is_some(),
            epoch,
            last_seen_at,
            control_namespaces,
            interfaces,
            signal_contracts,
            provides,
            requires: Vec::new(),
            permissions: token_entry.permissions,
            management: ExtensionManagement::External {
                persisted: token_entry.persisted,
                token_ids: token_entry.token_ids,
            },
        }
    }
}
