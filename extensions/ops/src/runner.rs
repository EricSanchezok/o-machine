// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Clean, isolated `om` subprocess executor with process-group termination, companion CLI
//! discovery, bounded UTF-8 head+tail truncation, and token redaction.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use process_wrap::tokio::{CommandWrap, KillOnDrop};
use proto::CapabilityOutput;
use proto::capability::format_capability_error;
use proto::event::Part;
use sdk::CancelToken;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;
use zeroize::Zeroizing;

use crate::contract::{
    DEFAULT_TIMEOUT_SECS, MAX_OUTPUT_BYTES, MAX_STDIN_BYTES, MAX_TIMEOUT_SECS, OmExecRequest,
    OpsError, Result,
};
use crate::env::{
    OMACHINE_ALLOW_INSECURE_HTTP, OMACHINE_CLI_DIR, OMACHINE_CLI_ENV_ENDPOINT,
    OMACHINE_CLI_ENV_TOKEN, OMACHINE_NO_UPDATE_CHECK, join_search_paths,
};
use crate::guard::validate_om_args;

/// Hard per-stream read cap (`256 KiB`) before final head+tail projection into `MAX_OUTPUT_BYTES`.
const MAX_STREAM_CAPTURE_BYTES: usize = 256 * 1024;

/// Static configuration for [`OmRunner`].
pub struct OmRunnerConfig {
    /// Path to the `om` CLI executable.
    pub om_bin: PathBuf,
    /// Target `oms` HTTP(S) base URL injected as `OMACHINE_ENDPOINT`.
    pub endpoint: String,
    /// `PlaneAccess::CONTROL_ONLY` bearer token injected as `OMACHINE_TOKEN` (never logged).
    pub control_token: Zeroizing<String>,
    /// Private writable directory used as `OMACHINE_CLI_DIR` and child `current_dir`.
    pub cli_dir: PathBuf,
    /// Optional host `<data-dir>/extensions` directory scanned for `<id>/bundle/bin` companion CLIs.
    pub extensions_dir: Option<PathBuf>,
    /// Whether `OMACHINE_ALLOW_INSECURE_HTTP=true` should be passed to child `om` calls.
    pub allow_insecure_http: bool,
    /// Curated non-secret baseline env vars (proxy/TLS/locale) inherited by child `om` calls.
    pub baseline_env: BTreeMap<String, String>,
}

impl fmt::Debug for OmRunnerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OmRunnerConfig")
            .field("om_bin", &self.om_bin)
            .field("endpoint", &self.endpoint)
            .field("control_token", &"[REDACTED]")
            .field("cli_dir", &self.cli_dir)
            .field("extensions_dir", &self.extensions_dir)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field(
                "baseline_env_keys",
                &self.baseline_env.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// Result of one completed `om` subprocess execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmExecOutput {
    /// Process exit code (`0` = success).
    pub exit_code: i32,
    /// Elapsed wall-clock duration in milliseconds.
    pub elapsed_ms: u64,
    /// Redacted, bounded `stdout` text.
    pub stdout: String,
    /// Redacted, bounded `stderr` text.
    pub stderr: String,
    /// Total bytes dropped across `stdout` + `stderr` due to truncation.
    pub truncated_bytes: usize,
}

/// Process-isolated `om` CLI executor shared across `ext_ops_control__om` calls.
#[derive(Debug)]
pub struct OmRunner {
    config: OmRunnerConfig,
}

impl OmRunner {
    /// Creates a new [`OmRunner`] after ensuring `config.cli_dir` exists with secure permissions.
    pub fn new(config: OmRunnerConfig) -> Result<Self> {
        host::fs::ensure_secure_dir(&config.cli_dir).map_err(|err| {
            OpsError::Execution(format!(
                "failed to create isolated ops cli directory '{}': {err}",
                config.cli_dir.display()
            ))
        })?;
        Ok(Self { config })
    }

    /// Validates `request`, spawns `om` in an isolated process group, and projects the result into
    /// an Agent-Native [`CapabilityOutput`].
    pub async fn execute(
        &self,
        request: &OmExecRequest,
        cancel: &CancelToken,
    ) -> Result<CapabilityOutput> {
        validate_om_args(&request.args)?;

        if let Some(stdin) = &request.stdin
            && stdin.len() > MAX_STDIN_BYTES
        {
            return Err(OpsError::InvalidArgument(format!(
                "stdin exceeds maximum length of {MAX_STDIN_BYTES} bytes"
            )));
        }

        let timeout_secs = request.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
        if timeout_secs == 0 || timeout_secs > MAX_TIMEOUT_SECS {
            return Err(OpsError::InvalidArgument(format!(
                "timeout_secs must be between 1 and {MAX_TIMEOUT_SECS} (got {timeout_secs})"
            )));
        }

        let output = self
            .run_subprocess(
                &request.args,
                request.stdin.as_deref(),
                Duration::from_secs(timeout_secs),
                cancel,
            )
            .await?;

        Ok(project_capability_output(&output))
    }

