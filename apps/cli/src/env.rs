// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `o-machine` (`o-machine-cli`).
//!
//! Architectural invariant:
//! - This module is the **only** place in `apps/cli` that defines environment variable names
//!   or reads `std::env` (enforced by `scripts/verify-rust-hygiene.mjs`).

use std::path::{Path, PathBuf};
use std::process::Command;

use host::env::{
    ENV_HOME, ENV_USERPROFILE, env_status_snapshot_from as host_env_status_snapshot_from,
    resolve_home_subdir_from,
};
pub use host::env::{
    EnvVarSpec, EnvVarStatus, NO_COLOR, TerminalGraphics, detect_terminal_graphics_from,
};
use host::extension::{
    OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP, OMACHINE_CLI_ENV_DIR, OMACHINE_CLI_ENV_ENDPOINT,
    OMACHINE_CLI_ENV_JSON, OMACHINE_CLI_ENV_MACHINE, OMACHINE_CLI_ENV_MACHINE_ID,
    OMACHINE_CLI_ENV_TOKEN,
};
use host::theme::{ColorMode, detect_color_mode_from};
use proto::{IrohRelayMode, MAX_IROH_RELAY_URLS, validate_iroh_relay_url};

use crate::error::{CliError, Result};

/// Default client home directory (`--cli-dir`, default `~/.o-machine`).
pub const OMACHINE_CLI_DIR: &str = OMACHINE_CLI_ENV_DIR;
/// Overrides the active machine profile alias selected from `machines.toml` (`--machine`).
pub const OMACHINE_MACHINE: &str = OMACHINE_CLI_ENV_MACHINE;
/// Optional default human-readable label for this workstation sent during `pair join`.
pub const OMACHINE_DEVICE_LABEL: &str = "OMACHINE_DEVICE_LABEL";
/// Ad-hoc stateless server HTTP(S) endpoint URL (`--endpoint`).
pub const OMACHINE_ENDPOINT: &str = OMACHINE_CLI_ENV_ENDPOINT;
/// Ad-hoc stateless bearer token (`--token`, redacted in `config env`).
pub const OMACHINE_TOKEN: &str = OMACHINE_CLI_ENV_TOKEN;
/// Optional `SourceId` override for ad-hoc `--endpoint`/`--token` Data Plane sessions.
pub const OMACHINE_SOURCE_ID: &str = "OMACHINE_SOURCE_ID";
/// Pinned `MachineId` propagated to external `om-<name>` extension CLIs.
pub const OMACHINE_MACHINE_ID: &str = OMACHINE_CLI_ENV_MACHINE_ID;
/// Propagated `"1"` JSON output flag for external `om-<name>` extension CLIs.
pub const OMACHINE_JSON: &str = OMACHINE_CLI_ENV_JSON;
/// Opt-in flag allowing bearer tokens over non-loopback plaintext `http://`/`ws://`.
pub const OMACHINE_ALLOW_INSECURE_HTTP: &str = OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP;
/// Overrides Iroh client relay mode (`default` | `custom` | `disabled`).
pub const OMACHINE_IROH_RELAY_MODE: &str = "OMACHINE_IROH_RELAY_MODE";
/// Comma-separated custom Iroh relay URLs (required when `OMACHINE_IROH_RELAY_MODE=custom`).
pub const OMACHINE_IROH_RELAY_URLS: &str = "OMACHINE_IROH_RELAY_URLS";
/// Overrides the default static `registry.json` URL/path used by `om ext search` and `om ext install <id>`.
pub const OMACHINE_EXT_REGISTRY: &str = "OMACHINE_EXT_REGISTRY";
/// Disables automatic update/skill-drift background checks and `stderr` notices when set.
pub const OMACHINE_NO_UPDATE_CHECK: &str = "OMACHINE_NO_UPDATE_CHECK";
/// Optional GitHub Releases API base URL override used by `om update` (defaults to official repo).
pub const OMACHINE_RELEASE_API_BASE: &str = "OMACHINE_RELEASE_API_BASE";
/// Optional release asset download base URL override used by `om update` (defaults to official repo).
pub const OMACHINE_RELEASE_DOWNLOAD_BASE: &str = "OMACHINE_RELEASE_DOWNLOAD_BASE";

