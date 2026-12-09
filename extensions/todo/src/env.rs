// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `om-ext-todo` (`oms-ext-todo` and
//! `om-todo`).
//!
//! Architectural invariant:
//! - This module is the **only** file in `extensions/todo/src/` permitted to access `std::env`
//!   (enforced by `scripts/verify-rust-hygiene.mjs`).
//! - In `oms`-supervised mode, runtime knobs come from host-managed declarative `[config]`
//!   (`LiveExtensionConfig`). `OMACHINE_TODO_*` env vars apply strictly as standalone/sidecar
//!   fallbacks when no host config snapshot is present (`revision == 0`).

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

use crate::config::TodoRuntimeConfig;
use crate::contract::{Result, TodoError};

/// Standalone / sidecar O-Machine server endpoint URL(s) (comma-separated for failover).
pub const OMACHINE_TODO_ENDPOINT: &str = "OMACHINE_TODO_ENDPOINT";
/// Standalone / sidecar bearer token with `PlaneAccess::EXTENSION`.
pub const OMACHINE_TODO_TOKEN: &str = "OMACHINE_TODO_TOKEN";
/// Standalone / sidecar path to a non-world-readable bearer token file.
pub const OMACHINE_TODO_TOKEN_FILE: &str = "OMACHINE_TODO_TOKEN_FILE";
/// Explicitly permit connecting to non-loopback plaintext `http://`/`ws://`.
pub const OMACHINE_ALLOW_INSECURE_HTTP: &str =
    host::extension::OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP;
/// Standalone / sidecar authoritative `SourceId` bound to the bearer token (default `"ext:todo"`).
pub const OMACHINE_TODO_SOURCE_ID: &str = "OMACHINE_TODO_SOURCE_ID";
/// Standalone / sidecar private data directory holding `todo.db`.
pub const OMACHINE_TODO_DATA_DIR: &str = "OMACHINE_TODO_DATA_DIR";
/// Fallback maximum items allowed per Bot todo list (`1..=50`, default `15`).
pub const OMACHINE_TODO_MAX_ITEMS: &str = "OMACHINE_TODO_MAX_ITEMS";
/// Fallback maximum UTF-8 bytes injected into `<todo_list>` (`512..=16384`, default `4096`).
pub const OMACHINE_TODO_MAX_INJECT_BYTES: &str = "OMACHINE_TODO_MAX_INJECT_BYTES";
/// Fallback archive retention window in days (`1..=365`, default `30`).
pub const OMACHINE_TODO_ARCHIVE_RETENTION_DAYS: &str = "OMACHINE_TODO_ARCHIVE_RETENTION_DAYS";

/// Standalone and fallback environment variable descriptors for `om-ext-todo`.
pub const TODO_ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_TODO_ENDPOINT,
        scope: "todo.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_ENDPOINT>",
        sensitive: false,
        description: "O-Machine HTTP(S) endpoint URL(s) for standalone sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_TODO_TOKEN,
        scope: "todo.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_TOKEN>",
        sensitive: true,
        description: "O-Machine Extension Plane bearer token for standalone sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_TODO_TOKEN_FILE,
        scope: "todo.sidecar",
        default_hint: "<unset>",
        sensitive: false,
        description: "Path to a 0600/0400 file containing the Extension Plane bearer token",
    },
    EnvVarSpec {
        name: OMACHINE_ALLOW_INSECURE_HTTP,
        scope: "todo.sidecar",
        default_hint: "false",
        sensitive: false,
        description: "Explicit opt-in allowing non-loopback plaintext http:// or ws:// endpoints",
    },
    EnvVarSpec {
        name: OMACHINE_TODO_SOURCE_ID,
        scope: "todo.sidecar",
        default_hint: "ext:todo",
        sensitive: false,
        description: "Authoritative SourceId bound to the standalone bearer token",
    },
    EnvVarSpec {
        name: OMACHINE_TODO_DATA_DIR,
        scope: "todo.sidecar",
        default_hint: "~/.o-machine-todo",
        sensitive: false,
        description: "Private 0700 data directory holding todo.db in standalone mode",
    },
    EnvVarSpec {
        name: OMACHINE_TODO_MAX_ITEMS,
        scope: "todo.fallback",
        default_hint: "15",
        sensitive: false,
        description: "Fallback maximum todo items per Bot list (1..=50)",
    },
    EnvVarSpec {
        name: OMACHINE_TODO_MAX_INJECT_BYTES,
        scope: "todo.fallback",
        default_hint: "4096",
        sensitive: false,
        description: "Fallback maximum UTF-8 bytes injected into <todo_list> (512..=16384)",
    },
    EnvVarSpec {
        name: OMACHINE_TODO_ARCHIVE_RETENTION_DAYS,
        scope: "todo.fallback",
        default_hint: "30",
        sensitive: false,
        description: "Fallback archive retention window in days (1..=365)",
    },
];

