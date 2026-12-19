// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Node runs a compiler or a host in the same process group. Killing only
//! the direct child would leave the compiler running in a deleted directory.

use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, Command},
    time::timeout,
};

struct StageProcess {
    child: Child,
}

impl StageProcess {
    fn spawn(mut command: Command) -> io::Result<Self> {
        #[cfg(unix)]
        command.process_group(0);
        let child = command.kill_on_drop(true).spawn()?;
        Ok(Self { child })
    }

    fn terminate(&mut self) {
        // Child::id is cleared once wait has reaped this exact child.
        let Some(id) = self.child.id() else { return };
        #[cfg(unix)]
        if let Some(group) = i32::try_from(id)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        #[cfg(windows)]
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &id.to_string(), "/T", "/F"])
            .status();
        let _ = self.child.start_kill();
    }

    async fn finish(&mut self, input: Option<&str>) -> io::Result<()> {
        if let Some(input) = input {
            let mut pipe = self
                .child
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("missing host input"))?;
            pipe.write_all(input.as_bytes()).await?;
        }
        let status = self.child.wait().await?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(status.to_string()))
        }
    }

    async fn wait(&mut self, limit: Duration, input: Option<&str>) -> io::Result<()> {
        let result = timeout(limit, self.finish(input))
            .await
            .unwrap_or_else(|_| {
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("exceeded {limit:?}"),
                ))
            });
        if result.is_err() && self.child.id().is_some() {
            self.terminate();
            self.child.wait().await?;
        }
        result
    }
}

impl Drop for StageProcess {
    fn drop(&mut self) {
        // Also handle cancellation of the enclosing gateway scenario.
        self.terminate();
    }
}

pub(super) async fn run(
    mut command: Command,
    limit: Duration,
    input: Option<&str>,
) -> io::Result<()> {
    command.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    StageProcess::spawn(command)?.wait(limit, input).await
}

#[cfg(unix)]
#[tokio::test]
async fn timeout_reaps_the_driver_and_closes_its_descendants_pipe() -> io::Result<()> {
    use tokio::io::AsyncReadExt;
    let mut command = Command::new("sh");
    command
        .args(["-c", "sleep 30 & echo ready; wait"])
        .stdout(Stdio::piped());
    let mut stage = StageProcess::spawn(command)?;
    let mut output = stage
        .child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing output"))?;
    // Both the shell and its child own stdout. EOF requires both to exit.
    let mut ready = [0; 6];
    timeout(Duration::from_secs(3), output.read_exact(&mut ready)).await??;
    assert_eq!(&ready, b"ready\n");
    let error = stage
        .wait(Duration::from_millis(50), None)
        .await
        .err()
        .ok_or_else(|| io::Error::other("stage exceeded its deadline without failing"))?;
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(stage.child.id().is_none());
    assert_eq!(
        timeout(Duration::from_secs(3), output.read(&mut ready)).await??,
        0
    );
    Ok(())
}
