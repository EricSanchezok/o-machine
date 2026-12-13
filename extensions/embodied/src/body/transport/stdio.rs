// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `StdioTransport`: managed local NDJSON subprocess transport (`process-wrap` `ProcessGroup` /
//! `JobObject` + `KillOnDrop`) speaking `om-body/0-beta` over stdin/stdout lines.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use process_wrap::tokio::{CommandWrap, KillOnDrop};
use sdk::CancelToken;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use crate::body::transport::ws_server::dispatch_inbound_envelope;
use crate::body::transport::{
    BodyConnectionHandle, BodyTransportEvent, negotiate_handshake, next_connection_id,
};
use crate::config::EmbodiedRuntimeConfig;
use crate::contract::{BodyInboundEnvelope, BodyOutboundEnvelope};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const OUTBOUND_QUEUE_CAP: usize = 128;

/// Supervised local `stdio` Body process specification (redacted `Debug` for `secret_env`).
#[derive(Clone)]
pub(crate) struct StdioLaunchSpec {
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
    pub(crate) cwd: Option<String>,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) secret_env: BTreeMap<String, Zeroizing<String>>,
}

impl std::fmt::Debug for StdioLaunchSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let secret_keys: Vec<&str> = self.secret_env.keys().map(String::as_str).collect();
        f.debug_struct("StdioLaunchSpec")
            .field("command", &self.command)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("secret_env_keys", &secret_keys)
            .finish()
    }
}

/// Supervised local `stdio` Body transport handle.
pub(crate) struct StdioTransport {
    cancel: CancelToken,
    task: Option<JoinHandle<()>>,
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl std::fmt::Debug for StdioTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdioTransport").finish_non_exhaustive()
    }
}

