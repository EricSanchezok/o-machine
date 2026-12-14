// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Universal extension catalog (`ext.list`, `control.list`, `signal.list`) and live
//! `Signal::Custom` ring buffer supporting `memory@1.0`, `scheduler@1.0`, `todo@1.0`,
//! `embodied@1.0`, and any future third-party extension with zero compile-time coupling.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

use proto::control::{BlobDisposition, ControlServiceSummary};
use proto::extension::{
    ExtensionConfigPatchRequest, ExtensionManagement, ExtensionRuntimeState, ExtensionSummary,
};
use proto::signal::{CustomSignal, SignalSummary};
use proto::{BlobId, ExtensionId, Value};

use crate::contract::{
    ControlActionItem, ControlServiceItem, ExtensionConfigPatchInput, ExtensionControlCallInput,
    ExtensionControlCallOutput, ExtensionHealth, ExtensionItem, ExtensionManagementKind,
    ExtensionPresignBlobInput, ExtensionPresignBlobOutput, ExtensionSignalEvent,
    ExtensionToggleInput, ExtensionsSnapshot, SignalDescriptor,
};
use crate::error::{HomieError, Result};
use crate::runtime::HomieRuntime;
use crate::runtime::chat::{DEFAULT_PRESIGN_TTL_SECS, resolve_presigned_url};
use crate::runtime::session::refresh_extensions_catalog;

/// Maximum number of recent custom extension signals retained in memory.
pub const MAX_RECENT_EXTENSION_SIGNALS: usize = 64;

/// In-memory projection of all mounted extensions, live Control Plane services, declared custom
/// signals, and recent live [`Signal::Custom`] events.
#[derive(Debug, Default)]
pub struct ExtensionState {
    extensions: Vec<ExtensionItem>,
    control_services: Vec<ControlServiceItem>,
    declared_signals: Vec<SignalDescriptor>,
    signal_contracts_by_name: BTreeMap<String, String>,
    recent_signals: VecDeque<ExtensionSignalEvent>,
}

impl ExtensionState {
    /// Clears all extension catalog entries and buffered signals (e.g. when switching machines).
    pub fn reset(&mut self) {
        self.extensions.clear();
        self.control_services.clear();
        self.declared_signals.clear();
        self.signal_contracts_by_name.clear();
        self.recent_signals.clear();
    }

    /// Returns `true` when `namespace` belongs to a mounted extension Control Plane service.
    #[must_use]
    pub fn has_control_service(&self, namespace: &str) -> bool {
        self.control_services
            .iter()
            .any(|svc| svc.namespace == namespace)
    }

    /// Replaces the live catalog from fresh `ext.list`, `control.list`, and `signal.list` calls.
    pub fn replace_catalog(
        &mut self,
        extensions: &[ExtensionSummary],
        control_services: &[ControlServiceSummary],
        signals: &[SignalSummary],
    ) {
        self.extensions = extensions.iter().map(map_extension_summary).collect();
        self.control_services = control_services.iter().map(map_control_service).collect();
        self.declared_signals = signals.iter().map(map_signal_summary).collect();

        self.signal_contracts_by_name.clear();
        for sig in &self.declared_signals {
            if let Some(ref contract) = sig.contract {
                self.signal_contracts_by_name
                    .insert(sig.name.clone(), contract.clone());
            }
        }
    }

    /// Records a live `Signal::Custom` from `WS /v1/signal`, enriching it with its declared
    /// `SignalContract` (e.g. `"signal:memory@1.0"`) when available.
    pub fn record_custom_signal(&mut self, custom: &CustomSignal) -> ExtensionSignalEvent {
        let contract = self.signal_contracts_by_name.get(&custom.name).cloned();
        let payload_json =
            serde_json::to_string(&custom.payload).unwrap_or_else(|_| "{}".to_owned());
        let event = ExtensionSignalEvent {
            id: custom.id.clone(),
            name: custom.name.clone(),
            contract,
            source_label: custom.source.label(),
            ts_ms: custom.ts_ms,
            payload_json,
        };
        if self.recent_signals.len() >= MAX_RECENT_EXTENSION_SIGNALS {
            self.recent_signals.pop_front();
        }
        self.recent_signals.push_back(event.clone());
        event
    }

