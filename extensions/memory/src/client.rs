// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `memory.*` Control Plane extension trait for [`sdk::OMachineClient`], sharing
//! exact [`crate::contract`] DTOs with [`crate::MemoryManager`].

use proto::Value;
use sdk::{GatewayError, OMachineClient};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    CONTROL_ACL_GET, CONTROL_ACL_SET, CONTROL_BANK_LIST, CONTROL_CONTACT_GRANTS_GET,
    CONTROL_CONTACT_GRANTS_SET, CONTROL_DREAM, CONTROL_ENTITY_LIST, CONTROL_EPISODE_LIST,
    CONTROL_EXPORT, CONTROL_FORGET, CONTROL_GRAPH, CONTROL_INSPECT, CONTROL_LIST, CONTROL_MODELS,
    CONTROL_REMEMBER, CONTROL_SEARCH, CONTROL_STATUS, CONTROL_TEST_CONFIG,
    ContactMemoryGrantsGetRequest, ContactMemoryGrantsResponse, ContactMemoryGrantsSetRequest,
    MEMORY_CONTROL_NAMESPACE, MemoryAclGetRequest, MemoryAclGetResponse, MemoryAclSetRequest,
    MemoryAclSetResponse, MemoryBankListResponse, MemoryConfigTestReport, MemoryDreamReport,
    MemoryDreamRequest, MemoryEntityListRequest, MemoryEntityListResponse,
    MemoryEpisodeListRequest, MemoryEpisodeListResponse, MemoryExportRequest, MemoryExportResponse,
    MemoryForgetRequest, MemoryForgetResponse, MemoryGraphRequest, MemoryGraphResponse,
    MemoryInspectRequest, MemoryInspectResponse, MemoryListRequest, MemoryListResponse,
    MemoryModelsResponse, MemoryRememberRequest, MemoryRememberResponse, MemorySearchRequest,
    MemorySearchResponse, MemoryStatusReport,
};

/// Typed `memory.*` Control Plane operations mounted on [`OMachineClient`].
#[allow(async_fn_in_trait)]
pub trait MemoryControlClient {
    /// Fetches live storage counts, cache metrics, provider readiness, and active config (`"memory.status"`).
    async fn memory_status(&self) -> sdk::Result<MemoryStatusReport>;

    /// Invokes the configuration health probe directly (`"memory.test_config"`).
    async fn memory_test_config(&self) -> sdk::Result<MemoryConfigTestReport>;

    /// Executes hybrid cognitive recall with optional per-channel `explain` diagnostics (`"memory.search"`).
    async fn memory_search(&self, req: &MemorySearchRequest) -> sdk::Result<MemorySearchResponse>;

    /// Lists stored memories matching optional filters (`"memory.list"`).
    async fn memory_list(&self, req: &MemoryListRequest) -> sdk::Result<MemoryListResponse>;

    /// Fetches full details, linked entities, graph edges, and evidence for one memory (`"memory.inspect"`).
    async fn memory_inspect(
        &self,
        req: &MemoryInspectRequest,
    ) -> sdk::Result<MemoryInspectResponse>;

    /// Writes an explicit operator memory (`"memory.remember"`).
    async fn memory_remember(
        &self,
        req: &MemoryRememberRequest,
    ) -> sdk::Result<MemoryRememberResponse>;

    /// Soft-invalidates an active memory by ID or query (`"memory.forget"`).
    async fn memory_forget(&self, req: &MemoryForgetRequest) -> sdk::Result<MemoryForgetResponse>;

    /// Reads explicit and effective bank ACL rules for a specialist Bot (`"memory.acl.get"`).
    async fn memory_acl_get(&self, req: &MemoryAclGetRequest) -> sdk::Result<MemoryAclGetResponse>;

    /// Atomically updates bank ACL grants/revocations for a specialist Bot (`"memory.acl.set"`).
    async fn memory_acl_set(&self, req: &MemoryAclSetRequest) -> sdk::Result<MemoryAclSetResponse>;

    /// Reads owner-managed exact bank grants for one Contact peer.
    async fn memory_contact_grants_get(
        &self,
        req: &ContactMemoryGrantsGetRequest,
    ) -> sdk::Result<ContactMemoryGrantsResponse>;

    /// Atomically changes owner-managed exact bank grants for one Contact peer.
    async fn memory_contact_grants_set(
        &self,
        req: &ContactMemoryGrantsSetRequest,
    ) -> sdk::Result<ContactMemoryGrantsResponse>;

    /// Lists all distinct memory banks with active and historical counts (`"memory.bank.list"`).
    async fn memory_bank_list(&self) -> sdk::Result<MemoryBankListResponse>;

    /// Triggers an immediate Cold Path sleep-time consolidation cycle (`"memory.dream"`).
    async fn memory_dream(&self, req: &MemoryDreamRequest) -> sdk::Result<MemoryDreamReport>;

    /// Lists standing compiled mental models and `StaticSlot` byte usage (`"memory.models"`).
    async fn memory_models(&self) -> sdk::Result<MemoryModelsResponse>;

    /// Exports mental models and matching memories as Markdown (`"memory.export"`).
    async fn memory_export(&self, req: &MemoryExportRequest) -> sdk::Result<MemoryExportResponse>;