    fn build_wrapped_command(&self, args: &[String], has_stdin: bool) -> Result<CommandWrap> {
        let search_paths = collect_companion_search_paths(
            &self.config.om_bin,
            self.config.extensions_dir.as_deref(),
        );
        let child_path = join_search_paths(&search_paths)?;

        let mut cmd = Command::new(&self.config.om_bin);
        cmd.args(args)
            .current_dir(&self.config.cli_dir)
            .env_clear()
            .envs(&self.config.baseline_env)
            .env("PATH", child_path)
            .env(OMACHINE_CLI_ENV_ENDPOINT, &self.config.endpoint)
            .env(OMACHINE_CLI_ENV_TOKEN, self.config.control_token.as_str())
            .env(OMACHINE_CLI_DIR, &self.config.cli_dir)
            .env(OMACHINE_NO_UPDATE_CHECK, "1")
            .env("NO_COLOR", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if self.config.allow_insecure_http {
            cmd.env(OMACHINE_ALLOW_INSECURE_HTTP, "true");
        }
        cmd.stdin(if has_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        });

        let mut wrapped = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrapped.wrap(process_wrap::tokio::ProcessGroup::leader());
        #[cfg(windows)]
        wrapped.wrap(process_wrap::tokio::JobObject);
        wrapped.wrap(KillOnDrop);
        Ok(wrapped)
    }

    /// Executes `om` with `args` and optional `stdin`, returning structured [`OmExecOutput`].
    pub async fn run_subprocess(
        &self,
        args: &[String],
        stdin_payload: Option<&str>,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<OmExecOutput> {
        if cancel.is_cancelled() {
            return Err(OpsError::Cancelled);
        }

        let mut wrapped = self.build_wrapped_command(args, stdin_payload.is_some())?;
        let started = Instant::now();
        let mut child = wrapped.spawn().map_err(|err| {
            OpsError::Execution(format!(
                "failed to launch '{}': {err}",
                self.config.om_bin.display()
            ))
        })?;

        if let Some(payload) = stdin_payload
            && let Some(mut stdin_pipe) = child.stdin().take()
        {
            let bytes = payload.as_bytes().to_vec();
            tokio::spawn(async move {
                let _ = stdin_pipe.write_all(&bytes).await;
                let _ = stdin_pipe.shutdown().await;
            });
        }

        let stdout_task = child
            .stdout()
            .take()
            .map(|r| tokio::spawn(read_bounded_stream(r, MAX_STREAM_CAPTURE_BYTES)));
        let stderr_task = child
            .stderr()
            .take()
            .map(|r| tokio::spawn(read_bounded_stream(r, MAX_STREAM_CAPTURE_BYTES)));

        let status = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let _ = Box::into_pin(child.kill()).await;
                return Err(OpsError::Cancelled);
            }
            res = tokio::time::timeout(timeout, child.wait()) => {
                match res {
                    Ok(Ok(exit_status)) => exit_status,
                    Ok(Err(err)) => {
                        return Err(OpsError::Execution(format!("failed waiting on om subprocess: {err}")));
                    }
                    Err(_) => {
                        let _ = Box::into_pin(child.kill()).await;
                        return Err(OpsError::Timeout(format!(
                            "command timed out after {}s; narrow the query or increase timeout_secs (max {MAX_TIMEOUT_SECS})",
                            timeout.as_secs()
                        )));
                    }
                }
            }
        };

        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let (raw_stdout, dropped_out) = match stdout_task {
            Some(task) => task.await.unwrap_or_default(),
            None => (Vec::new(), 0),
        };
        let (raw_stderr, dropped_err) = match stderr_task {
            Some(task) => task.await.unwrap_or_default(),
            None => (Vec::new(), 0),
        };

        let redacted_stdout = redact_secret(
            &String::from_utf8_lossy(&raw_stdout),
            self.config.control_token.as_str(),
        );
        let redacted_stderr = redact_secret(
            &String::from_utf8_lossy(&raw_stderr),
            self.config.control_token.as_str(),
        );

