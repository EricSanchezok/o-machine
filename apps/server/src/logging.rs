// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single unified diagnostic logging subsystem for `o-machine-server`.
//!
//! All subscriber wiring, `EnvFilter` resolution, formatting (`pretty`/`compact`/`json`), and
//! non-blocking rolling file rotation (`tracing-appender`) live exclusively in this module so no
//! log-formatting or file-rotation code is scattered across crates.

use std::io::IsTerminal as _;
use std::path::Path;

use tracing::Subscriber;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt as _;
use tracing_subscriber::{EnvFilter, Layer as _, fmt};

use crate::config::{FileLoggingSection, LogFormat, LogRotation, LoggingSection};
use crate::env::{RUST_LOG, has_rust_log, is_no_color_set, process_var};
use crate::error::{Result, ServerError};
use crate::fs_atomic::ensure_secure_dir;
use crate::layout::ServerLayout;

/// RAII flush guard keeping the background non-blocking log writer alive until process shutdown.
///
/// Hold this guard across the full lifetime of [`crate::ServerDaemon`] so final graceful-drain
/// log lines are flushed to disk before `main()` exits.
#[derive(Debug)]
pub struct LogGuard {
    _file_guard: Option<WorkerGuard>,
}

/// Initializes the full production daemon logging pipeline driven by `[logging]` and [`ServerLayout`].
///
/// - Diagnostic logs stream to `stderr` so `stdout` stays clean for QR codes and structured output
///   (container runtimes and `systemd` capture both `stdout` and `stderr`).
/// - Respects `RUST_LOG` first (also merged into `section.level` by `env::apply_process_env_overrides`),
///   falling back to `section.level`.
/// - When `[logging.file].enabled` is `true`, attaches a non-blocking, ANSI-free rolling file
///   appender under `layout.logs_dir()` with bounded `max_files` retention.
pub fn init_daemon_logging(section: &LoggingSection, layout: &ServerLayout) -> Result<LogGuard> {
    let filter = resolve_env_filter(&section.level)?;
    let ansi = stderr_supports_ansi();
    let stderr_layer = build_stderr_layer(section.format, ansi);

    let (file_layer, file_guard) = if section.file.enabled {
        let appender = build_rolling_appender(&section.file, layout.logs_dir())?;
        let (non_blocking, guard) = tracing_appender::non_blocking(appender);
        let layer = build_file_layer(section.format, non_blocking);
        (Some(layer), Some(guard))
    } else {
        (None, None)
    };

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(stderr_layer)
        .with(file_layer)
        .try_init();

    Ok(LogGuard {
        _file_guard: file_guard,
    })
}

/// Initializes quiet CLI logging for short-lived commands (`init`, `config`, `identity`).
///
/// Emits diagnostics to `stderr` only when `RUST_LOG` is explicitly set so interactive wizards and
/// structured output commands (`config show`) stay spotless.
pub fn init_cli_logging() {
    if has_rust_log()
        && let Some(raw) = process_var(RUST_LOG)
        && let Ok(filter) = raw.trim().parse::<EnvFilter>()
    {
        let ansi = stderr_supports_ansi();
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(build_stderr_layer(LogFormat::Compact, ansi))
            .try_init();
    }
}

/// Builds a bounded [`RollingFileAppender`] inside `logs_dir` according to `[logging.file]`.
pub fn build_rolling_appender(
    file: &FileLoggingSection,
    logs_dir: &Path,
) -> Result<RollingFileAppender> {
    ensure_secure_dir(logs_dir)?;
    let rotation = match file.rotation {
        LogRotation::Daily => Rotation::DAILY,
        LogRotation::Hourly => Rotation::HOURLY,
        LogRotation::Never => Rotation::NEVER,
    };
    RollingFileAppender::builder()
        .rotation(rotation)
        .filename_prefix(&file.file_prefix)
        .filename_suffix("log")
        .max_log_files(file.max_files)
        .build(logs_dir)
        .map_err(|err| {
            ServerError::Config(format!(
                "failed to initialize rolling log file appender in '{}': {err}",
                logs_dir.display()
            ))
        })
}

/// Resolves the effective [`EnvFilter`]: `RUST_LOG` takes priority over `config_level`.
pub fn resolve_env_filter(config_level: &str) -> Result<EnvFilter> {
    if let Some(from_rust_log) = process_var(RUST_LOG)
        && !from_rust_log.trim().is_empty()
    {
        return from_rust_log.trim().parse::<EnvFilter>().map_err(|err| {
            ServerError::Validation(format!("invalid {RUST_LOG} '{from_rust_log}': {err}"))
        });
    }
    config_level.trim().parse::<EnvFilter>().map_err(|err| {
        ServerError::Validation(format!("invalid logging.level '{config_level}': {err}"))
    })
}

fn build_stderr_layer<S>(
    format: LogFormat,
    ansi: bool,
) -> Box<dyn tracing_subscriber::Layer<S> + Send + Sync>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    match format {
        LogFormat::Pretty => fmt::layer()
            .pretty()
            .with_writer(std::io::stderr)
            .with_ansi(ansi)
            .boxed(),
        LogFormat::Compact => fmt::layer()
            .compact()
            .with_writer(std::io::stderr)
            .with_ansi(ansi)
            .boxed(),
        LogFormat::Json => fmt::layer()
            .json()
            .flatten_event(true)
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .boxed(),
    }
}

fn build_file_layer<S>(
    format: LogFormat,
    writer: tracing_appender::non_blocking::NonBlocking,
) -> Box<dyn tracing_subscriber::Layer<S> + Send + Sync>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    match format {
        LogFormat::Json => fmt::layer()
            .json()
            .flatten_event(true)
            .with_writer(writer)
            .with_ansi(false)
            .boxed(),
        LogFormat::Pretty | LogFormat::Compact => fmt::layer()
            .compact()
            .with_writer(writer)
            .with_ansi(false)
            .boxed(),
    }
}

fn stderr_supports_ansi() -> bool {
    std::io::stderr().is_terminal() && !is_no_color_set()
}
