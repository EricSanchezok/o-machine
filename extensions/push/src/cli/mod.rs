// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Non-sensitive operator diagnostics. Device-specific changes require the phone.

mod ui;
use crate::{client::PushClient, env::is_json_env_set};
use clap::{Parser, Subcommand};
use sdk::cli::ExtensionCliTarget;
pub use ui::format_status;

#[derive(Parser)]
#[command(
    name = "om-push",
    version,
    about = "Inspect mobile notification delivery on this OMS"
)]
pub struct PushCli {
    #[command(flatten)]
    target: ExtensionCliTarget,
    #[arg(long, global = true)]
    namespace: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show whether a relay is configured and count this source's registrations.
    Status,
    /// Check the configured relay without sending a notification.
    TestConfig,
}

pub async fn run(cli: PushCli) -> Result<String, &'static str> {
    let client = cli
        .target
        .build_client()
        .map_err(|_| "Select a paired machine")?;
    let namespace = cli
        .target
        .resolve_control_namespace(cli.namespace.as_deref(), "push");
    let push = PushClient::new(&client, namespace).map_err(|_| "Invalid push namespace")?;
    let json = cli.target.is_json(is_json_env_set());
    match cli.command {
        Command::Status => {
            let status = push.status().await.map_err(|_| "Push status unavailable")?;
            if json {
                serde_json::to_string(&status).map_err(|_| "Cannot format status")
            } else {
                Ok(format_status(&status))
            }
        }
        Command::TestConfig => {
            let result = client
                .control_ok(&format!("{namespace}.test_config"), serde_json::json!({}))
                .await
                .map_err(|_| "Relay test unavailable")?;
            if json {
                return Ok(result.to_string());
            }
            if result["ok"] == true {
                Ok("Relay is reachable".into())
            } else {
                Err("Check the configured relay")
            }
        }
    }
}
