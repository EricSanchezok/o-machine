// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_ui::{env::launch_environment, host::UiService};
use sdk::{ExtensionClient, daemon::run_extension_daemon};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), String> {
    let Some(environment) = launch_environment()? else {
        println!("oms-ext-ui {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    };
    let client = environment.build_client().map_err(|err| err.to_string())?;
    let registration = UiService::registration(environment.source())?;
    let connection = ExtensionClient::connect(client.clone(), registration);
    let service = UiService::new(client, connection.sender());
    run_extension_daemon(connection, Arc::new(service)).await;
    Ok(())
}
