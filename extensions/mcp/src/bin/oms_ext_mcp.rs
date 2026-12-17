// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Standalone supervised extension runtime (`oms-ext-mcp`) launched by `oms` `ExtensionHost`.

use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use om_ext_mcp::env::{init_daemon_tracing, load_extension_runtime_env};
use om_ext_mcp::{GatewayMcpHostPort, McpError, McpManager, McpManagerConfig};
use proto::wire::ExtensionRegistration;
use sdk::ExtensionClient;
use sdk::daemon::run_extension_daemon;
use tracing::{error, info};

#[derive(Parser)]
#[command(
    name = "oms-ext-mcp",
    version,
    about = "O-Machine MCP 2025-11-25/2026 adapter extension daemon"
)]
struct DaemonCli {}

#[tokio::main]
async fn main() -> ExitCode {
    let _cli = DaemonCli::parse();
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

    let registration = ExtensionRegistration::new(env.runtime.source())
        .with_name("MCP Bridge")
        .with_description(env!("CARGO_PKG_DESCRIPTION"))
        .with_version(env!("CARGO_PKG_VERSION"))
        .with_platform(proto::current_platform_target())
        .with_signal_specs(McpManager::signal_specs())
        .with_control_services(McpManager::control_services());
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
            handshake_timeout_override: None,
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
