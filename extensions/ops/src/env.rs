// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `om-ext-ops` (`oms-ext-ops`).
//!
//! Architectural invariant:
//! - This module is the **only** file in `extensions/ops/src/` permitted to access `std::env`
//!   (enforced by `scripts/verify-rust-hygiene.mjs`).

use std::collections::BTreeMap;
use std::path::PathBuf;

pub use host::env::EnvVarSpec;
pub use host::extension::{
    OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP as OMACHINE_ALLOW_INSECURE_HTTP,
    OMACHINE_CLI_ENV_ENDPOINT, OMACHINE_CLI_ENV_TOKEN, OMACHINE_EXT_ENDPOINT,
    OMACHINE_EXT_SOURCE_ID, OMACHINE_EXT_TOKEN,
};
pub use sdk::daemon::{DAEMON_ENV_SPECS, ExtensionRuntimeEnv};
use zeroize::Zeroizing;

use crate::contract::{OPS_EXTENSION_ID, OpsError, Result};

/// Standalone HTTP(S) endpoint URL(s) for `oms-ext-ops` (falls back to `OMACHINE_EXT_ENDPOINT`).
pub const OMACHINE_OPS_ENDPOINT: &str = "OMACHINE_OPS_ENDPOINT";
/// Standalone Extension Plane bearer token (falls back to `OMACHINE_EXT_TOKEN`).
pub const OMACHINE_OPS_TOKEN: &str = "OMACHINE_OPS_TOKEN";
/// Standalone path to a `0600`/`0400` file holding the Extension Plane bearer token.
pub const OMACHINE_OPS_TOKEN_FILE: &str = "OMACHINE_OPS_TOKEN_FILE";
/// Ephemeral or configured `PlaneAccess::CONTROL_ONLY` bearer token passed to child `om` calls.
pub const OMACHINE_OPS_CONTROL_TOKEN: &str = "OMACHINE_OPS_CONTROL_TOKEN";
/// Standalone path to a `0600`/`0400` file holding the `CONTROL_ONLY` bearer token.
pub const OMACHINE_OPS_CONTROL_TOKEN_FILE: &str = "OMACHINE_OPS_CONTROL_TOKEN_FILE";
/// Authoritative `SourceId` bound to the Extension Plane token (default `"ext:ops"`).
pub const OMACHINE_OPS_SOURCE_ID: &str = "OMACHINE_OPS_SOURCE_ID";
/// Explicit path to the `om` CLI executable invoked by `ext_ops_control__om`.
pub const OMACHINE_OPS_OM_BIN: &str = "OMACHINE_OPS_OM_BIN";
/// Isolated private client directory injected as `OMACHINE_CLI_DIR` into child `om` processes.
pub const OMACHINE_OPS_CLI_DIR: &str = "OMACHINE_OPS_CLI_DIR";
/// Optional host `<data-dir>/extensions` directory scanned for pre-installed `om-<id>` companion CLIs.
pub const OMACHINE_OPS_EXTENSIONS_DIR: &str = "OMACHINE_OPS_EXTENSIONS_DIR";

/// Environment variable consumed by `om` to override its client home directory.
pub const OMACHINE_CLI_DIR: &str = "OMACHINE_CLI_DIR";
/// Environment variable consumed by `om` to suppress background update-check notices.
pub const OMACHINE_NO_UPDATE_CHECK: &str = "OMACHINE_NO_UPDATE_CHECK";

/// Baseline non-secret OS/proxy/TLS environment variables safe to forward into child `om` calls.
const SAFE_OM_CHILD_ENV_KEYS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "TMPDIR",
    "TEMP",
    "TMP",
    "TZ",
    "LANG",
    "LC_ALL",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
];

