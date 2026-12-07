// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Standalone supervised extension runtime (`oms-ext-mcp`) launched by `oms` `ExtensionHost`.

use std::process::ExitCode;
use std::sync::Arc;

use om_ext_mcp::env::{init_daemon_tracing, load_extension_runtime_env};
use om_ext_mcp::{
    GatewayMcpHostPort, MCP_CONTROL_NAMESPACE, McpError, McpManager, McpManagerConfig,
};
use proto::wire::{EXTENSION_PROTOCOL_VERSION, ExtensionRegistration};
use proto::{ControlActionSpec, ControlServiceSpec};
use sdk::ExtensionClient;
use sdk::daemon::run_extension_daemon;
use tracing::{error, info};

#[tokio::main]
async fn main() -> ExitCode {
    init_daemon_tracing();
    if let Err(err) = run().await {
        error!(error = %err, "oms-ext-mcp exited with error");
        eprintln!("oms-ext-mcp: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run() -> om_ext_mcp::Result<()> {
    let env = load_extension_runtime_env()?;
    let omachine = env
        .runtime
        .build_client()
        .map_err(|err| McpError::Transport(format!("build OMachineClient failed: {err}")))?;

    let registration = ExtensionRegistration {
        protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
        source: env.runtime.source(),
        capability_groups: Vec::new(),
        skills: Vec::new(),
        hooks: Vec::new(),
        signal_filter: None,
        signal_specs: Vec::new(),
        control_services: vec![
            ControlServiceSpec::new(MCP_CONTROL_NAMESPACE)
                .with_description("MCP server lifecycle, tool-pinning, and OAuth 2.1 management")
                .with_actions(vec![
                    ControlActionSpec::new("list", "List configured MCP servers and live statuses"),
                    ControlActionSpec::new("get", "Fetch full status and spec for one MCP server"),
                    ControlActionSpec::new("put", "Create or update an MCP server configuration"),
                    ControlActionSpec::new("delete", "Remove an MCP server and its secrets"),
                    ControlActionSpec::new("set_enabled", "Enable or disable an MCP server"),
                    ControlActionSpec::new("reconnect", "Force an immediate MCP server reconnect"),
                    ControlActionSpec::new("pin_accept", "Accept updated tool schema pin digest"),
                    ControlActionSpec::new("auth.begin", "Start headless OAuth 2.1 authorization"),
                    ControlActionSpec::new(
                        "auth.complete",
                        "Complete OAuth 2.1 callback code exchange",
                    ),
                    ControlActionSpec::new(
                        "auth.revoke",
                        "Revoke stored OAuth tokens for a server",
                    ),
                ]),
        ],
    };
    let ext_client = ExtensionClient::connect(omachine.clone(), registration);
    let host_port = Arc::new(GatewayMcpHostPort::new(
        env.runtime.source_id.clone(),
        omachine,
        ext_client.sender(),
    ));
    let manager = Arc::new(McpManager::new(
        host_port,
        McpManagerConfig {
            workspace_dir: env.runtime.workspace_dir,
            env: env.snapshot,
        },
    ));

    let recovered = manager.recover().await?;
    info!(
        extension_id = %env.runtime.extension_id,
        source_id = %env.runtime.source_id,
        recovered_servers = recovered,
        "oms-ext-mcp initialized"
    );

    run_extension_daemon(ext_client, Arc::clone(&manager)).await;
    manager.shutdown().await;
    info!("oms-ext-mcp stopped cleanly");
    Ok(())
}
