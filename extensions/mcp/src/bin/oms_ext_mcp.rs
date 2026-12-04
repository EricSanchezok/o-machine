// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Standalone supervised extension runtime (`oms-ext-mcp`) launched by `oms` `ExtensionHost`.

use std::process::ExitCode;
use std::sync::Arc;

use gateway::{CancelToken, ClientConfig, ExtensionClient, OMachineClient};
use mcp::env::load_extension_runtime_env;
use mcp::{GatewayMcpHostPort, MCP_CONTROL_NAMESPACE, McpManager, McpManagerConfig};
use proto::event::Source;
use proto::wire::{EXTENSION_PROTOCOL_VERSION, ExtensionRegistration};
use tracing::{error, info};

#[tokio::main]
async fn main() -> ExitCode {
    init_tracing();
    if let Err(err) = run().await {
        error!(error = %err, "oms-ext-mcp exited with error");
        eprintln!("oms-ext-mcp: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run() -> mcp::Result<()> {
    let runtime_env = load_extension_runtime_env()?;
    let omachine = OMachineClient::new(ClientConfig::new(
        &runtime_env.endpoint,
        runtime_env.token.as_str(),
    ))
    .map_err(|err| mcp::McpError::Transport(format!("build OMachineClient failed: {err}")))?;

    let registration = ExtensionRegistration {
        protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
        source: Source::new(runtime_env.source_id.clone(), "extension"),
        capability_groups: Vec::new(),
        hooks: Vec::new(),
        observe: None,
        control_namespaces: vec![MCP_CONTROL_NAMESPACE.to_owned()],
    };
    let ext_client = ExtensionClient::connect(omachine.clone(), registration);
    let host_port = Arc::new(GatewayMcpHostPort::new(
        runtime_env.source_id.clone(),
        omachine,
        ext_client.sender(),
    ));
    let manager = Arc::new(McpManager::new(
        host_port,
        McpManagerConfig {
            workspace_dir: runtime_env.workspace_dir,
            env: runtime_env.snapshot,
        },
    ));

    let recovered = manager.recover().await?;
    info!(
        extension_id = %runtime_env.extension_id,
        source_id = %runtime_env.source_id,
        recovered_servers = recovered,
        "oms-ext-mcp initialized"
    );

    let shutdown = CancelToken::new();
    let sig_shutdown = shutdown.clone();
    tokio::spawn(async move {
        wait_os_shutdown_signal().await;
        sig_shutdown.cancel();
    });

    ext_client.run(Arc::clone(&manager), shutdown).await;
    manager.shutdown().await;
    info!("oms-ext-mcp stopped cleanly");
    Ok(())
}

fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(false)
        .with_max_level(tracing::Level::INFO)
        .try_init();
}

async fn wait_os_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = async {
                if let Some(ref mut term) = sigterm {
                    let _ = term.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
