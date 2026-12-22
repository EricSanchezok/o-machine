// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{RuntimeError, RuntimeResult, ServiceView, Target};
use om_ext_mcp::contract::{
    CONTROL_GET, CONTROL_LIST, McpServerDetail, McpServerState, McpServerSummary,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

const INTERFACE: &str = "mcp@1.0";

#[derive(Deserialize)]
struct Directory {
    servers: Vec<McpServerSummary>,
}
#[derive(Deserialize)]
struct Detail {
    server: McpServerDetail,
}

#[derive(Serialize)]
pub struct Server {
    name: String,
    enabled: bool,
    state: McpServerState,
    tools_count: usize,
    filtered_tools_count: usize,
    last_transition_ms: Option<i64>,
}
#[derive(Serialize)]
pub struct Tool {
    name: String,
    mounted: bool,
}

pub(super) async fn servers(target: Target<'_>) -> RuntimeResult<ServiceView> {
    let page: Directory = target.call(INTERFACE, CONTROL_LIST, json!({})).await?;
    Ok(ServiceView::Servers(
        page.servers
            .into_iter()
            .map(|summary| Server {
                name: summary.name,
                enabled: summary.enabled,
                state: summary.state,
                tools_count: summary.tools_count,
                filtered_tools_count: summary.filtered_tools_count,
                last_transition_ms: summary.last_transition_ms,
            })
            .collect(),
    ))
}

pub(super) async fn tools(target: Target<'_>, name: String) -> RuntimeResult<ServiceView> {
    let detail: Detail = target
        .call(INTERFACE, CONTROL_GET, json!({"name": name}))
        .await?;
    if detail.server.summary.name != name {
        return Err(RuntimeError::Protocol);
    }
    // Server targets, process arguments, authentication state and stderr stay native.
    Ok(ServiceView::Tools(
        detail
            .server
            .tools
            .into_iter()
            .map(|tool| Tool {
                name: tool.raw_name,
                mounted: tool.mounted,
            })
            .collect(),
    ))
}