const ENV_HOSTNAME: &str = "HOSTNAME";
const ENV_HOST: &str = "HOST";
const ENV_COMPUTERNAME: &str = "COMPUTERNAME";

/// Complete, self-documenting registry of every environment variable read by `o-machine`.
pub const ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_CLI_DIR,
        scope: "client",
        default_hint: "~/.o-machine",
        sensitive: false,
        description: "Root client home directory (machines.toml, 0600 tokens/, history.txt)",
    },
    EnvVarSpec {
        name: OMACHINE_MACHINE,
        scope: "client",
        default_hint: "<active_machine>",
        sensitive: false,
        description: "Paired machine profile alias to target (overrides active_machine)",
    },
    EnvVarSpec {
        name: OMACHINE_DEVICE_LABEL,
        scope: "client",
        default_hint: "<hostname>",
        sensitive: false,
        description: "Human-readable label identifying this workstation when pairing with a server",
    },
    EnvVarSpec {
        name: OMACHINE_ENDPOINT,
        scope: "connection",
        default_hint: "<paired profile>",
        sensitive: false,
        description: "Stateless HTTP(S) server endpoint URL(s), comma-separated for failover (used with OMACHINE_TOKEN)",
    },
    EnvVarSpec {
        name: OMACHINE_TOKEN,
        scope: "auth",
        default_hint: "<unset>",
        sensitive: true,
        description: "Stateless bearer token for ad-hoc connections (overrides local token store)",
    },
    EnvVarSpec {
        name: OMACHINE_SOURCE_ID,
        scope: "connection",
        default_hint: "cli",
        sensitive: false,
        description: "Optional SourceId bound to ad-hoc OMACHINE_TOKEN Data Plane sessions",
    },
    EnvVarSpec {
        name: OMACHINE_ALLOW_INSECURE_HTTP,
        scope: "security",
        default_hint: "false",
        sensitive: false,
        description: "Explicitly permit transmitting bearer tokens over non-loopback plaintext http:// or ws://",
    },
    EnvVarSpec {
        name: OMACHINE_IROH_RELAY_MODE,
        scope: "transport",
        default_hint: "default",
        sensitive: false,
        description: "Iroh QUIC client relay mode (default | custom | disabled)",
    },
    EnvVarSpec {
        name: OMACHINE_IROH_RELAY_URLS,
        scope: "transport",
        default_hint: "<empty>",
        sensitive: false,
        description: "Comma-separated custom Iroh relay HTTPS URLs (used when OMACHINE_IROH_RELAY_MODE=custom)",
    },
    EnvVarSpec {
        name: OMACHINE_EXT_REGISTRY,
        scope: "extensions",
        default_hint: "https://github.com/.../registry.json",
        sensitive: false,
        description: "Static extension registry.json URL or local file path for om ext search/install",
    },
    EnvVarSpec {
        name: OMACHINE_NO_UPDATE_CHECK,
        scope: "updates",
        default_hint: "<unset>",
        sensitive: false,
        description: "Disables background CLI release checks and stderr update/skill-drift notices when set",
    },
    EnvVarSpec {
        name: OMACHINE_RELEASE_API_BASE,
        scope: "updates",
        default_hint: "https://api.github.com/repos/EricSanchezok/o-machine",
        sensitive: false,
        description: "Override GitHub Releases API base URL queried by om update",
    },
    EnvVarSpec {
        name: OMACHINE_RELEASE_DOWNLOAD_BASE,
        scope: "updates",
        default_hint: "https://github.com/EricSanchezok/o-machine/releases/download",
        sensitive: false,
        description: "Override release asset download base URL used by om update",
    },
    EnvVarSpec {
        name: NO_COLOR,
        scope: "terminal",
        default_hint: "<unset>",
        sensitive: false,
        description: "Disables ANSI colors and rounded styling when set (https://no-color.org)",
    },
];