#[cfg(all(feature = "host", feature = "client"))]
const COMBINED_ENV_SPECS: [EnvVarSpec;
    DAEMON_ENV_SPECS.len() + TODO_ENV_SPECS.len() + CLI_ENV_SPECS.len() - 2] = {
    const fn str_eq(a: &str, b: &str) -> bool {
        let ab = a.as_bytes();
        let bb = b.as_bytes();
        if ab.len() != bb.len() {
            return false;
        }
        let mut i = 0;
        while i < ab.len() {
            if ab[i] != bb[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    let mut out = [EnvVarSpec {
        name: "",
        scope: "",
        default_hint: "",
        sensitive: false,
        description: "",
    }; DAEMON_ENV_SPECS.len() + TODO_ENV_SPECS.len() + CLI_ENV_SPECS.len() - 2];
    let mut idx = 0;
    let mut i = 0;
    while i < DAEMON_ENV_SPECS.len() {
        out[idx] = DAEMON_ENV_SPECS[i];
        idx += 1;
        i += 1;
    }
    let mut j = 0;
    while j < TODO_ENV_SPECS.len() {
        out[idx] = TODO_ENV_SPECS[j];
        idx += 1;
        j += 1;
    }
    let mut k = 0;
    while k < CLI_ENV_SPECS.len() {
        let name = CLI_ENV_SPECS[k].name;
        if !str_eq(name, OMACHINE_ALLOW_INSECURE_HTTP)
            && !str_eq(name, host::extension::OMACHINE_EXT_ID)
        {
            out[idx] = CLI_ENV_SPECS[k];
            idx += 1;
        }
        k += 1;
    }
    out
};

#[cfg(all(feature = "host", not(feature = "client")))]
const HOST_ONLY_ENV_SPECS: [EnvVarSpec; DAEMON_ENV_SPECS.len() + TODO_ENV_SPECS.len()] = {
    let mut out = [EnvVarSpec {
        name: "",
        scope: "",
        default_hint: "",
        sensitive: false,
        description: "",
    }; DAEMON_ENV_SPECS.len() + TODO_ENV_SPECS.len()];
    let mut idx = 0;
    let mut i = 0;
    while i < DAEMON_ENV_SPECS.len() {
        out[idx] = DAEMON_ENV_SPECS[i];
        idx += 1;
        i += 1;
    }
    let mut j = 0;
    while j < TODO_ENV_SPECS.len() {
        out[idx] = TODO_ENV_SPECS[j];
        idx += 1;
        j += 1;
    }
    out
};

/// Authoritative registry of every environment variable read by `om-ext-todo`.
#[cfg(all(feature = "host", feature = "client"))]
pub const ENV_SPECS: &[EnvVarSpec] = &COMBINED_ENV_SPECS;
/// Authoritative registry of every environment variable read by `oms-ext-todo`.
#[cfg(all(feature = "host", not(feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = &HOST_ONLY_ENV_SPECS;
/// Authoritative registry of every environment variable read by `om-todo`.
#[cfg(all(feature = "client", not(feature = "host")))]
pub const ENV_SPECS: &[EnvVarSpec] = CLI_ENV_SPECS;
/// Empty fallback registry when compiled without binary features.
#[cfg(not(any(feature = "host", feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = &[];

/// Pure parser building a fallback [`TodoRuntimeConfig`] from an injectable lookup closure.
pub fn load_fallback_config_from<F>(mut lookup: F) -> Result<TodoRuntimeConfig>
where
    F: FnMut(&str) -> Option<String>,
{
    let mut cfg = TodoRuntimeConfig::default();

    if let Some(raw) = non_empty(&mut lookup, OMACHINE_TODO_MAX_ITEMS) {
        cfg.max_items = raw.parse::<usize>().map_err(|_| {
            TodoError::InvalidArgument(format!(
                "{OMACHINE_TODO_MAX_ITEMS} must be an integer (got '{raw}')"
            ))
        })?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_TODO_MAX_INJECT_BYTES) {
        cfg.max_inject_bytes = raw.parse::<usize>().map_err(|_| {
            TodoError::InvalidArgument(format!(
                "{OMACHINE_TODO_MAX_INJECT_BYTES} must be an integer (got '{raw}')"
            ))
        })?;
    }
    if let Some(raw) = non_empty(&mut lookup, OMACHINE_TODO_ARCHIVE_RETENTION_DAYS) {
        cfg.archive_retention_days = raw.parse::<u32>().map_err(|_| {
            TodoError::InvalidArgument(format!(
                "{OMACHINE_TODO_ARCHIVE_RETENTION_DAYS} must be an integer (got '{raw}')"
            ))
        })?;
    }

    cfg.validate()?;
    Ok(cfg)
}

/// Parses optional `OMACHINE_TODO_*` fallback configuration overrides from the OS environment.
#[cfg(feature = "host")]
pub fn load_fallback_config() -> Result<TodoRuntimeConfig> {
    load_fallback_config_from(|key| std::env::var(key).ok())
}

/// Initializes `RUST_LOG`-aware stderr tracing for `oms-ext-todo`.
#[cfg(feature = "host")]
pub fn init_daemon_tracing() {
    sdk::daemon::init_extension_tracing_from(|key| {
        std::env::var(key)
            .ok()
            .filter(|val| !val.trim().is_empty())
            .or_else(|| (key == "RUST_LOG").then(|| "info".to_owned()))
    });
}

/// Returns `true` when `OMACHINE_EXT_ENDPOINT` and `OMACHINE_EXT_TOKEN` are present in the process
/// environment (indicating `oms`-supervised extension execution).
#[cfg(feature = "host")]
#[must_use]
pub fn has_supervised_env() -> bool {
    std::env::var(host::extension::OMACHINE_EXT_ENDPOINT).is_ok_and(|v| !v.trim().is_empty())
        && std::env::var(host::extension::OMACHINE_EXT_TOKEN).is_ok_and(|v| !v.trim().is_empty())
}

/// Loads the `oms`-supervised runtime environment contract (`OMACHINE_EXT_*`).
#[cfg(feature = "host")]
pub fn try_load_supervised_env() -> std::result::Result<ExtensionRuntimeEnv, String> {
    sdk::daemon::load_daemon_env_from(|key| std::env::var(key).ok())
}

/// Resolves the default standalone data directory (`$HOME/.o-machine-todo` or `./.o-machine-todo`).
#[cfg(feature = "host")]
#[must_use]
pub fn default_data_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|val| !val.is_empty())
    {
        return PathBuf::from(home).join(".o-machine-todo");
    }
    PathBuf::from(".o-machine-todo")
}

/// Detects ANSI color mode for `om-todo` from standard terminal env flags.
#[cfg(feature = "client")]
#[must_use]
pub fn detect_color_mode() -> ColorMode {
    detect_color_mode_from(std::env::var_os(host::env::NO_COLOR).is_some())
}

/// Returns `true` when `OMACHINE_JSON` is truthy (`1`, `true`, `yes`).
#[cfg(feature = "client")]
#[must_use]
pub fn is_json_env_set() -> bool {
    sdk::cli::ExtensionCliTarget::is_json_env_set_from(|key| std::env::var(key).ok())
}

fn non_empty<F>(lookup: &mut F, key: &str) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    lookup(key)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}
