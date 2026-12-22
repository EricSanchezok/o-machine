// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{RuntimeError, RuntimeResult, ServiceView, Target};
use crate::RoamieError;
use om_ext_memory::contract::{
    CONTROL_INSPECT, CONTROL_LIST, CONTROL_SEARCH, MemoryInspectRequest, MemoryInspectResponse,
    MemoryKind, MemoryListRequest, MemoryListResponse, MemoryRecord, MemorySearchRequest,
    MemorySearchResponse,
};
use serde::Serialize;

const INTERFACE: &str = "memory@1.0";

#[derive(Serialize)]
pub struct Entry {
    id: String,
    bank: String,
    kind: MemoryKind,
    content: String,
    tags: Vec<String>,
    ingested_at_ms: i64,
}

impl Entry {
    fn from_record(record: MemoryRecord, preview: bool) -> Self {
        let content = if preview {
            record.content.chars().take(240).collect()
        } else {
            record.content
        };
        Self {
            id: record.id,
            bank: record.bank,
            kind: record.kind,
            content,
            tags: record.tags,
            ingested_at_ms: record.ingested_at_ms,
        }
    }
}

pub(super) async fn search(target: Target<'_>, query: String) -> RuntimeResult<ServiceView> {
    if query.len() > 4096 {
        return Err(RoamieError::InvalidTransition.into());
    }
    let entries = if query.trim().is_empty() {
        let request = MemoryListRequest {
            limit: Some(24),
            ..Default::default()
        };
        let page: MemoryListResponse = target.call(INTERFACE, CONTROL_LIST, request).await?;
        page.memories
            .into_iter()
            .map(|record| Entry::from_record(record, true))
            .collect()
    } else {
        // No role impersonation or access to historical revisions from the search surface.
        let request = MemorySearchRequest {
            query,
            bank: None,
            kind: None,
            tags: Vec::new(),
            since_ms: None,
            until_ms: None,
            include_historical: false,
            limit: Some(20),
            explain: false,
            as_bot: None,
        };
        let page: MemorySearchResponse = target.call(INTERFACE, CONTROL_SEARCH, request).await?;
        page.hits
            .into_iter()
            .map(|hit| Entry::from_record(hit.memory, true))
            .collect()
    };
    Ok(ServiceView::Memories(entries))
}

pub(super) async fn read(target: Target<'_>, memory_id: String) -> RuntimeResult<ServiceView> {
    let request = MemoryInspectRequest {
        memory_id: memory_id.clone(),
    };
    let response: MemoryInspectResponse = target.call(INTERFACE, CONTROL_INSPECT, request).await?;
    if response.detail.memory.id != memory_id {
        return Err(RuntimeError::Protocol);
    }
    Ok(ServiceView::Memory(Entry::from_record(
        response.detail.memory,
        false,
    )))
}
