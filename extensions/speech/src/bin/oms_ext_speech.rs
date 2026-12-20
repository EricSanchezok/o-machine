// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Arc;

use om_ext_speech::{SpeechService, env::load_environment};
use sdk::{ExtensionClient, daemon::run_extension_daemon};

#[tokio::main]
async fn main() -> Result<(), &'static str> {
    let environment = load_environment()?;
    let service = SpeechService::new(environment.source()).map_err(|_| "Could not start Speech")?;
    let client = environment
        .build_client()
        .map_err(|_| "Could not connect Speech to OMS")?;
    let extension = ExtensionClient::connect(client, service.registration());
    run_extension_daemon(extension, Arc::new(service)).await;
    Ok(())
}
