// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `om-ext-embodied` (`oms-ext-embodied`
//! and `om-embodied`).
//!
//! Architectural invariant:
//! - This module is the **only** file in `extensions/embodied/src/` permitted to access
//!   `std::env` (enforced deterministically by `scripts/verify-rust-hygiene.mjs`).

#[cfg(feature = "host")]
use std::path::PathBuf;

pub use host::env::EnvVarSpec;
#[cfg(feature = "client")]
pub use host::extension::{
    OMACHINE_CLI_ENV_ENDPOINT, OMACHINE_CLI_ENV_JSON, OMACHINE_CLI_ENV_MACHINE,
    OMACHINE_CLI_ENV_MACHINE_ID, OMACHINE_CLI_ENV_TOKEN,
};
#[cfg(feature = "client")]
use host::theme::{ColorMode, detect_color_mode_from};
#[cfg(feature = "client")]
pub use sdk::cli::CLI_ENV_SPECS;
#[cfg(feature = "host")]
pub use sdk::daemon::{DAEMON_ENV_SPECS, ExtensionRuntimeEnv};

#[cfg(feature = "host")]
use crate::config::EmbodiedRuntimeConfig;
#[cfg(feature = "host")]
use crate::contract::Result;

/// Standalone / Sidecar O-Machine server endpoint URL(s) (comma-separated for failover).
pub const OMACHINE_EMBODIED_ENDPOINT: &str = "OMACHINE_EMBODIED_ENDPOINT";
/// Standalone / Sidecar bearer token with `planes.extension = true`.
pub const OMACHINE_EMBODIED_TOKEN: &str = "OMACHINE_EMBODIED_TOKEN";
/// Standalone / Sidecar path to a non-world-readable bearer token secret file.
pub const OMACHINE_EMBODIED_TOKEN_FILE: &str = "OMACHINE_EMBODIED_TOKEN_FILE";
/// Explicitly permit connecting to non-loopback plaintext `http://`/`ws://`.
pub const OMACHINE_ALLOW_INSECURE_HTTP: &str =
    host::extension::OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP;
/// Standalone / Sidecar authoritative `SourceId` bound to the bearer token (default `"ext:embodied"`).
pub const OMACHINE_EMBODIED_SOURCE_ID: &str = "OMACHINE_EMBODIED_SOURCE_ID";
/// Optional Control Plane namespace override for multi-instance nodes & `om-embodied --namespace` (default `"embodied"`).
pub const OMACHINE_EMBODIED_CONTROL_NAMESPACE: &str = "OMACHINE_EMBODIED_CONTROL_NAMESPACE";
/// Root `0700` persistent data directory (`EmbodiedLayout` root holding `master.key` & `embodied.vault`).
pub const OMACHINE_EMBODIED_DATA_DIR: &str = "OMACHINE_EMBODIED_DATA_DIR";
/// Optional explicit path to a `0400`/`0600` 32-byte master encryption key file.
pub const OMACHINE_EMBODIED_MASTER_KEY_FILE: &str = "OMACHINE_EMBODIED_MASTER_KEY_FILE";
/// Standalone / fallback Reverse-WS bind address (e.g. `"127.0.0.1:9470"`, `"127.0.0.1:0"`, or `""`).
pub const OMACHINE_EMBODIED_WS_LISTEN: &str = "OMACHINE_EMBODIED_WS_LISTEN";
/// Standalone / fallback Body disconnect grace window (seconds).
pub const OMACHINE_EMBODIED_DISCONNECT_GRACE_SECS: &str = "OMACHINE_EMBODIED_DISCONNECT_GRACE_SECS";
/// Standalone / fallback operator safety-unlock enforcement override (`true`/`false`).
pub const OMACHINE_EMBODIED_FORCE_SAFETY_UNLOCK: &str = "OMACHINE_EMBODIED_FORCE_SAFETY_UNLOCK";

/// Authoritative environment variable descriptors for `om-ext-embodied`.
pub const ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_EMBODIED_ENDPOINT,
        scope: "embodied.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_ENDPOINT>",
        sensitive: false,
        description: "O-Machine HTTP(S) endpoint URL(s) for standalone/edge sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_EMBODIED_TOKEN,
        scope: "embodied.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_TOKEN>",
        sensitive: true,
        description: "Bearer token with Extension Plane access for standalone/edge sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_EMBODIED_TOKEN_FILE,
        scope: "embodied.sidecar",
        default_hint: "<unset>",
        sensitive: false,
        description: "Path to a non-world-readable bearer token file (e.g. /run/secrets/embodied_token)",
    },
    EnvVarSpec {
        name: OMACHINE_ALLOW_INSECURE_HTTP,
        scope: "embodied.sidecar",
        default_hint: "false",
        sensitive: false,
        description: "Permit plaintext http:// or ws:// to non-loopback O-Machine endpoints",
    },
    EnvVarSpec {
        name: OMACHINE_EMBODIED_SOURCE_ID,
        scope: "embodied.sidecar",
        default_hint: "ext:embodied",
        sensitive: false,
        description: "Authoritative SourceId bound to the extension token",
    },
    EnvVarSpec {
        name: OMACHINE_EMBODIED_CONTROL_NAMESPACE,
        scope: "embodied",
        default_hint: "embodied",
        sensitive: false,
        description: "Control Plane namespace override for multi-instance embodied nodes and om-embodied CLI",
    },
    EnvVarSpec {
        name: OMACHINE_EMBODIED_DATA_DIR,
        scope: "embodied.sidecar",
        default_hint: "<temp>/om-embodied (or OMACHINE_EXT_DATA_DIR)",
        sensitive: false,
        description: "Root 0700 directory for master.key and embodied.vault",
    },
    EnvVarSpec {
        name: OMACHINE_EMBODIED_MASTER_KEY_FILE,
        scope: "embodied.sidecar",
        default_hint: "<data-dir>/master.key",
        sensitive: false,
        description: "Optional explicit path to 0400/0600 32-byte master encryption key file",
    },
    EnvVarSpec {
        name: OMACHINE_EMBODIED_WS_LISTEN,
        scope: "embodied.sidecar",
        default_hint: "127.0.0.1:9470",
        sensitive: false,
        description: "Reverse-WS listen socket address for external Body Adapters (empty disables)",
    },
    EnvVarSpec {
        name: OMACHINE_EMBODIED_DISCONNECT_GRACE_SECS,
        scope: "embodied.sidecar",
        default_hint: "300",
        sensitive: false,
        description: "Disconnect grace window in seconds retaining a Body's dynamic CapabilityGroup",
    },
    EnvVarSpec {
        name: OMACHINE_EMBODIED_FORCE_SAFETY_UNLOCK,
        scope: "embodied.sidecar",
        default_hint: "false",
        sensitive: false,
        description: "Force require_safety_unlock = true across all Bodies regardless of handshake",
    },
];

