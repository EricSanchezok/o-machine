// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Resolve versioned Control services by actual instance. Only a supervised owner may
//! receive managed config edits. Discovery alone is enough to use a service read-only.

use crate::contract::extension::{ExtensionService, ServerCapabilities};
use proto::{ControlListScope, ExtensionId, InterfaceContract};
use sdk::OMachineClient;

use super::{RuntimeError, RuntimeResult};

/// Verified identity and connection epoch of a single connected, supervised package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SupervisedProvider {
    pub owner: ExtensionId,
    pub epoch: u64,
}

pub(super) async fn instances(
    client: &OMachineClient,
    contract: &str,
    actions: &[&str],
) -> RuntimeResult<Vec<ExtensionService>> {
    let interface =
        InterfaceContract::parse(contract).map_err(|_| RuntimeError::InvalidConfiguration)?;
    let catalog = ServerCapabilities::from_control_catalog(&client.runtime().controls().await?);
    Ok(catalog
        .services
        .into_iter()
        .filter(|service| {
            service.interface.satisfies(&interface)
                && actions
                    .iter()
                    .all(|action| service.actions.iter().any(|actual| actual == action))
                && proto::permissions::is_valid_control_namespace(&service.namespace)
        })
        .collect())
}

pub(super) async fn supervised_owner(
    client: &OMachineClient,
    service: &ExtensionService,
) -> RuntimeResult<Option<ExtensionId>> {
    let Some(owner) = service
        .owner
        .as_ref()
        .and_then(proto::SourceId::extension_id)
    else {
        return Ok(None);
    };
    let installed = client.extensions().list().await?;
    Ok(installed
        .into_iter()
        .find(|extension| {
            extension.connected && extension.id == owner && extension.package.is_some()
        })
        .map(|extension| extension.id))
}

/// Find the unique connected, supervised extension matching `package` and `interface`
/// whose own control namespace matches its mount ID.
pub(super) async fn connected_supervised_package(
    client: &OMachineClient,
    package: &str,
    interface: &str,
) -> RuntimeResult<SupervisedProvider> {
    let entries = client
        .extensions()
        .list_filtered(Some(interface), Some(true))
        .await?;
    let mut matches = entries.into_iter().filter(|entry| {
        entry.connected
            && entry.is_supervised()
            && entry.package.as_ref().map(proto::PackageId::as_str) == Some(package)
            && entry
                .control_namespaces
                .iter()
                .any(|ns| ns == entry.id.as_str())
    });
    let entry = matches.next().ok_or(RuntimeError::Refused)?;
    if matches.next().is_some() {
        return Err(RuntimeError::Refused);
    }
    Ok(SupervisedProvider {
        owner: entry.id,
        epoch: entry.epoch.ok_or(RuntimeError::Refused)?,
    })
}

/// Verify that the unique connected, supervised package also exposes a matching
/// Control service namespace implementing every required action.
pub(super) async fn discover_supervised_provider(
    client: &OMachineClient,
    package: &str,
    interface: &str,
    actions: &[&str],
) -> RuntimeResult<SupervisedProvider> {
    let provider = connected_supervised_package(client, package, interface).await?;
    let namespace = provider.owner.as_str();
    let services = client
        .runtime()
        .controls_filtered(ControlListScope::Extensions, Some(namespace))
        .await?;
    let contract =
        InterfaceContract::parse(interface).map_err(|_| RuntimeError::InvalidConfiguration)?;
    let owner_source = provider.owner.source_id();
    if !services.iter().any(|service| {
        service.namespace == namespace
            && service.owner.as_ref() == Some(&owner_source)
            && service
                .interface
                .as_ref()
                .is_some_and(|actual| actual.satisfies(&contract))
            && actions
                .iter()
                .all(|name| service.actions.iter().any(|action| action.name == *name))
    }) {
        return Err(RuntimeError::Refused);
    }
    Ok(provider)
}

/// Classify a structured Control RPC error payload into a mobile runtime error.
pub(super) fn control_error(payload: &proto::Value) -> RuntimeError {
    match payload["code"].as_str() {
        Some("unauthorized" | "forbidden") => RuntimeError::PermissionDenied,
        Some("control_timeout" | "capability_timeout") => RuntimeError::TimedOut,
        _ if payload["retryable"] == true => RuntimeError::Interrupted,
        _ => RuntimeError::Refused,
    }
}