/// Reads a UTF-8 environment variable from the live process environment.
#[must_use]
pub fn process_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Resolves optional client-side Iroh relay settings from `OMACHINE_IROH_RELAY_MODE` and
/// `OMACHINE_IROH_RELAY_URLS`.
pub fn resolve_iroh_relay() -> Result<(IrohRelayMode, Vec<String>)> {
    resolve_iroh_relay_from(process_var)
}

/// Pure testable variant of [`resolve_iroh_relay`] accepting an injectable lookup closure.
pub fn resolve_iroh_relay_from(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<(IrohRelayMode, Vec<String>)> {
    let mode = match lookup(OMACHINE_IROH_RELAY_MODE) {
        Some(raw) if !raw.trim().is_empty() => raw
            .parse::<IrohRelayMode>()
            .map_err(|err| CliError::Config(format!("{OMACHINE_IROH_RELAY_MODE}: {err}")))?,
        _ => IrohRelayMode::Default,
    };
    let mut urls = Vec::new();
    if let Some(raw_urls) = lookup(OMACHINE_IROH_RELAY_URLS) {
        for part in raw_urls.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = validate_iroh_relay_url(trimmed)
                .map_err(|err| CliError::Config(format!("{OMACHINE_IROH_RELAY_URLS}: {err}")))?;
            if !urls.contains(&normalized) {
                urls.push(normalized);
            }
        }
    }
    if urls.len() > MAX_IROH_RELAY_URLS {
        return Err(CliError::Config(format!(
            "{OMACHINE_IROH_RELAY_URLS} has {} entries (maximum is {MAX_IROH_RELAY_URLS})",
            urls.len()
        )));
    }
    if mode == IrohRelayMode::Custom && urls.is_empty() {
        return Err(CliError::Config(format!(
            "{OMACHINE_IROH_RELAY_MODE}=custom requires at least one URL in {OMACHINE_IROH_RELAY_URLS}"
        )));
    }
    if mode == IrohRelayMode::Disabled && !urls.is_empty() {
        return Err(CliError::Config(format!(
            "{OMACHINE_IROH_RELAY_URLS} must be unset when {OMACHINE_IROH_RELAY_MODE}=disabled"
        )));
    }
    Ok((mode, urls))
}

/// Returns `true` when `NO_COLOR` is present in the process environment.
#[must_use]
pub fn is_no_color_set() -> bool {
    std::env::var_os(NO_COLOR).is_some()
}

/// Returns `true` when `OMACHINE_NO_UPDATE_CHECK` disables update/drift checks and `stderr` notices.
#[must_use]
pub fn is_update_check_disabled() -> bool {
    is_update_check_disabled_from(process_var)
}

/// Pure testable variant of [`is_update_check_disabled`] using an injectable lookup closure.
#[must_use]
pub fn is_update_check_disabled_from(lookup: impl Fn(&str) -> Option<String>) -> bool {
    let Some(raw) = lookup(OMACHINE_NO_UPDATE_CHECK) else {
        return false;
    };
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("0")
        && !trimmed.eq_ignore_ascii_case("false")
}

/// Returns the optional trimmed `OMACHINE_RELEASE_API_BASE` override.
#[must_use]
pub fn release_api_base() -> Option<String> {
    process_var(OMACHINE_RELEASE_API_BASE)
        .map(|v| v.trim().trim_end_matches('/').to_owned())
        .filter(|v| !v.is_empty())
}

/// Returns the optional trimmed `OMACHINE_RELEASE_DOWNLOAD_BASE` override.
#[must_use]
pub fn release_download_base() -> Option<String> {
    process_var(OMACHINE_RELEASE_DOWNLOAD_BASE)
        .map(|v| v.trim().trim_end_matches('/').to_owned())
        .filter(|v| !v.is_empty())
}

