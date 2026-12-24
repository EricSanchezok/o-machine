// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compose a temporary, content-addressed answer. Only an explicit message
//! can make that answer durable or deliver it to a reader.

mod catalog;
mod compose;
pub use compose::compose;

use async_trait::async_trait;
use proto::{CapabilityOutput, Value, event::Source, wire::ExtensionRegistration};
use sdk::{ExtensionCallContext, ExtensionHandler, ExtensionHandlerError};

pub struct UiService;

impl UiService {
    pub fn registration(source: Source) -> ExtensionRegistration {
        ExtensionRegistration::new(source)
            .with_name("Interactive Answers")
            .with_description(env!("CARGO_PKG_DESCRIPTION"))
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_platform(proto::current_platform_target())
            .with_capability_groups(vec![catalog::tools()])
    }
}

#[async_trait]
impl ExtensionHandler for UiService {
    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> Result<CapabilityOutput, ExtensionHandlerError> {
        match (group, name) {
            (catalog::GROUP, catalog::CATALOG) => Ok(CapabilityOutput::text(catalog::GUIDE)),
            (catalog::GROUP, catalog::COMPOSE) => {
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