    /// Returns `true` once `ext.list` or `control.list` has populated at least one entry.
    pub(crate) const fn has_catalog(&self) -> bool {
        !self.extensions.is_empty() || !self.control_services.is_empty()
    }

    /// Returns the set of extension owner `SourceId` strings (`"ext:<id>"`) declaring a
    /// `workspace@*` interface contract.
    pub(crate) fn workspace_owner_ids(&self) -> HashSet<String> {
        let mut owners = HashSet::new();
        for ext in &self.extensions {
            if ext.provides.iter().any(|p| is_workspace_interface_str(p)) {
                owners.insert(format!("ext:{}", ext.id));
            }
        }
        for svc in &self.control_services {
            if svc
                .interface
                .as_deref()
                .is_some_and(is_workspace_interface_str)
            {
                owners.insert(format!("ext:{}", svc.namespace));
            }
        }
        owners
    }

    /// Builds an immutable UI-facing [`ExtensionsSnapshot`].
    pub fn snapshot(&self) -> ExtensionsSnapshot {
        ExtensionsSnapshot {
            extensions: self.extensions.clone(),
            control_services: self.control_services.clone(),
            declared_signals: self.declared_signals.clone(),
            recent_signals: self.recent_signals.iter().cloned().collect(),
        }
    }
}

pub(crate) fn is_workspace_interface_str(raw: &str) -> bool {
    raw == "workspace" || raw.starts_with("workspace@")
}

fn map_extension_summary(summary: &ExtensionSummary) -> ExtensionItem {
    let (health, management, enabled) = match &summary.management {
        ExtensionManagement::Supervised { enabled, state, .. } => {
            let mapped = if *enabled {
                match state {
                    ExtensionRuntimeState::Running => ExtensionHealth::Running,
                    ExtensionRuntimeState::NeedsConfig => ExtensionHealth::NeedsConfig,
                    ExtensionRuntimeState::NeedsDependencies => ExtensionHealth::NeedsDependencies,
                    ExtensionRuntimeState::Starting
                    | ExtensionRuntimeState::Stopped
                    | ExtensionRuntimeState::Disabled => ExtensionHealth::Stopped,
                    ExtensionRuntimeState::Degraded | ExtensionRuntimeState::Failed => {
                        ExtensionHealth::Failed
                    }
                }
            } else {
                ExtensionHealth::Stopped
            };
            (mapped, ExtensionManagementKind::Supervised, *enabled)
        }
        ExtensionManagement::External { .. } => {
            let mapped = if summary.connected {
                ExtensionHealth::Running
            } else {
                ExtensionHealth::Stopped
            };
            (mapped, ExtensionManagementKind::External, summary.connected)
        }
    };

    let mut provides: Vec<String> = summary.provides.iter().map(ToString::to_string).collect();
    for iface in &summary.interfaces {
        let s = iface.to_string();
        if !provides.contains(&s) {
            provides.push(s);
        }
    }
    for sig in &summary.signal_contracts {
        let s = sig.to_string();
        if !provides.contains(&s) {
            provides.push(s);
        }
    }
    provides.sort();

    ExtensionItem {
        id: summary.id.as_str().to_owned(),
        package_id: summary
            .package
            .as_ref()
            .map_or_else(|| summary.id.as_str().to_owned(), ToString::to_string),
        name: summary
            .name
            .clone()
            .unwrap_or_else(|| summary.id.as_str().to_owned()),
        description: summary
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        health,
        version: summary
            .version
            .clone()
            .unwrap_or_else(|| "0.0.0".to_owned()),
        management,
        enabled,
        connected: summary.connected,
        control_namespaces: summary.control_namespaces.clone(),
        provides,
    }
}

fn map_control_service(summary: &ControlServiceSummary) -> ControlServiceItem {
    ControlServiceItem {
        namespace: summary.namespace.clone(),
        interface: summary.interface.as_ref().map(ToString::to_string),
        description: summary.description.clone().unwrap_or_default(),
        actions: summary
            .actions
            .iter()
            .map(|act| ControlActionItem {
                action: act.name.clone(),
                description: act.description.clone(),
            })
            .collect(),
    }
}

