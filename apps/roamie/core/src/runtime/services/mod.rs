// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Daily operations exposed to a phone. Resolve the namespace against the live catalog
//! before every request. Only the reduced views below cross the presentation boundary.
mod embodied;
mod mcp;
mod memory;
mod scheduler;
mod todo;

use super::{RuntimeError, RuntimeResult, SessionHandle, extension::instances};
use crate::RoamieError;
use proto::BotId;
use sdk::OMachineClient;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServiceOperation {
    ListTodos {
        cursor: Option<String>,
    },
    UpdateTodo {
        bot_id: BotId,
        revision: String,
        edit: todo::Edit,
    },
    ListJobs {
        cursor: Option<String>,
    },
    SetJobPaused {
        job_id: String,
        updated_at_ms: i64,
        paused: bool,
    },
    SearchMemory {
        query: String,
    },
    ReadMemory {
        memory_id: String,
    },
    ListServers {},
    ListTools {
        server: String,
    },
    ListDevices {},
    InspectDevice {
        body_id: String,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum ServiceView {
    Todos(todo::Page),
    Jobs(scheduler::Page),
    Memories(Vec<memory::Entry>),
    Memory(memory::Entry),
    Servers(Vec<mcp::Server>),
    Tools(Vec<mcp::Tool>),
    Devices(Vec<embodied::Device>),
    Device(embodied::Device),
    Saved(()),
}

impl SessionHandle {
    pub async fn service(
        &self,
        namespace: String,
        operation: ServiceOperation,
    ) -> RuntimeResult<ServiceView> {
        self.control(|client| async move {
            let target = Target {
                client: &client,
                namespace: &namespace,
            };
            match operation {
                ServiceOperation::ListTodos { cursor } => todo::list(target, cursor).await,
                ServiceOperation::UpdateTodo {
                    bot_id,
                    revision,
                    edit,
                } => todo::update(target, bot_id, revision, edit).await,
                ServiceOperation::ListJobs { cursor } => scheduler::list(target, cursor).await,
                ServiceOperation::SetJobPaused {
                    job_id,
                    updated_at_ms,
                    paused,
                } => scheduler::set_paused(target, job_id, updated_at_ms, paused).await,
                ServiceOperation::SearchMemory { query } => memory::search(target, query).await,
                ServiceOperation::ReadMemory { memory_id } => memory::read(target, memory_id).await,
                ServiceOperation::ListServers {} => mcp::servers(target).await,
                ServiceOperation::ListTools { server } => mcp::tools(target, server).await,
                ServiceOperation::ListDevices {} => embodied::devices(target).await,
                ServiceOperation::InspectDevice { body_id } => {
                    embodied::inspect(target, body_id).await
                }
            }
        })
        .await
    }
}

struct Target<'a> {
    client: &'a OMachineClient,
    namespace: &'a str,
}

impl Target<'_> {
    async fn require(&self, contract: &str, action: &str) -> RuntimeResult<()> {
        if !instances(self.client, contract, &[action])
            .await?
            .iter()
            .any(|entry| entry.namespace == self.namespace)
        {
            return Err(RoamieError::StaleOperation.into());
        }
        Ok(())
    }

    // These extension CLI clients use their default namespace. Reuse their pure
    // contract types and bind the same operation to the explicitly chosen instance.
    async fn call<T: DeserializeOwned>(
        &self,
        contract: &str,
        action: &str,
        request: impl Serialize,
    ) -> RuntimeResult<T> {
        self.require(contract, action).await?;
        let payload = serde_json::to_value(request).map_err(|_| RuntimeError::Protocol)?;
        let operation = format!("{}.{action}", self.namespace);
        let response = self.client.control(operation, payload).await?;
        if !response.ok {
            // A Control error belongs to this service. Only transport failures
            // above can establish that the paired credential has expired.
            return Err(match response.payload["code"].as_str() {
                Some("unauthorized" | "forbidden") => RuntimeError::PermissionDenied,
                Some("control_timeout" | "capability_timeout") => RuntimeError::TimedOut,
                _ if response.payload["retryable"] == true => RuntimeError::Interrupted,
                _ => RuntimeError::Refused,
            });
        }
        serde_json::from_value(response.payload).map_err(|_| RuntimeError::Protocol)
    }
}
