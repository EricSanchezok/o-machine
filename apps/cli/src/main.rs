// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin binary entrypoint for `om` (`o-machine-cli`).

use std::process::ExitCode;

use host::theme::error_badge;
use o_machine_cli::env::detect_color_mode;
use o_machine_cli::error::CliError;

#[tokio::main]
async fn main() -> ExitCode {
    match o_machine_cli::cli::run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::ExternalExit(code)) => {
            let byte = u8::try_from(code).unwrap_or(1);
            ExitCode::from(if byte == 0 { 1 } else { byte })
        }
        Err(err) => {
            eprintln!("{}", error_badge(&err.to_string(), detect_color_mode()));
            ExitCode::FAILURE
        }
    }
}
