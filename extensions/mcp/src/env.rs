// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `extensions/mcp` (`oms-ext-mcp` and `om-mcp`).
//!
//! Architectural invariant:
//! - This module is the **only** file in `extensions/mcp/src/` permitted to call `std::env::var*`
//!   (enforced by `scripts/verify-rust-hygiene.mjs`).

#[cfg(feature = "host")]
use std::collections::BTreeMap;
#[cfg(feature = "host")]
use std::path::PathBuf;

#[cfg(feature = "client")]
pub use host::extension::{
    OMACHINE_CLI_ENV_ENDPOINT, OMACHINE_CLI_ENV_JSON, OMACHINE_CLI_ENV_MACHINE,
    OMACHINE_CLI_ENV_MACHINE_ID, OMACHINE_CLI_ENV_TOKEN,
};
#[cfg(feature = "host")]
use host::extension::{
    OMACHINE_EXT_DATA_DIR, OMACHINE_EXT_ENDPOINT, OMACHINE_EXT_ID, OMACHINE_EXT_SOURCE_ID,
    OMACHINE_EXT_TOKEN, OMACHINE_EXT_WORKSPACE_DIR, SAFE_CHILD_BASELINE_ENV_KEYS,
};
#[cfg(feature = "client")]
use host::theme::{ColorMode, is_stdout_tty};

#[cfg(feature = "host")]
use crate::contract::{McpError, Result};
#[cfg(feature = "host")]
use crate::vault::McpEnvSnapshot;

/// Parsed host-injected runtime environment for `oms-ext-mcp`.
#[cfg(feature = "host")]
pub struct ExtensionRuntimeEnv {
    /// Loopback HTTP(S) base URL of the supervising `oms` instance.
    pub endpoint: String,
    /// Ephemeral in-memory least-privilege bearer token minted by `ExtensionHost`.
    pub token: zeroize::Zeroizing<String>,
    /// Canonical extension ID (`"mcp"`).
    pub extension_id: String,
    /// Authoritative `SourceId` (`"ext:mcp"`).
    pub source_id: proto::SourceId,
    /// Private `0700` scratch directory (`<data-dir>/extensions/mcp/data`).
    pub data_dir: PathBuf,
    /// Sandboxed agent workspace directory (`<data-dir>/workspace`).
    pub workspace_dir: PathBuf,
    /// Sandboxed child-process baseline + non-`OMACHINE_*` placeholder lookup snapshot.
    pub snapshot: McpEnvSnapshot,
}

#[cfg(feature = "host")]
impl std::fmt::Debug for ExtensionRuntimeEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionRuntimeEnv")
            .field("endpoint", &self.endpoint)
            .field("token", &"[REDACTED]")
            .field("extension_id", &self.extension_id)
            .field("source_id", &self.source_id)
            .field("data_dir", &self.data_dir)
            .field("workspace_dir", &self.workspace_dir)
            .field("snapshot", &self.snapshot)
            .finish()
    }
}

/// Reads and validates the six `OMACHINE_EXT_*` variables injected by `oms` `ExtensionHost`
/// along with the sandboxed child environment snapshot.
#[cfg(feature = "host")]
pub fn load_extension_runtime_env() -> Result<ExtensionRuntimeEnv> {
    let endpoint = require_env(OMACHINE_EXT_ENDPOINT)?;
    let token = zeroize::Zeroizing::new(require_env(OMACHINE_EXT_TOKEN)?);
    let extension_id = require_env(OMACHINE_EXT_ID)?;
    let raw_source_id = require_env(OMACHINE_EXT_SOURCE_ID)?;
    let source_id = proto::SourceId::new(raw_source_id).map_err(|err| {
        McpError::InvalidArgument(format!("invalid {OMACHINE_EXT_SOURCE_ID}: {err}"))
    })?;
    let data_dir = PathBuf::from(require_env(OMACHINE_EXT_DATA_DIR)?);
    let workspace_dir = PathBuf::from(require_env(OMACHINE_EXT_WORKSPACE_DIR)?);

    let mut baseline = BTreeMap::new();
    let mut placeholder_vars = BTreeMap::new();
    for (key, value) in std::env::vars() {
        if key.starts_with("OMACHINE_") {
            continue;
        }
        if SAFE_CHILD_BASELINE_ENV_KEYS.contains(&key.as_str()) {
            baseline.insert(key.clone(), value.clone());
        }
        placeholder_vars.insert(key, value);
    }

    Ok(ExtensionRuntimeEnv {
        endpoint,
        token,
        extension_id,
        source_id,
        data_dir,
        workspace_dir,
        snapshot: McpEnvSnapshot::new(baseline, placeholder_vars),
    })
}

#[cfg(feature = "host")]
fn require_env(name: &str) -> Result<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            McpError::InvalidArgument(format!(
                "missing required extension environment variable '{name}' (must be launched by oms ExtensionHost)"
            ))
        })
}

/// Auto-detects [`ColorMode`] for `om-mcp` from `stdout` TTY state and `NO_COLOR`.
#[cfg(feature = "client")]
#[must_use]
pub fn detect_color_mode() -> ColorMode {
    let no_color = std::env::var_os(host::env::NO_COLOR).is_some();
    ColorMode::resolve(is_stdout_tty(), no_color)
}

/// Returns `true` when `om` propagated `OMACHINE_JSON=1` (or `"true"`).
#[cfg(feature = "client")]
#[must_use]
pub fn is_json_env_set() -> bool {
    std::env::var(OMACHINE_CLI_ENV_JSON)
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}