fn map_signal_summary(summary: &SignalSummary) -> SignalDescriptor {
    SignalDescriptor {
        name: summary.name.clone(),
        contract: summary.contract.as_ref().map(ToString::to_string),
        owner: summary.owner.as_ref().map(|s| s.as_str().to_owned()),
        description: summary.description.clone(),
    }
}

impl HomieRuntime {
    /// Returns the current [`ExtensionsSnapshot`].
    pub fn extension_snapshot(&self) -> ExtensionsSnapshot {
        self.shared.read_state().extensions.snapshot()
    }

    /// Forces a fresh reload of `ext.list`, `control.list(Extensions)`, and `signal.list`.
    pub async fn extension_refresh(&self) -> Result<ExtensionsSnapshot> {
        let session = self.active_session()?;
        refresh_extensions_catalog(&self.shared, &session.client, session.generation).await?;
        Ok(self.extension_snapshot())
    }

    /// Inspects an extension's full manifest, permissions, contracts, and stderr tail (`ext.get`)
    /// as serialized JSON.
    pub async fn extension_get(&self, id: &str) -> Result<String> {
        let session = self.active_session()?;
        let valid_id = parse_extension_id(id)?;
        let detail = session.client.extensions().get(valid_id.as_str()).await?;
        serde_json::to_string(&detail).map_err(|err| {
            HomieError::InvalidArgument(format!("encode extension detail failed: {err}"))
        })
    }

    /// Enables or disables a host-supervised extension (`ext.enable` / `ext.disable`) and
    /// refreshes the live catalog.
    pub async fn extension_toggle(
        &self,
        input: &ExtensionToggleInput,
    ) -> Result<ExtensionsSnapshot> {
        let session = self.active_session()?;
        let valid_id = parse_extension_id(&input.id)?;
        if input.enabled {
            let _ = session
                .client
                .extensions()
                .enable(valid_id.as_str())
                .await?;
        } else {
            let _ = session
                .client
                .extensions()
                .disable(valid_id.as_str())
                .await?;
        }
        refresh_extensions_catalog(&self.shared, &session.client, session.generation).await?;
        Ok(self.extension_snapshot())
    }

    /// Restarts an enabled host-supervised extension (`ext.reload`) and refreshes the live catalog.
    pub async fn extension_reload(&self, id: &str) -> Result<ExtensionsSnapshot> {
        let session = self.active_session()?;
        let valid_id = parse_extension_id(id)?;
        let _ = session
            .client
            .extensions()
            .reload(valid_id.as_str())
            .await?;
        refresh_extensions_catalog(&self.shared, &session.client, session.generation).await?;
        Ok(self.extension_snapshot())
    }

    /// Uninstalls a host-supervised extension (`ext.remove`) and refreshes the live catalog.
    pub async fn extension_remove(&self, id: &str) -> Result<ExtensionsSnapshot> {
        let session = self.active_session()?;
        let valid_id = parse_extension_id(id)?;
        let _ = session
            .client
            .extensions()
            .remove(valid_id.as_str())
            .await?;
        refresh_extensions_catalog(&self.shared, &session.client, session.generation).await?;
        Ok(self.extension_snapshot())
    }

    /// Fetches an extension's declarative `[config]` schema and redacted state (`ext.config.get`)
    /// as serialized JSON.
    pub async fn extension_config_get(&self, id: &str) -> Result<String> {
        let session = self.active_session()?;
        let valid_id = parse_extension_id(id)?;
        let view = session
            .client
            .extensions()
            .config_get(valid_id.as_str())
            .await?;
        serde_json::to_string(&view)
            .map_err(|err| HomieError::InvalidArgument(format!("encode config view failed: {err}")))
    }

    /// Applies an atomic delta patch to an extension's host-managed declarative config
    /// (`ext.config.patch`) and returns the serialized result JSON.
    pub async fn extension_config_patch(
        &self,
        input: &ExtensionConfigPatchInput,
    ) -> Result<String> {
        let session = self.active_session()?;
        let id = parse_extension_id(&input.id)?;
        let set_map: BTreeMap<String, Value> = if input.set_json.trim().is_empty() {
            BTreeMap::new()
        } else {
            serde_json::from_str(&input.set_json).map_err(|err| {
                HomieError::InvalidArgument(format!("invalid set_json object: {err}"))
            })?
        };
        let unset: BTreeSet<String> = input
            .unset
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();

        let req = ExtensionConfigPatchRequest {
            id,
            set: set_map,
            unset,
        };
        let result = session.client.extensions().config_patch(&req).await?;
        let _ = refresh_extensions_catalog(&self.shared, &session.client, session.generation).await;
        serde_json::to_string(&result).map_err(|err| {
            HomieError::InvalidArgument(format!("encode config patch result failed: {err}"))
        })
    }

