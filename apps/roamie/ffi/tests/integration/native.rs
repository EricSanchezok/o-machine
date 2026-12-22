// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Generate and compile the host before minting a single-use pairing ticket.
//! Only the final, short-lived stage can read the ticket from its input pipe.

mod process;

use super::{
    harness::{Loopback, TestResult},
    host::ticket_uri,
};
use gateway::{GatewayServer, ServerConfig};
use std::{path::Path, time::Duration};
use tokio::process::Command;
use zeroize::Zeroizing;

struct NativeHost<'a> {
    language: &'a str,
    directory: &'a Path,
}

impl NativeHost<'_> {
    async fn stage(&self, name: &str, seconds: u64, input: Option<&str>) -> TestResult {
        let mut command = Command::new("node");
        command
            .args(["../scripts/test-ffi.mjs", self.language, name])
            .arg(self.directory);
        let label = format!("{} {name}", self.language);
        eprintln!("Running {label}");
        process::run(command, Duration::from_secs(seconds), input)
            .await
            .map_err(|error| format!("{label} failed ({error})").into())
    }
}

async fn run_host(language: &str) -> TestResult {
    let scratch = tempfile::tempdir()?;
    let directory = scratch.path().canonicalize()?;
    let host = NativeHost {
        language,
        directory: &directory,
    };
    host.stage("build", 600, None).await?;
    host.stage("generate", 300, None).await?;
    host.stage("compile", 180, None).await?;

    let Loopback {
        listener,
        kernel,
        client,
        session,
        ..
    } = Loopback::new(None).await?;
    let gateway = GatewayServer::new(kernel, ServerConfig::default());
    let scenario = async {
        let ticket =
            tokio::time::timeout(Duration::from_secs(10), ticket_uri(&client, &session)).await??;
        let uri = Zeroizing::new(ticket);
        host.stage("run", 30, Some(&uri)).await
    };
    tokio::select! {
        result = gateway.serve_listener(listener) => {result?; Err("gateway stopped".into())}
        result = scenario => result,
    }
}

#[tokio::test]
#[ignore = "requires Swift 6 and the macOS Security framework"]
async fn swift_binding() -> TestResult {
    run_host("swift").await
}

#[tokio::test]
#[ignore = "requires a JVM, the Kotlin compiler, coroutines and JNA on CLASSPATH"]
async fn kotlin_binding() -> TestResult {
    run_host("kotlin").await
}
