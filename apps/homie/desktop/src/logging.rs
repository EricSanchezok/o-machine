// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Desktop tracing subscriber bootstrap and redacted 7-day daily rolling file logging scoped
//! strictly to `apps/homie/desktop`.
//!
//! Mirrors `apps/server/src/logging.rs`: dual-layer `stderr` + non-blocking ANSI-free daily
//! rolling file output under `<homie_dir>/logs/homie.YYYY-MM-DD.log` (`0700` directory) wrapped
//! with a defense-in-depth [`RedactingWriter`] so bearer tokens or presigned tickets can never
//! hit disk even if accidentally formatted by a dependency.

use std::borrow::Cow;
use std::io::{self, IsTerminal as _, Write};
use std::path::Path;

use host::fs::ensure_secure_dir;
use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use tracing_subscriber::{EnvFilter, fmt};

/// Rolling filename prefix under `<homie_dir>/logs/` (`homie.YYYY-MM-DD.log`).
pub const LOG_FILE_PREFIX: &str = "homie";
/// Maximum number of daily rolling log files retained on disk.
pub const LOG_RETENTION_DAYS: usize = 7;

const MAX_BUFFERED_PARTIAL_LINE_BYTES: usize = 64 * 1024;
const REDACTED_MARKER: &str = "[REDACTED]";
const SECRET_QUERY_KEYS: &[&str] = &[
    "ticket=",
    "access_token=",
    "refresh_token=",
    "token=",
    "code=",
    "state=",
];
const SECRET_TOKEN_PREFIXES: &[&str] = &["omt_", "omp_"];

/// RAII flush guard keeping the background non-blocking log writer alive until process shutdown.
#[derive(Debug)]
pub struct LogGuard {
    _file_guard: Option<WorkerGuard>,
}

/// Initializes dual-layer structured tracing for the Homie desktop host:
/// - Compact `stderr` output (respecting terminal ANSI & `NO_COLOR`)
/// - Non-blocking, ANSI-free, redacted daily rolling log files under `logs_dir` (7-day retention)
///
/// Fails soft to `stderr`-only if `logs_dir` cannot be prepared so a read-only environment never
/// blocks desktop startup.
pub fn init_tracing(log_level: Option<&str>, logs_dir: &Path, no_color: bool) -> LogGuard {
    let filter = log_level.map_or_else(
        || EnvFilter::new("info"),
        |level| EnvFilter::try_new(level).unwrap_or_else(|_| EnvFilter::new("info")),
    );
    let ansi = io::stderr().is_terminal() && !no_color;
    let stderr_layer = fmt::layer()
        .compact()
        .with_writer(io::stderr)
        .with_target(false)
        .with_ansi(ansi);

    let (file_layer, file_guard) = match build_rolling_file_writer(logs_dir) {
        Ok((non_blocking, guard)) => {
            let layer = fmt::layer()
                .compact()
                .with_writer(non_blocking)
                .with_target(true)
                .with_ansi(false);
            (Some(layer), Some(guard))
        }
        Err(err) => {
            eprintln!(
                "homie: failed to initialize rolling file log in '{}': {err}; continuing with stderr only",
                logs_dir.display()
            );
            (None, None)
        }
    };

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(stderr_layer)
        .with(file_layer)
        .try_init();

    LogGuard {
        _file_guard: file_guard,
    }
}

/// Constructs a `0700`-protected, redacted, non-blocking daily rolling writer under `logs_dir`.
pub fn build_rolling_file_writer(logs_dir: &Path) -> io::Result<(NonBlocking, WorkerGuard)> {
    ensure_secure_dir(logs_dir).map_err(io::Error::other)?;
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(LOG_FILE_PREFIX)
        .filename_suffix("log")
        .max_log_files(LOG_RETENTION_DAYS)
        .build(logs_dir)
        .map_err(io::Error::other)?;
    Ok(tracing_appender::non_blocking(RedactingWriter::new(
        appender,
    )))
}

/// Defense-in-depth `io::Write` adapter that scrubs bearer tokens, presigned query tickets, and
/// O-Machine token prefixes line-by-line before bytes reach disk.
pub struct RedactingWriter<W: Write> {
    inner: W,
    pending: Vec<u8>,
}

