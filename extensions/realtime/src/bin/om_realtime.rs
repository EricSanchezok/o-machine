// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin companion CLI binary (`om-realtime`) automatically dispatched by `om realtime ...`.

use std::process::ExitCode;

use clap::Parser as _;
use om_ext_realtime::cli::{RealtimeCli, dispatch};
use om_ext_realtime::env::{detect_cli_color_mode, is_json_env_set};
use sdk::cli::print_cli_error;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = RealtimeCli::parse();
    let json_mode = cli.target.is_json(is_json_env_set());
    if let Err(err) = dispatch(cli).await {
        print_cli_error(
            json_mode,
            err.code(),
            &err.to_string(),
            detect_cli_color_mode(),
        );
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