/// Resolves the current user's home directory (`HOME` on Unix, `USERPROFILE` on Windows).
#[must_use]
pub fn resolve_home_dir() -> Option<PathBuf> {
    for key in [ENV_HOME, ENV_USERPROFILE] {
        if let Some(val) = std::env::var_os(key)
            && !val.is_empty()
        {
            return Some(PathBuf::from(val));
        }
    }
    None
}

/// Auto-detects [`ColorMode`] from `stdout` TTY state and the process `NO_COLOR` flag.
#[must_use]
pub fn detect_color_mode() -> ColorMode {
    detect_color_mode_from(is_no_color_set())
}

/// Detects inline terminal graphics capability for crisp 1:1 QR rendering.
#[must_use]
pub fn detect_terminal_graphics(is_tty: bool) -> TerminalGraphics {
    detect_terminal_graphics_from(is_tty, process_var)
}

/// Resolves the default client home directory (`$HOME/.o-machine`, `$USERPROFILE/.o-machine`, or `.o-machine`).
#[must_use]
pub fn default_cli_dir() -> PathBuf {
    resolve_home_subdir_from(".o-machine", |key| std::env::var_os(key))
}

/// Resolves a clean default human-readable device label for this workstation
/// (`OMACHINE_DEVICE_LABEL` > system `hostname` stripped of `.local` > `HOSTNAME`/`HOST`/`COMPUTERNAME` > `"cli"`).
#[must_use]
pub fn default_device_label() -> String {
    if let Some(explicit) = process_var(OMACHINE_DEVICE_LABEL)
        && let Some(clean) = sanitize_hostname(&explicit)
    {
        return clean;
    }
    if let Ok(output) = Command::new("hostname").output()
        && output.status.success()
        && let Ok(raw) = String::from_utf8(output.stdout)
        && let Some(clean) = sanitize_hostname(&raw)
    {
        return clean;
    }
    for key in [ENV_HOSTNAME, ENV_HOST, ENV_COMPUTERNAME] {
        if let Some(val) = process_var(key)
            && let Some(clean) = sanitize_hostname(&val)
        {
            return clean;
        }
    }
    "cli".to_owned()
}

fn sanitize_hostname(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let without_local = trimmed
        .strip_suffix(".local")
        .or_else(|| trimmed.strip_suffix(".LOCAL"))
        .unwrap_or(trimmed)
        .trim();
    (!without_local.is_empty()).then(|| without_local.chars().take(64).collect())
}

/// Captures live status for every entry in [`ENV_SPECS`] (masking sensitive values).
#[must_use]
pub fn env_status_snapshot() -> Vec<(&'static EnvVarSpec, EnvVarStatus)> {
    env_status_snapshot_from(process_var)
}

/// Pure testable variant of [`env_status_snapshot`] using an injectable lookup closure.
#[must_use]
pub fn env_status_snapshot_from(
    lookup: impl Fn(&str) -> Option<String>,
) -> Vec<(&'static EnvVarSpec, EnvVarStatus)> {
    host_env_status_snapshot_from(ENV_SPECS, lookup)
}

/// Returns the path of the currently executing `om` binary, if resolvable.
#[must_use]
pub fn current_exe_path() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// Returns the parent directory of the running `om` executable, if resolvable.
#[must_use]
pub fn current_exe_dir() -> Option<PathBuf> {
    current_exe_path().and_then(|p| p.parent().map(Path::to_path_buf))
}

/// Searches the process `PATH` for an executable regular file named `binary_name`.
#[must_use]
pub fn find_executable_in_path(binary_name: &str) -> Option<PathBuf> {
    let path_os = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_os) {
        let candidate = dir.join(binary_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Returns `true` when `path` points to an existing regular file with executable permission.
#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}