impl<W: Write> RedactingWriter<W> {
    /// Wraps `inner` with line-buffered secret redaction.
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            pending: Vec::with_capacity(256),
        }
    }

    fn flush_line(&mut self, bytes: &[u8]) -> io::Result<()> {
        let text = String::from_utf8_lossy(bytes);
        let redacted = redact_log_line(&text);
        self.inner.write_all(redacted.as_bytes())
    }

    fn flush_pending(&mut self) -> io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let buf = std::mem::take(&mut self.pending);
        self.flush_line(&buf)
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=pos).collect();
            self.flush_line(&line)?;
        }
        if self.pending.len() >= MAX_BUFFERED_PARTIAL_LINE_BYTES {
            self.flush_pending()?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_pending()?;
        self.inner.flush()
    }
}

impl<W: Write> Drop for RedactingWriter<W> {
    fn drop(&mut self) {
        let _ = self.flush_pending();
        let _ = self.inner.flush();
    }
}

/// Scrubs bearer headers, presigned URL tickets, OAuth query secrets, and `omt_`/`omp_` tokens
/// from a single log line while borrowing zero-copy on clean lines.
#[must_use]
pub fn redact_log_line(input: &str) -> Cow<'_, str> {
    if !might_contain_secret(input) {
        return Cow::Borrowed(input);
    }

    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        if let Some((prefix_len, secret_end)) = match_bearer_secret(input, i) {
            out.push_str(&input[i..i + prefix_len]);
            out.push_str(REDACTED_MARKER);
            i = secret_end;
            continue;
        }
        if let Some((key_len, secret_end)) = match_query_secret(input, i) {
            out.push_str(&input[i..i + key_len]);
            out.push_str(REDACTED_MARKER);
            i = secret_end;
            continue;
        }
        if let Some(secret_end) = match_prefixed_token(input, i) {
            out.push_str(REDACTED_MARKER);
            i = secret_end;
            continue;
        }

        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }

    Cow::Owned(out)
}

fn might_contain_secret(input: &str) -> bool {
    let lower = input.to_ascii_lowercase();
    lower.contains("bearer ")
        || SECRET_QUERY_KEYS.iter().any(|k| lower.contains(k))
        || SECRET_TOKEN_PREFIXES.iter().any(|p| lower.contains(p))
}

fn match_bearer_secret(input: &str, start: usize) -> Option<(usize, usize)> {
    const BEARER: &str = "bearer ";
    let rest = input.get(start..)?;
    if rest.len() <= BEARER.len() || !rest.is_char_boundary(BEARER.len()) {
        return None;
    }
    if !rest[..BEARER.len()].eq_ignore_ascii_case(BEARER) {
        return None;
    }
    if start > 0 && is_ident_byte(input.as_bytes()[start - 1]) {
        return None;
    }
    let val_start = start + BEARER.len();
    let val_end = scan_secret_value(input.as_bytes(), val_start, false);
    if val_end == val_start {
        return None;
    }
    Some((BEARER.len(), val_end))
}

fn match_query_secret(input: &str, start: usize) -> Option<(usize, usize)> {
    if start > 0 {
        let prev = input.as_bytes()[start - 1];
        if !matches!(
            prev,
            b'?' | b'&' | b' ' | b'\t' | b'"' | b'\'' | b'(' | b'[' | b'{' | b','
        ) {
            return None;
        }
    }
    let rest = input.get(start..)?;
    for key in SECRET_QUERY_KEYS {
        if rest.len() > key.len()
            && rest.is_char_boundary(key.len())
            && rest[..key.len()].eq_ignore_ascii_case(key)
        {
            let val_start = start + key.len();
            let val_end = scan_secret_value(input.as_bytes(), val_start, true);
            if val_end > val_start {
                return Some((key.len(), val_end));
            }
        }
    }
    None
}

fn match_prefixed_token(input: &str, start: usize) -> Option<usize> {
    if start > 0 && is_ident_byte(input.as_bytes()[start - 1]) {
        return None;
    }
    let rest = input.get(start..)?;
    for prefix in SECRET_TOKEN_PREFIXES {
        if rest.len() > prefix.len()
            && rest.is_char_boundary(prefix.len())
            && rest[..prefix.len()].eq_ignore_ascii_case(prefix)
        {
            let val_end = scan_secret_value(input.as_bytes(), start + prefix.len(), true);
            if val_end > start + prefix.len() {
                return Some(val_end);
            }
        }
    }
    None
}

fn scan_secret_value(bytes: &[u8], start: usize, stop_at_query_delims: bool) -> usize {
    let mut end = start;
    while end < bytes.len() {
        let b = bytes[end];
        let stop = b.is_ascii_whitespace()
            || matches!(b, b'"' | b'\'' | b',' | b')' | b']' | b'}' | b'>' | b';')
            || (stop_at_query_delims && matches!(b, b'&' | b'#' | b'/'));
        if stop {
            break;
        }
        end += 1;
    }
    end
}

const fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
