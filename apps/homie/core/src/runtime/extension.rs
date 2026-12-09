// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Universal extension catalog (`ext.list`, `control.list`, `signal.list`) and live
//! `Signal::Custom` ring buffer supporting `memory@1.0`, `scheduler@1.0`, `todo@1.0`, and any
//! future third-party extension with zero compile-time coupling.

use std::collections::{BTreeMap, VecDeque};

use proto::control::ControlServiceSummary;
use proto::extension::{ExtensionManagement, ExtensionRuntimeState, ExtensionSummary};
use proto::signal::{CustomSignal, SignalSummary};

use crate::contract::{
    ControlActionItem, ControlServiceItem, ExtensionHealth, ExtensionItem, ExtensionManagementKind,
    ExtensionSignalEvent, ExtensionsSnapshot, SignalDescriptor,
};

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

    /// Resolves the live Control Plane namespace providing an `InterfaceContract` family or exact
    /// contract (e.g. `"memory@1.0"` or `"memory@1"`), decoupled from `--as <id>` mount aliases.
    pub fn resolve_contract_namespace(&self, contract_prefix: &str) -> Option<&str> {
        let needle = contract_prefix.trim();
        if needle.is_empty() {
            return None;
        }
        self.control_services.iter().find_map(|svc| {
            let iface = svc.interface.as_deref()?;
            if iface == needle || iface.starts_with(&format!("{needle}.")) {
                Some(svc.namespace.as_str())
            } else {
                None
            }
        })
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

fn map_extension_summary(summary: &ExtensionSummary) -> ExtensionItem {
    let (health, management) = match &summary.management {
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
            (mapped, ExtensionManagementKind::Supervised)
        }
        ExtensionManagement::External { .. } => {
            let mapped = if summary.connected {
                ExtensionHealth::Running
            } else {
                ExtensionHealth::Stopped
            };
            (mapped, ExtensionManagementKind::External)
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
        health,
        version: summary
            .version
            .clone()
            .unwrap_or_else(|| "0.0.0".to_owned()),
        management,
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
