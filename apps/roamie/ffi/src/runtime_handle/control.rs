// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Optional Control projections never expose raw SDK responses or a writable channel.

use super::SessionHandle;
use crate::{
    BridgeError,
    executor::execute,
    types::{ChannelIdentity, ChatMessage},
};
use o_machine_roamie_core::runtime;
use std::sync::Arc;

#[derive(uniffi::Record)]
pub struct ExtensionService {
    pub namespace: String,
    pub interface_contract: String,
    pub actions: Vec<String>,
}

#[derive(uniffi::Record)]
pub struct ServerCapabilities {
    pub services: Vec<ExtensionService>,
}

#[derive(uniffi::Record)]
pub struct ModelChoices {
    pub model_ids: Vec<String>,
    pub route_aliases: Vec<String>,
}

#[derive(uniffi::Record)]
pub struct ContextOccupancy {
    pub usage_percent: Option<u8>,
    pub has_compacted_history: bool,
}

#[derive(uniffi::Object)]
pub struct ReadOnlyChannel {
    owner: runtime::SessionHandle,
    channel: runtime::ReadOnlyChannel,
}

#[derive(uniffi::Record)]
pub struct ChannelSummary {
    pub channel: ChannelIdentity,
    pub online: bool,
    pub last_event_id: Option<String>,
    pub last_event_at_ms: Option<i64>,
}

#[derive(uniffi::Record)]
pub struct ReadOnlyPage {
    pub channel: ChannelIdentity,
    pub messages: Vec<ChatMessage>,
    pub next_before: Option<String>,
}

#[uniffi::export]
impl ReadOnlyChannel {
    pub fn summary(&self) -> ChannelSummary {
        ChannelSummary {
            channel: self.channel.identity().into(),
            online: self.channel.online,
            last_event_id: self.channel.last_event_id.map(Into::into),
            last_event_at_ms: self.channel.last_event_at_ms,
        }
    }

    pub async fn read_only_page(
        self: Arc<Self>,
        before: Option<String>,
        limit: u32,
    ) -> Result<ReadOnlyPage, BridgeError> {
        execute(async move {
            let page = self
                .owner
                .read_only_page(
                    &self.channel,
                    before.map(TryInto::try_into).transpose()?,
                    limit as usize,
                )
                .await?;
            Ok(ReadOnlyPage {
                channel: (&page.channel).into(),
                messages: page.messages.into_iter().map(Into::into).collect(),
                next_before: page.next_before.map(Into::into),
            })
        })
        .await
    }
}

#[uniffi::export]
impl SessionHandle {
    pub async fn other_channels(&self) -> Result<Vec<Arc<ReadOnlyChannel>>, BridgeError> {
        let owner = self.session.clone();
        execute(async move {
            Ok(owner
                .other_channels()
                .await?
                .into_iter()
                .map(|channel| {
                    Arc::new(ReadOnlyChannel {
                        owner: owner.clone(),
                        channel,
                    })
                })
                .collect())
        })
        .await
    }

    pub async fn discover_services(&self) -> Result<ServerCapabilities, BridgeError> {
        let session = self.session.clone();
        execute(async move {
            let catalog = session.discover_services().await?;
            Ok(ServerCapabilities {
                services: catalog
                    .services
                    .into_iter()
                    .map(|service| ExtensionService {
                        namespace: service.namespace,
                        interface_contract: service.interface.to_string(),
                        actions: service.actions,
                    })
                    .collect(),
            })
        })
        .await
    }

    pub async fn model_choices(&self) -> Result<ModelChoices, BridgeError> {
        let session = self.session.clone();
        execute(async move {
            let choices = session.model_choices().await?;
            Ok(ModelChoices {
                model_ids: choices.model_ids,
                route_aliases: choices.route_aliases,
            })
        })
        .await
    }

    pub async fn context_occupancy(&self) -> Result<ContextOccupancy, BridgeError> {
        let session = self.session.clone();
        execute(async move {
            let usage = session.context_occupancy().await?;
            Ok(ContextOccupancy {
                usage_percent: usage.usage_percent,
                has_compacted_history: usage.has_compacted_history,
            })
        })
        .await
    }
}
