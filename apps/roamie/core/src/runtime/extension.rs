// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Resolve versioned Control services by actual instance. Only a supervised owner may
//! receive managed config edits. Discovery alone is enough to use a service read-only.

use crate::contract::extension::{ExtensionService, ServerCapabilities};
use proto::{ExtensionId, InterfaceContract};
use sdk::OMachineClient;

use super::{RuntimeError, RuntimeResult};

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
