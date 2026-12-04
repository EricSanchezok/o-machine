// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `om-ext-mcp` (`oms-ext-mcp` and `om-mcp`).
//!
//! Architectural invariant:
//! - This module is the **only** file in `extensions/mcp/src/` permitted to access `std::env`
//!   (enforced by `scripts/verify-rust-hygiene.mjs`), delegating all parsing and tracing logic to
//!   [`ext_sdk`] and [`host`].

#[cfg(feature = "host")]
use std::collections::BTreeMap;

#[cfg(feature = "client")]
pub use ext_sdk::cli::CLI_ENV_SPECS;
#[cfg(feature = "host")]
pub use ext_sdk::daemon::{DAEMON_ENV_SPECS, ExtensionRuntimeEnv};
pub use host::env::EnvVarSpec;
#[cfg(feature = "client")]
pub use host::extension::{
    OMACHINE_CLI_ENV_ENDPOINT, OMACHINE_CLI_ENV_JSON, OMACHINE_CLI_ENV_MACHINE,
    OMACHINE_CLI_ENV_MACHINE_ID, OMACHINE_CLI_ENV_TOKEN,
};
#[cfg(feature = "host")]
use host::extension::{OMACHINE_ENV_PREFIX, SAFE_CHILD_BASELINE_ENV_KEYS};
#[cfg(feature = "client")]
use host::theme::{ColorMode, detect_color_mode_from};

#[cfg(feature = "host")]
use crate::contract::{McpError, Result};
#[cfg(feature = "host")]
use crate::vault::McpEnvSnapshot;

#[cfg(all(feature = "host", feature = "client"))]
const COMBINED_ENV_SPECS: [EnvVarSpec; DAEMON_ENV_SPECS.len() + CLI_ENV_SPECS.len()] = {
    let mut out = [DAEMON_ENV_SPECS[0]; DAEMON_ENV_SPECS.len() + CLI_ENV_SPECS.len()];
    let mut i = 0;
    while i < DAEMON_ENV_SPECS.len() {
        out[i] = DAEMON_ENV_SPECS[i];
        i += 1;
    }
    let mut j = 0;
    while j < CLI_ENV_SPECS.len() {
        out[DAEMON_ENV_SPECS.len() + j] = CLI_ENV_SPECS[j];
        j += 1;
    }
    out
};

/// Authoritative registry of every environment variable read by `om-ext-mcp` binaries.
#[cfg(all(feature = "host", feature = "client"))]
pub const ENV_SPECS: &[EnvVarSpec] = &COMBINED_ENV_SPECS;
/// Authoritative registry of every environment variable read by `oms-ext-mcp`.
#[cfg(all(feature = "host", not(feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = DAEMON_ENV_SPECS;
/// Authoritative registry of every environment variable read by `om-mcp`.
#[cfg(all(feature = "client", not(feature = "host")))]
pub const ENV_SPECS: &[EnvVarSpec] = CLI_ENV_SPECS;
/// Empty fallback registry when compiled without binary features.
#[cfg(not(any(feature = "host", feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = &[];

/// Host-injected runtime environment and sanitized stdio child-process snapshot for `oms-ext-mcp`.
#[cfg(feature = "host")]
#[derive(Debug)]
pub struct McpDaemonRuntimeEnv {
    /// Validated `OMACHINE_EXT_*` runtime variables loaded via [`ext_sdk::daemon`].
    pub runtime: ExtensionRuntimeEnv,
    /// Sandboxed child-process baseline + placeholder lookup snapshot (zeroized on drop).
    pub snapshot: McpEnvSnapshot,
}

/// Initializes `RUST_LOG`-aware stderr tracing for `oms-ext-mcp` via [`ext_sdk::daemon`].
#[cfg(feature = "host")]
pub fn init_daemon_tracing() {
    ext_sdk::daemon::init_extension_tracing_from(|key| std::env::var(key).ok());
}

/// Reads and validates the `OMACHINE_EXT_*` environment variables injected by `oms` `ExtensionHost`
/// alongside a sanitized [`McpEnvSnapshot`] excluding `OMACHINE_*` and forbidden credential/linker vars.
#[cfg(feature = "host")]
pub fn load_extension_runtime_env() -> Result<McpDaemonRuntimeEnv> {
    let runtime = ext_sdk::daemon::load_daemon_env_from(|key| std::env::var(key).ok())
        .map_err(McpError::InvalidArgument)?;

    let mut baseline = BTreeMap::new();
    let mut placeholder_vars = BTreeMap::new();
    for (key, value) in std::env::vars() {
        if key.starts_with(OMACHINE_ENV_PREFIX) || proto::extension::is_forbidden_pass_env_key(&key)
        {
            continue;
        }
        if SAFE_CHILD_BASELINE_ENV_KEYS.contains(&key.as_str()) {
            baseline.insert(key.clone(), value.clone());
        }
        placeholder_vars.insert(key, value);
    }

    Ok(McpDaemonRuntimeEnv {
        runtime,
        snapshot: McpEnvSnapshot::new(baseline, placeholder_vars),
    })
}

/// Auto-detects [`ColorMode`] for `om-mcp` from `stdout` TTY state and `NO_COLOR`.
#[cfg(feature = "client")]
#[must_use]
pub fn detect_color_mode() -> ColorMode {
    detect_color_mode_from(std::env::var_os(host::env::NO_COLOR).is_some())
}

/// Returns `true` when `om` propagated `OMACHINE_JSON=1` (or `"true"` / `"yes"`).
#[cfg(feature = "client")]
#[must_use]
pub fn is_json_env_set() -> bool {
    ext_sdk::cli::ExtensionCliTarget::is_json_env_set_from(|key| std::env::var(key).ok())
}
