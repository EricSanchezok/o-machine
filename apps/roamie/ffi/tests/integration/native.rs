// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Feed a disposable, in-memory machine's ticket to the generated host over a pipe.
//! This suite needs native compilers and runs explicitly on a suitable build host.

use super::{
    harness::{Loopback, TestResult},
    host::ticket_uri,
};
use gateway::{GatewayServer, ServerConfig};
use std::{
    io::Write,
    process::{Command, Stdio},
    time::Duration,
};
use zeroize::Zeroizing;

async fn run_host(language: &'static str) -> TestResult {
    let Loopback {
        listener,
        kernel,
        client,
        session,
        ..
    } = Loopback::new(None).await?;
    let gateway = GatewayServer::new(kernel, ServerConfig::default());
    let scenario = async {
        let uri = Zeroizing::new(ticket_uri(&client, &session).await?);
        let success = tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
            let mut child = Command::new("node")
                .args(["../scripts/test-ffi.mjs", language])
                .stdin(Stdio::piped())
                .spawn()?;
            let mut pipe = child
                .stdin
                .take()
                .ok_or_else(|| std::io::Error::other("missing host input"))?;
            let written = pipe.write_all(uri.as_bytes());
            drop(pipe);
            let status = child.wait()?;
            written?;
            Ok(status.success())
        })
        .await??;
        if !success {
            return Err("native host failed".into());
        }
        TestResult::Ok(())
    };
    tokio::select! {
        result = gateway.serve_listener(listener) => {result?; Err("gateway stopped".into())}
        result = tokio::time::timeout(Duration::from_secs(180),scenario) => result?,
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
