// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::process::ExitCode;
use std::sync::Arc;

use om_ext_push::{
    PushService,
    env::{DaemonAction, init_tracing, load_environment, parse_cli_action},
};
use sdk::{ExtensionClient, daemon::run_extension_daemon};
use tracing::{error, info};

#[tokio::main]
async fn main() -> ExitCode {
    match parse_cli_action() {
        Ok(DaemonAction::PrintVersion) => {
            println!("oms-ext-push {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Ok(DaemonAction::Run) => {}
        Err(err) => {
            eprintln!("oms-ext-push: {err}");
            return ExitCode::FAILURE;
        }
    }

    init_tracing();
    if let Err(err) = run().await {
        error!(error = %err, "oms-ext-push exited with error");
        eprintln!("oms-ext-push: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run() -> Result<(), String> {
    let environment = load_environment()?;
    let client = environment
        .build_client()
        .map_err(|err| format!("failed to connect Push to OMS: {err}"))?;
    let service = Arc::new(
        PushService::open(environment.source(), client.clone())
            .await
            .map_err(|err| format!("failed to open Push state: {}", err.message))?,
    );
    info!(
        extension_id = %environment.extension_id,
        source_id = %environment.source_id,
        "oms-ext-push initialized"
    );
    let extension = ExtensionClient::connect(client, service.registration());
    run_extension_daemon(extension, service).await;
    info!("oms-ext-push stopped cleanly");
    Ok(())
}
