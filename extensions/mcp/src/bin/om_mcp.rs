// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Standalone companion CLI binary (`om-mcp`) automatically dispatched by `om mcp ...`.

use std::process::ExitCode;

use clap::Parser as _;
use om_ext_mcp::cli::{McpCli, dispatch};
use om_ext_mcp::env::{detect_color_mode, is_json_env_set};
use sdk::cli::print_cli_error;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = McpCli::parse();
    let json_mode = cli.target.is_json(is_json_env_set());
    if let Err(err) = dispatch(cli).await {
        print_cli_error(
            json_mode,
            "mcp_error",
            &err.to_string(),
            detect_color_mode(),
        );
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
