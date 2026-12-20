// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Discover services by versioned interface. An installed instance can use any namespace.

use proto::{ControlServiceSummary, InterfaceContract, SourceId};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionService {
    pub namespace: String,
    #[serde(default)]
    pub owner: Option<SourceId>,
    pub interface: InterfaceContract,
    pub actions: Vec<String>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerCapabilities {
    pub services: Vec<ExtensionService>,
}

impl ServerCapabilities {
    pub fn from_control_catalog(catalog: &[ControlServiceSummary]) -> Self {
        let services = catalog
            .iter()
            .filter_map(|service| {
                Some(ExtensionService {
                    namespace: service.namespace.clone(),
                    owner: service.owner.clone(),
                    interface: service.interface.clone()?,
                    actions: service
                        .actions
                        .iter()
                        .map(|action| action.name.clone())
                        .collect(),
                })
            })
            .collect();
        Self { services }
    }

    /// Return every compatible instance. The caller selects a target when several are installed.
    pub fn providers_for<'a>(
        &'a self,
        interface: &'a InterfaceContract,
        action: &'a str,
    ) -> impl Iterator<Item = &'a ExtensionService> {
        self.services.iter().filter(move |service| {
            service.interface.satisfies(interface)
                && service.actions.iter().any(|candidate| candidate == action)
        })
    }
}
