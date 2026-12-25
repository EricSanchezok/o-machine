// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_location::{env::launch_environment, host};

#[tokio::main]
async fn main() -> Result<(), String> {
    let Some(environment) = launch_environment()? else {
        println!("oms-ext-location {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    };
    let client = environment.build_client().map_err(|err| err.to_string())?;
    host::run(client, environment.source()).await
}
