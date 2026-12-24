// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compose a temporary, content-addressed answer. Only an explicit message
//! can make that answer durable or deliver it to a reader.

mod catalog;
mod compose;
mod skill;
pub use compose::compose;

use async_trait::async_trait;
use proto::{CapabilityOutput, Value, event::Source, wire::ExtensionRegistration};
use sdk::{
    ExtensionCallContext, ExtensionHandler, ExtensionHandlerError, ExtensionSender, OMachineClient,
};

pub struct UiService {
    client: OMachineClient,
    sender: ExtensionSender,
}

impl UiService {
    pub fn new(client: OMachineClient, sender: ExtensionSender) -> Self {
        Self { client, sender }
    }

    pub fn registration(source: Source) -> Result<ExtensionRegistration, String> {
        Ok(ExtensionRegistration::new(source)
            .with_name("Interactive Answers")
            .with_description(env!("CARGO_PKG_DESCRIPTION"))
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_platform(proto::current_platform_target())
            .with_capability_groups(vec![catalog::capability_group()?]))
    }
}

#[async_trait]
impl ExtensionHandler for UiService {
    async fn on_registered(&self, epoch: u64, _reconnected: bool) {
        // The server owns pins for this connection. Rebuild after a reconnect
        // even if an earlier session published the same content.
        for delay_ms in [0, 250, 1000] {
            if delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
            match skill::publish(&self.client, &self.sender).await {
                Ok(()) => return,
                Err(error) => {
                    tracing::warn!(epoch, %error, "could not publish visualization guide");
                }
            }
        }
    }

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> Result<CapabilityOutput, ExtensionHandlerError> {
        match (group, name) {
            (catalog::UI_GROUP, catalog::UI_CATALOG) => {
                Ok(CapabilityOutput::text(catalog::CATALOG_TEXT))
            }
            (catalog::UI_GROUP, catalog::UI_COMPOSE) => {
                let result = ctx
                    .cancel()
                    .run_until_cancelled(compose(ctx.omachine(), args))
                    .await;
                Ok(match result {
                    Some(Ok(reference)) => CapabilityOutput::ok(vec![reference.into_part()]),
                    Some(Err(error)) => {
                        CapabilityOutput::error_text("answer_unavailable", error.to_string())
                    }
                    None => CapabilityOutput::error_text(
                        "cancelled",
                        "Composition stopped. No answer was sent.",
                    ),
                })
            }
            _ => Err(ExtensionHandlerError::not_found(
                "Unknown interactive answer tool.",
            )),
        }
    }
}