        let stderr_budget = (MAX_OUTPUT_BYTES / 4).min(redacted_stderr.len());
        let stdout_budget = MAX_OUTPUT_BYTES.saturating_sub(stderr_budget);
        let (stdout, cut_out) = truncate_head_tail(&redacted_stdout, stdout_budget);
        let (stderr, cut_err) = truncate_head_tail(&redacted_stderr, stderr_budget);

        Ok(OmExecOutput {
            exit_code: status.code().unwrap_or(-1),
            elapsed_ms,
            stdout,
            stderr,
            truncated_bytes: dropped_out
                .saturating_add(dropped_err)
                .saturating_add(cut_out)
                .saturating_add(cut_err),
        })
    }
}

/// Collects deterministic search directories for child `om` `PATH`:
/// 1. Parent directory of `om_bin` (sibling binaries).
/// 2. Every existing `<extensions_dir>/<id>/bundle/bin` so pre-installed `om-<id>` CLIs work on first call.
#[must_use]
pub fn collect_companion_search_paths(
    om_bin: &Path,
    extensions_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(parent) = om_bin.parent()
        && !parent.as_os_str().is_empty()
    {
        paths.push(parent.to_path_buf());
    }
    if let Some(ext_root) = extensions_dir
        && let Ok(entries) = fs::read_dir(ext_root)
    {
        let mut bins: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path().join("bundle").join("bin"))
            .filter(|bin_dir| bin_dir.is_dir())
            .collect();
        bins.sort();
        paths.extend(bins);
    }
    paths
}

/// Projects [`OmExecOutput`] into an Agent-Native [`CapabilityOutput`] (compact header + raw unescaped body).
#[must_use]
pub fn project_capability_output(output: &OmExecOutput) -> CapabilityOutput {
    let mut body = format!(
        "exit_code={} elapsed_ms={}",
        output.exit_code, output.elapsed_ms
    );
    if output.truncated_bytes > 0 {
        let _ = write!(
            body,
            " truncated_bytes={} (narrow the query with filters or --limit)",
            output.truncated_bytes
        );
    }

    let stdout_trimmed = output.stdout.trim_end_matches('\n');
    let stderr_trimmed = output.stderr.trim_end_matches('\n');
    if !stdout_trimmed.is_empty() {
        body.push_str("\n--- stdout ---\n");
        body.push_str(stdout_trimmed);
    }
    if !stderr_trimmed.is_empty() {
        body.push_str("\n--- stderr ---\n");
        body.push_str(stderr_trimmed);
    }

    if output.exit_code == 0 {
        CapabilityOutput::text(body)
    } else {
        CapabilityOutput::error(vec![Part::text(format_capability_error(
            "command_failed",
            &body,
        ))])
    }
}

/// Redacts exact occurrences of `secret` from model-visible output (defense-in-depth).
#[must_use]
pub fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() || !text.contains(secret) {
        return text.to_owned();
    }
    text.replace(secret, "[REDACTED]")
}

/// UTF-8-safe head+tail truncation returning `(truncated_string, omitted_bytes)`.
#[must_use]
pub fn truncate_head_tail(text: &str, max_bytes: usize) -> (String, usize) {
    if text.len() <= max_bytes {
        return (text.to_owned(), 0);
    }
    if max_bytes < 64 {
        let end = floor_char_boundary(text, max_bytes);
        return (text[..end].to_owned(), text.len().saturating_sub(end));
    }
    let head_budget = (max_bytes * 3) / 4;
    let tail_budget = max_bytes.saturating_sub(head_budget).saturating_sub(32);
    let head_end = floor_char_boundary(text, head_budget);
    let tail_start = ceil_char_boundary(text, text.len().saturating_sub(tail_budget));
    let omitted = tail_start.saturating_sub(head_end);
    let mut out = String::with_capacity(max_bytes + 32);
    out.push_str(&text[..head_end]);
    let _ = write!(out, "\n... [omitted {omitted} bytes] ...\n");
    out.push_str(&text[tail_start..]);
    (out, omitted)
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

async fn read_bounded_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> (Vec<u8>, usize) {
    let mut captured = Vec::new();
    let mut dropped = 0usize;
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(captured.len());
                if remaining > 0 {
                    let take = n.min(remaining);
                    captured.extend_from_slice(&buf[..take]);
                    dropped = dropped.saturating_add(n.saturating_sub(take));
                } else {
                    dropped = dropped.saturating_add(n);
                }
            }
        }
    }
    (captured, dropped)
}