/// Returns `true` when `oms ExtensionHost` injected `OMACHINE_EXT_*` runtime variables.
#[cfg(feature = "host")]
#[must_use]
pub fn has_supervised_env() -> bool {
    std::env::var(host::extension::OMACHINE_EXT_ENDPOINT).is_ok_and(|v| !v.trim().is_empty())
}

/// Loads `oms ExtensionHost`-injected `OMACHINE_EXT_*` runtime variables when present.
#[cfg(feature = "host")]
pub fn try_load_supervised_env() -> std::result::Result<ExtensionRuntimeEnv, String> {
    sdk::daemon::load_daemon_env_from(|key| std::env::var(key).ok())
}

/// Initializes structured daemon tracing for `oms-ext-embodied`.
#[cfg(feature = "host")]
pub fn init_daemon_tracing() {
    sdk::daemon::init_extension_tracing_from(|key| std::env::var(key).ok());
}

/// Returns all currently set host `OMACHINE_*` and forbidden loader/credential environment variable
/// keys that must be scrubbed before launching a supervised `stdio` Body child process.
#[cfg(feature = "host")]
#[must_use]
pub fn host_scrubbed_child_env_keys() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|key| {
            key.starts_with(host::extension::OMACHINE_ENV_PREFIX)
                || proto::extension::is_forbidden_pass_env_key(key)
        })
        .collect()
}

/// Resolves the default persistent data directory when `--data-dir` and `OMACHINE_EXT_DATA_DIR` are unset.
#[cfg(feature = "host")]
#[must_use]
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(OMACHINE_EMBODIED_DATA_DIR)
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os(host::extension::OMACHINE_EXT_DATA_DIR)
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    std::env::temp_dir().join("om-embodied")
}

/// Resolves fallback [`EmbodiedRuntimeConfig`] from standalone env overrides before host `[config]`
/// snapshot reconciliation.
#[cfg(feature = "host")]
pub fn load_fallback_config(ws_listen_override: Option<&str>) -> Result<EmbodiedRuntimeConfig> {
    let mut cfg = EmbodiedRuntimeConfig::default();

    if let Some(override_addr) = ws_listen_override {
        let trimmed = override_addr.trim();
        cfg.ws_listen_addr = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
    } else if let Ok(raw) = std::env::var(OMACHINE_EMBODIED_WS_LISTEN) {
        let trimmed = raw.trim();
        cfg.ws_listen_addr = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
    }

    if let Ok(raw) = std::env::var(OMACHINE_EMBODIED_DISCONNECT_GRACE_SECS)
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        cfg.disconnect_grace_secs = secs;
    }

    if let Ok(raw) = std::env::var(OMACHINE_EMBODIED_FORCE_SAFETY_UNLOCK) {
        cfg.force_require_safety_unlock = matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        );
    }

    cfg.validate()?;
    Ok(cfg)
}

/// Returns `true` when the O-Machine CLI JSON output environment variable is active.
#[cfg(feature = "client")]
#[must_use]
pub fn is_json_env_set() -> bool {
    std::env::var(OMACHINE_CLI_ENV_JSON)
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Detects terminal color preference for `om-embodied` CLI output.
#[cfg(feature = "client")]
#[must_use]
pub fn detect_cli_color_mode() -> ColorMode {
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    detect_color_mode_from(no_color)
}

/// Reads an optional secret API key from a caller-specified environment variable name
/// (`--api-key-env`), keeping process-env access centralized in `src/env.rs`.
#[cfg(feature = "client")]
pub fn read_env_secret(var_name: &str) -> crate::contract::Result<String> {
    let val = std::env::var(var_name).map_err(|_| {
        crate::contract::EmbodiedError::InvalidArgument(format!(
            "environment variable '{var_name}' referenced by --api-key-env is not set"
        ))
    })?;
    if val.trim().is_empty() {
        return Err(crate::contract::EmbodiedError::InvalidArgument(format!(
            "environment variable '{var_name}' referenced by --api-key-env is empty"
        )));
    }
    Ok(val)
}