    /// Queries a self-contained associative memory graph snapshot (`"memory.graph"`).
    async fn memory_graph(&self, req: &MemoryGraphRequest) -> sdk::Result<MemoryGraphResponse>;

    /// Lists canonical entities with aliases (`"memory.entity.list"`).
    async fn memory_entity_list(
        &self,
        req: &MemoryEntityListRequest,
    ) -> sdk::Result<MemoryEntityListResponse>;

    /// Lists tape-anchored L2 episodes ordered newest-first (`"memory.episode.list"`).
    async fn memory_episode_list(
        &self,
        req: &MemoryEpisodeListRequest,
    ) -> sdk::Result<MemoryEpisodeListResponse>;
}

impl MemoryControlClient for OMachineClient {
    async fn memory_status(&self) -> sdk::Result<MemoryStatusReport> {
        call_empty(self, CONTROL_STATUS).await
    }

    async fn memory_test_config(&self) -> sdk::Result<MemoryConfigTestReport> {
        call_empty(self, CONTROL_TEST_CONFIG).await
    }

    async fn memory_search(&self, req: &MemorySearchRequest) -> sdk::Result<MemorySearchResponse> {
        call_typed(self, CONTROL_SEARCH, req).await
    }

    async fn memory_list(&self, req: &MemoryListRequest) -> sdk::Result<MemoryListResponse> {
        call_typed(self, CONTROL_LIST, req).await
    }

    async fn memory_inspect(
        &self,
        req: &MemoryInspectRequest,
    ) -> sdk::Result<MemoryInspectResponse> {
        call_typed(self, CONTROL_INSPECT, req).await
    }

    async fn memory_remember(
        &self,
        req: &MemoryRememberRequest,
    ) -> sdk::Result<MemoryRememberResponse> {
        call_typed(self, CONTROL_REMEMBER, req).await
    }

    async fn memory_forget(&self, req: &MemoryForgetRequest) -> sdk::Result<MemoryForgetResponse> {
        call_typed(self, CONTROL_FORGET, req).await
    }

    async fn memory_acl_get(&self, req: &MemoryAclGetRequest) -> sdk::Result<MemoryAclGetResponse> {
        call_typed(self, CONTROL_ACL_GET, req).await
    }

    async fn memory_acl_set(&self, req: &MemoryAclSetRequest) -> sdk::Result<MemoryAclSetResponse> {
        call_typed(self, CONTROL_ACL_SET, req).await
    }

    async fn memory_contact_grants_get(
        &self,
        req: &ContactMemoryGrantsGetRequest,
    ) -> sdk::Result<ContactMemoryGrantsResponse> {
        call_typed(self, CONTROL_CONTACT_GRANTS_GET, req).await
    }

    async fn memory_contact_grants_set(
        &self,
        req: &ContactMemoryGrantsSetRequest,
    ) -> sdk::Result<ContactMemoryGrantsResponse> {
        call_typed(self, CONTROL_CONTACT_GRANTS_SET, req).await
    }

    async fn memory_bank_list(&self) -> sdk::Result<MemoryBankListResponse> {
        call_empty(self, CONTROL_BANK_LIST).await
    }

    async fn memory_dream(&self, req: &MemoryDreamRequest) -> sdk::Result<MemoryDreamReport> {
        call_typed(self, CONTROL_DREAM, req).await
    }

    async fn memory_models(&self) -> sdk::Result<MemoryModelsResponse> {
        call_empty(self, CONTROL_MODELS).await
    }

    async fn memory_export(&self, req: &MemoryExportRequest) -> sdk::Result<MemoryExportResponse> {
        call_typed(self, CONTROL_EXPORT, req).await
    }

    async fn memory_graph(&self, req: &MemoryGraphRequest) -> sdk::Result<MemoryGraphResponse> {
        call_typed(self, CONTROL_GRAPH, req).await
    }

    async fn memory_entity_list(
        &self,
        req: &MemoryEntityListRequest,
    ) -> sdk::Result<MemoryEntityListResponse> {
        call_typed(self, CONTROL_ENTITY_LIST, req).await
    }

    async fn memory_episode_list(
        &self,
        req: &MemoryEpisodeListRequest,
    ) -> sdk::Result<MemoryEpisodeListResponse> {
        call_typed(self, CONTROL_EPISODE_LIST, req).await
    }
}

async fn call_empty<Resp: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
) -> sdk::Result<Resp> {
    let op = format!("{MEMORY_CONTROL_NAMESPACE}.{action}");
    let payload = client.control_ok(&op, json!({})).await?;
    decode_value(&op, payload)
}

async fn call_typed<Req: Serialize, Resp: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
    req: &Req,
) -> sdk::Result<Resp> {
    let op = format!("{MEMORY_CONTROL_NAMESPACE}.{action}");
    let body = serde_json::to_value(req)
        .map_err(|err| GatewayError::Codec(format!("serialize '{op}' request failed: {err}")))?;
    let payload = client.control_ok(&op, body).await?;
    decode_value(&op, payload)
}

fn decode_value<T: DeserializeOwned>(op: &str, value: Value) -> sdk::Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}
