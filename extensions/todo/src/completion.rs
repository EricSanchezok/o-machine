// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A narrow, two-step completion flow for companion clients. The instance,
//! goal and title come from the live checklist, never from a rendered label.

use crate::client::call_typed;
use crate::contract::{
    CONTROL_GET, CONTROL_UPDATE, TodoGetRequest, TodoGetResponse, TodoItemPatch, TodoItemStatus,
    TodoUpdateRequest, TodoUpdateResponse,
};
use proto::{BotId, InterfaceContract, SourceId};
use sdk::{GatewayError, OMachineClient};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CompletionTarget {
    bot: BotId,
    item: u32,
    // Preserve the full unsigned revision across JavaScript and mobile bridges.
    revision: String,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CompletionReview {
    target: CompletionTarget,
    namespace: String,
    owner: SourceId,
    title: String,
    goal: Option<String>,
}

fn invalid_completion_target() -> GatewayError {
    GatewayError::InvalidArgument("Reopen the current checklist to review this task.".to_owned())
}

impl CompletionTarget {
    /// No selector is guessed when there is more than one compatible provider.
    pub async fn review(self, client: &OMachineClient) -> sdk::Result<CompletionReview> {
        let interface =
            InterfaceContract::parse("todo@1.0").map_err(|_| invalid_completion_target())?;
        let mut services = client
            .runtime()
            .controls()
            .await?
            .into_iter()
            .filter(|service| {
                service
                    .interface
                    .as_ref()
                    .is_some_and(|i| i.satisfies(&interface))
                    && service.owner.is_some()
                    && proto::permissions::is_valid_control_namespace(&service.namespace)
                    && [CONTROL_GET, CONTROL_UPDATE]
                        .iter()
                        .all(|name| service.actions.iter().any(|a| a.name == *name))
            });
        let service = services.next().ok_or_else(invalid_completion_target)?;
        if services.next().is_some() {
            return Err(invalid_completion_target());
        }
        let request = TodoGetRequest {
            bot_id: self.bot.clone(),
            include_last_archive: false,
        };
        let response: TodoGetResponse =
            call_typed(client, &service.namespace, CONTROL_GET, &request).await?;
        let list = response
            .list
            .filter(|list| list.bot_id == self.bot && list.revision.to_string() == self.revision)
            .ok_or_else(invalid_completion_target)?;
        let item = list
            .items
            .into_iter()
            .find(|i| i.id == self.item && !i.status.is_terminal())
            .ok_or_else(invalid_completion_target)?;
        Ok(CompletionReview {
            target: self,
            namespace: service.namespace,
            owner: service.owner.ok_or_else(invalid_completion_target)?,
            title: item.title,
            goal: list.goal,
        })
    }
}

impl CompletionReview {
    /// Call only on a fresh confirmation in trusted chrome. Re-resolve the live
    /// owner and exact display details, then change only the reviewed status.
    pub async fn confirm(self, client: &OMachineClient) -> sdk::Result<()> {
        if self.target.clone().review(client).await? != self {
            return Err(invalid_completion_target());
        }
        let revision: u64 = self
            .target
            .revision
            .parse()
            .map_err(|_| invalid_completion_target())?;
        let request = TodoUpdateRequest {
            bot_id: self.target.bot,
            expected_revision: Some(revision),
            goal: None,
            add: Vec::new(),
            updates: vec![TodoItemPatch {
                id: self.target.item,
                status: Some(TodoItemStatus::Done),
                title: None,
                note: None,
                refs: None,
            }],
        };
        let response: TodoUpdateResponse =
            call_typed(client, &self.namespace, CONTROL_UPDATE, &request).await?;
        let list = response.list;
        if list.bot_id != request.bot_id
            || list.revision <= revision
            || !list.items.iter().any(|i| {
                i.id == self.target.item
                    && i.title == self.title
                    && i.status == TodoItemStatus::Done
            })
        {
            return Err(GatewayError::OutcomeUnknown(
                "Check the task before trying again.".to_owned(),
            ));
        }
        Ok(())
    }
}
