// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin binary entrypoint for `o-machine` (`o-machine-cli`).

use std::process::ExitCode;

use host::theme::error_badge;
use o_machine_cli::env::detect_color_mode;

#[tokio::main]
async fn main() -> ExitCode {
    if let Err(err) = o_machine_cli::cli::run().await {
        eprintln!("{}", error_badge(&err.to_string(), detect_color_mode()));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