impl StdioTransport {
    /// Spawns a supervised child process communicating over NDJSON `stdin` / `stdout`.
    #[must_use]
    pub(crate) fn spawn(
        body_id: String,
        spec: StdioLaunchSpec,
        runtime_config: Arc<RwLock<EmbodiedRuntimeConfig>>,
        event_tx: mpsc::Sender<BodyTransportEvent>,
        parent_cancel: &CancelToken,
    ) -> Self {
        let cancel = parent_cancel.child();
        let loop_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            let mut backoff_ms = 250_u64;
            while !loop_cancel.is_cancelled() {
                match run_child(&body_id, &spec, &runtime_config, &event_tx, &loop_cancel).await {
                    Ok(()) => break,
                    Err(reason) => {
                        debug!(body_id = %body_id, command = %spec.command, reason = %reason, "StdioTransport child exited");
                    }
                }
                if loop_cancel.is_cancelled() {
                    break;
                }
                let _ = loop_cancel
                    .run_until_cancelled(tokio::time::sleep(Duration::from_millis(backoff_ms)))
                    .await;
                backoff_ms = (backoff_ms.saturating_mul(2)).min(5_000);
            }
        });
        Self {
            cancel,
            task: Some(task),
        }
    }

    /// Terminates the supervised child process group cleanly.
    pub(crate) async fn shutdown(mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn run_child(
    body_id: &str,
    spec: &StdioLaunchSpec,
    runtime_config: &Arc<RwLock<EmbodiedRuntimeConfig>>,
    event_tx: &mpsc::Sender<BodyTransportEvent>,
    cancel: &CancelToken,
) -> std::result::Result<(), String> {
    let mut wrap = CommandWrap::with_new(&spec.command, |cmd| {
        cmd.args(&spec.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(ref cwd) = spec.cwd
            && !cwd.trim().is_empty()
        {
            cmd.current_dir(cwd);
        }
        // Scrub host `OMACHINE_*` and forbidden loader/credential variables before injecting
        // Body-specific non-secret and Vault-encrypted secret environment variables.
        for key in crate::env::host_scrubbed_child_env_keys() {
            cmd.env_remove(key);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        for (k, v) in &spec.secret_env {
            cmd.env(k, v.as_str());
        }
    });
    #[cfg(unix)]
    wrap.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    wrap.wrap(process_wrap::tokio::JobObject);
    wrap.wrap(KillOnDrop);

    let mut child = wrap
        .spawn()
        .map_err(|err| format!("spawn stdio body '{}': {err}", spec.command))?;

    let mut stdin = child
        .stdin()
        .take()
        .ok_or_else(|| "stdio child missing piped stdin".to_owned())?;
    let stdout = child
        .stdout()
        .take()
        .ok_or_else(|| "stdio child missing piped stdout".to_owned())?;
    let mut lines = BufReader::new(stdout).lines();

    // Expect `body.handshake` on first NDJSON line.
    let Ok(Ok(Some(first_line))) = tokio::time::timeout(HANDSHAKE_TIMEOUT, lines.next_line()).await
    else {
        let _ = child.start_kill();
        return Err("stdio body timed out before body.handshake".to_owned());
    };

    let Ok(BodyInboundEnvelope::Handshake(handshake)) =
        serde_json::from_str::<BodyInboundEnvelope>(&first_line)
    else {
        let _ = child.start_kill();
        return Err("stdio body first line was not body.handshake".to_owned());
    };

    let (max_tools, max_rate_cap) = {
        let cfg = runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (cfg.max_tools_per_body, cfg.default_max_rate_hz)
    };

    let ack = negotiate_handshake(&handshake, body_id, max_tools, max_rate_cap)
        .map_err(|err| err.to_string())?;
    write_ndjson(&mut stdin, &BodyOutboundEnvelope::HandshakeAck(ack))
        .await
        .map_err(|err| format!("write handshake_ack: {err}"))?;

    let connection_id = next_connection_id();
    let (out_tx, mut out_rx) = mpsc::channel::<BodyOutboundEnvelope>(OUTBOUND_QUEUE_CAP);
    let conn_cancel = cancel.child();
    let handle = BodyConnectionHandle::new(
        body_id.to_owned(),
        connection_id,
        out_tx,
        conn_cancel.clone(),
    );

    if event_tx
        .send(BodyTransportEvent::Connected {
            body_id: body_id.to_owned(),
            connection_id,
            handshake,
            handle,
        })
        .await
        .is_err()
    {
        let _ = child.start_kill();
        return Ok(());
    }

    info!(body_id = %body_id, connection_id, command = %spec.command, "Body connected via StdioTransport");

    let mut last_seq: u64 = 0;
    let reason = loop {
        tokio::select! {
            () = conn_cancel.cancelled() => {
                break "closed by host".to_owned();
            }
            maybe_out = out_rx.recv() => {
                let Some(outbound) = maybe_out else {
                    break "outbound channel closed".to_owned();
                };
                if let Err(err) = write_ndjson(&mut stdin, &outbound).await {
                    break format!("stdin write failed: {err}");
                }
            }
            line_res = lines.next_line() => {
                match line_res {
                    Ok(Some(line)) if line.trim().is_empty() => {}
                    Ok(Some(line)) => {
                        match serde_json::from_str::<BodyInboundEnvelope>(&line) {
                            Ok(env) => {
                                if !dispatch_inbound_envelope(
                                    body_id,
                                    connection_id,
                                    env,
                                    &mut last_seq,
                                    event_tx,
                                )
                                .await
                                {
                                    break "event receiver dropped".to_owned();
                                }
                            }
                            Err(err) => {
                                warn!(body_id = %body_id, error = %err, "ignoring malformed stdio Body NDJSON line");
                            }
                        }
                    }
                    Ok(None) => break "stdio child EOF".to_owned(),
                    Err(err) => break format!("stdio read error: {err}"),
                }
            }
        }
    };

    let _ = child.start_kill();
    let _ = child.wait().await;
    let _ = event_tx
        .send(BodyTransportEvent::Disconnected {
            body_id: body_id.to_owned(),
            connection_id,
            reason: reason.clone(),
        })
        .await;

    if cancel.is_cancelled() {
        Ok(())
    } else {
        Err(reason)
    }
}

async fn write_ndjson(
    stdin: &mut tokio::process::ChildStdin,
    env: &BodyOutboundEnvelope,
) -> std::io::Result<()> {
    let mut line = serde_json::to_string(env)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    line.push('\n');
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await
}
