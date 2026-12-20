// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_push::{PushService, env::load_environment};
use sdk::{ExtensionClient, daemon::run_extension_daemon};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), &'static str> {
    let environment = load_environment()?;
    let client = environment
        .build_client()
        .map_err(|_| "Could not connect Push to OMS")?;
    let service = Arc::new(
        PushService::open(environment.source(), client.clone())
            .await
            .map_err(|_| "Cannot open Push state")?,
    );
    let extension = ExtensionClient::connect(client, service.registration());
    run_extension_daemon(extension, service).await;
    Ok(())
}
