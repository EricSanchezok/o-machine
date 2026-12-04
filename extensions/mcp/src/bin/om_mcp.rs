// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Standalone companion CLI binary (`om-mcp`) automatically dispatched by `om mcp ...`.

use std::process::ExitCode;

use host::theme::error_badge;
use mcp::env::detect_color_mode;

#[tokio::main]
async fn main() -> ExitCode {
    if let Err(err) = mcp::cli::run().await {
        eprintln!("{}", error_badge(&err.to_string(), detect_color_mode()));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