    /// Runs an extension's connectivity probe (`ext.config.test`) and returns the serialized JSON.
    pub async fn extension_config_test(&self, id: &str) -> Result<String> {
        let session = self.active_session()?;
        let valid_id = parse_extension_id(id)?;
        let result = session
            .client
            .extensions()
            .config_test(valid_id.as_str())
            .await?;
        serde_json::to_string(&result).map_err(|err| {
            HomieError::InvalidArgument(format!("encode config test result failed: {err}"))
        })
    }

    /// Invokes any live extension Control Plane `<namespace>.<action>` RPC (e.g. `memory.search`,
    /// `scheduler.list`, `todo.list`), strictly rejecting kernel-reserved or unknown namespaces.
    pub async fn extension_control_call(
        &self,
        input: &ExtensionControlCallInput,
    ) -> Result<ExtensionControlCallOutput> {
        let session = self.active_session()?;
        let namespace = input.namespace.trim();
        let action = input.action.trim();
        if !proto::permissions::is_valid_control_namespace(namespace) {
            return Err(HomieError::InvalidArgument(format!(
                "invalid or kernel-reserved extension control namespace '{}'",
                input.namespace
            )));
        }
        if action.is_empty() {
            return Err(HomieError::InvalidArgument(
                "extension control action must not be empty".to_owned(),
            ));
        }
        if !self
            .shared
            .read_state()
            .extensions
            .has_control_service(namespace)
        {
            let _ =
                refresh_extensions_catalog(&self.shared, &session.client, session.generation).await;
            if !self
                .shared
                .read_state()
                .extensions
                .has_control_service(namespace)
            {
                return Err(HomieError::InvalidArgument(format!(
                    "unknown or unmounted extension control namespace '{namespace}'"
                )));
            }
        }
        let payload: Value = if input.payload_json.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(&input.payload_json).map_err(|err| {
                HomieError::InvalidArgument(format!("invalid payload_json: {err}"))
            })?
        };
        let op = format!("{namespace}.{action}");
        let resp = session.client.control_ok(&op, payload).await?;
        let payload_json = serde_json::to_string(&resp).map_err(|err| {
            HomieError::InvalidArgument(format!("encode control output failed: {err}"))
        })?;
        Ok(ExtensionControlCallOutput { op, payload_json })
    }

    /// Mints a short-lived inline presigned download URL for a content-addressed `BlobId`
    /// returned by an extension Control RPC (e.g. `embodied.body.sense` visual frames).
    pub async fn extension_presign_blob(
        &self,
        input: &ExtensionPresignBlobInput,
    ) -> Result<ExtensionPresignBlobOutput> {
        let session = self.active_session()?;
        let trimmed = input.blob_id.trim();
        if trimmed.is_empty()
            || !trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_' | '.'))
        {
            return Err(HomieError::InvalidArgument(format!(
                "invalid blob_id '{}'",
                input.blob_id
            )));
        }
        let blob_id = BlobId::new(trimmed).map_err(|err| {
            HomieError::InvalidArgument(format!("invalid blob_id '{}': {err}", input.blob_id))
        })?;
        let receipt = session
            .client
            .blobs()
            .presign(
                &blob_id,
                Some(DEFAULT_PRESIGN_TTL_SECS),
                BlobDisposition::Inline,
            )
            .await?;
        let presigned_url =
            resolve_presigned_url(&session.client.active_endpoint(), &receipt.url_path);
        Ok(ExtensionPresignBlobOutput {
            blob_id: blob_id.as_str().to_owned(),
            presigned_url,
            expires_at_ms: receipt.expires_at_ms,
        })
    }
}

fn parse_extension_id(raw: &str) -> Result<ExtensionId> {
    let trimmed = raw.trim();
    ExtensionId::new(trimmed)
        .map_err(|err| HomieError::InvalidArgument(format!("invalid extension_id '{raw}': {err}")))
}