/// Complete, self-documenting environment variable registry for `oms-ext-ops`.
pub const ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_OPS_ENDPOINT,
        scope: "ops.daemon",
        default_hint: "<falls back to OMACHINE_EXT_ENDPOINT>",
        sensitive: false,
        description: "O-Machine HTTP(S) endpoint URL(s) for Extension and Control Plane access",
    },
    EnvVarSpec {
        name: OMACHINE_OPS_TOKEN,
        scope: "ops.daemon",
        default_hint: "<falls back to OMACHINE_EXT_TOKEN>",
        sensitive: true,
        description: "Extension Plane bearer token bound to ext:ops",
    },
    EnvVarSpec {
        name: OMACHINE_OPS_TOKEN_FILE,
        scope: "ops.daemon",
        default_hint: "<unset>",
        sensitive: false,
        description: "Path to a 0600/0400 file containing the Extension Plane bearer token",
    },
    EnvVarSpec {
        name: OMACHINE_OPS_CONTROL_TOKEN,
        scope: "ops.daemon",
        default_hint: "<required unless OMACHINE_OPS_CONTROL_TOKEN_FILE is set>",
        sensitive: true,
        description: "Control-Plane-only bearer token injected into child om CLI invocations",
    },
    EnvVarSpec {
        name: OMACHINE_OPS_CONTROL_TOKEN_FILE,
        scope: "ops.daemon",
        default_hint: "<unset>",
        sensitive: false,
        description: "Path to a 0600/0400 file containing the Control-Plane-only bearer token",
    },
    EnvVarSpec {
        name: OMACHINE_OPS_SOURCE_ID,
        scope: "ops.daemon",
        default_hint: "ext:ops",
        sensitive: false,
        description: "Authoritative SourceId bound to the Extension Plane bearer token",
    },
    EnvVarSpec {
        name: OMACHINE_OPS_OM_BIN,
        scope: "ops.daemon",
        default_hint: "<sibling om binary next to oms-ext-ops>",
        sensitive: false,
        description: "Path to the om CLI executable invoked by ext_ops_control__om",
    },
    EnvVarSpec {
        name: OMACHINE_OPS_CLI_DIR,
        scope: "ops.daemon",
        default_hint: "<temp/self-ops-cli>",
        sensitive: false,
        description: "Isolated writable directory passed as OMACHINE_CLI_DIR to child om processes",
    },
    EnvVarSpec {
        name: OMACHINE_OPS_EXTENSIONS_DIR,
        scope: "ops.daemon",
        default_hint: "<unset>",
        sensitive: false,
        description: "Optional host extensions directory scanned for pre-installed om-<id> companion CLIs",
    },
    EnvVarSpec {
        name: OMACHINE_ALLOW_INSECURE_HTTP,
        scope: "ops.daemon",
        default_hint: "false",
        sensitive: false,
        description: "Permit plaintext http:// or ws:// connections to non-loopback endpoints",
    },
];

/// Initializes `RUST_LOG`-aware stderr tracing for `oms-ext-ops`.
pub fn init_daemon_tracing() {
    sdk::daemon::init_extension_tracing_from(|key| std::env::var(key).ok());
}

/// Returns `true` when host-injected `OMACHINE_EXT_ENDPOINT` and `OMACHINE_EXT_TOKEN` are present.
#[must_use]
pub fn has_host_env() -> bool {
    std::env::var(OMACHINE_EXT_ENDPOINT).is_ok_and(|v| !v.trim().is_empty())
        && std::env::var(OMACHINE_EXT_TOKEN).is_ok_and(|v| !v.trim().is_empty())
}

/// Reads an optional non-empty trimmed environment variable from the live process environment.
#[must_use]
pub fn read_non_empty_var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// Reads an optional secret environment variable wrapped in [`Zeroizing`].
#[must_use]
pub fn read_secret_var(name: &str) -> Option<Zeroizing<String>> {
    read_non_empty_var(name).map(Zeroizing::new)
}

/// Captures safe baseline proxy/TLS/locale environment variables from the live process for child `om` calls.
#[must_use]
pub fn capture_safe_child_baseline_env() -> BTreeMap<String, String> {
    capture_safe_child_baseline_env_from(|key| std::env::var(key).ok())
}

/// Deterministic testable builder for [`capture_safe_child_baseline_env`].
#[must_use]
pub fn capture_safe_child_baseline_env_from(
    lookup: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for &key in SAFE_OM_CHILD_ENV_KEYS {
        if let Some(val) = lookup(key)
            && !val.is_empty()
        {
            env.insert(key.to_owned(), val);
        }
    }
    env
}

/// Returns the parent directory of the running `oms-ext-ops` binary, when resolvable.
#[must_use]
pub fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
}

/// Resolves the `om` binary path: explicit path -> sibling of `oms-ext-ops` -> `$PATH` (standalone fallback).
pub fn resolve_om_binary(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Ok(path);
        }
        return Err(OpsError::InvalidArgument(format!(
            "configured om binary '{}' does not exist or is not a file",
            path.display()
        )));
    }
    let bin_name = if cfg!(windows) { "om.exe" } else { "om" };
    if let Some(dir) = current_exe_dir() {
        let sibling = dir.join(bin_name);
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(OpsError::InvalidArgument(format!(
        "unable to locate '{bin_name}' executable alongside oms-ext-ops or on PATH (pass --om-bin or {OMACHINE_OPS_OM_BIN})"
    )))
}

/// Returns the default standalone client directory under the OS temp directory when `--cli-dir` is omitted.
#[must_use]
pub fn default_cli_dir() -> PathBuf {
    std::env::temp_dir().join(format!("o-machine-{OPS_EXTENSION_ID}-cli"))
}

/// Joins directory paths using the host platform's `PATH` separator.
pub fn join_search_paths(paths: &[PathBuf]) -> Result<String> {
    let joined = std::env::join_paths(paths)
        .map_err(|err| OpsError::Execution(format!("failed to construct child PATH: {err}")))?;
    Ok(joined.to_string_lossy().into_owned())
}
