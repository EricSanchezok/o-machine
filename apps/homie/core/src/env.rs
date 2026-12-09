// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Authoritative environment variable registry (`OMACHINE_HOMIE_*` and shared `OMACHINE_*`
//! overrides) for `apps/homie`.

use std::path::PathBuf;

/// Root data directory for Homie settings, paired machine profiles, and `0600` tokens.
pub const OMACHINE_HOMIE_DIR: &str = "OMACHINE_HOMIE_DIR";
/// Optional explicit path to the bundled `oms-ext-workspace` sidecar binary.
pub const OMACHINE_HOMIE_WORKSPACE_BIN: &str = "OMACHINE_HOMIE_WORKSPACE_BIN";
/// Tracing filter override for Homie's desktop host logs (e.g. `info`, `debug`).
pub const OMACHINE_HOMIE_LOG_LEVEL: &str = "OMACHINE_HOMIE_LOG_LEVEL";
/// Optional endpoint override (`http://` or `https://`) for direct server connection.
pub const OMACHINE_ENDPOINT: &str = "OMACHINE_ENDPOINT";
/// Optional bearer token override for direct server connection.
pub const OMACHINE_TOKEN: &str = "OMACHINE_TOKEN";
/// Explicit opt-in allowing non-loopback plaintext `http://`/`ws://` endpoints.
pub const OMACHINE_ALLOW_INSECURE_HTTP: &str = "OMACHINE_ALLOW_INSECURE_HTTP";

/// Default directory name inside the user's home directory (`~/.o-machine-homie`).
pub const DEFAULT_HOMIE_DIR_NAME: &str = ".o-machine-homie";

/// Metadata descriptor for one supported environment variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvVarSpec {
    /// Canonical `OMACHINE_*` environment variable name.
    pub name: &'static str,
    /// Human-readable summary of the variable's effect.
    pub description: &'static str,
    /// Whether values must be redacted from diagnostics and logs.
    pub secret: bool,
}

/// Authoritative list of environment variables inspected by `apps/homie`.
pub const ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_HOMIE_DIR,
        description: "Root directory for Homie settings, paired machine profiles, and 0600 tokens (default: ~/.o-machine-homie)",
        secret: false,
    },
    EnvVarSpec {
        name: OMACHINE_HOMIE_WORKSPACE_BIN,
        description: "Override path to the optional bundled oms-ext-workspace sidecar binary",
        secret: false,
    },
    EnvVarSpec {
        name: OMACHINE_HOMIE_LOG_LEVEL,
        description: "Diagnostic tracing filter level for Homie (e.g. info, debug)",
        secret: false,
    },
    EnvVarSpec {
        name: OMACHINE_ENDPOINT,
        description: "Optional O-Machine server endpoint override",
        secret: false,
    },
    EnvVarSpec {
        name: OMACHINE_TOKEN,
        description: "Optional O-Machine bearer token override",
        secret: true,
    },
    EnvVarSpec {
        name: OMACHINE_ALLOW_INSECURE_HTTP,
        description: "Allow non-loopback plaintext http:// or ws:// server endpoints (1/true)",
        secret: false,
    },
];

/// Snapshot of resolved non-secret environment configuration for `apps/homie`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHomieEnv {
    /// Resolved Homie local data directory.
    pub homie_dir: PathBuf,
    /// Optional explicit path to `oms-ext-workspace`.
    pub workspace_bin: Option<PathBuf>,
    /// Optional log filter override.
    pub log_level: Option<String>,
    /// Optional server endpoint override.
    pub endpoint: Option<String>,
    /// Whether `OMACHINE_TOKEN` is populated (secret value stays out of debug snapshots).
    pub has_token_override: bool,
    /// Whether non-loopback insecure HTTP is explicitly enabled.
    pub allow_insecure_http: bool,
}

/// Computes the default Homie local data directory (`~/.o-machine-homie`) from an injectable
/// environment lookup closure.
pub fn default_homie_dir(lookup: &impl Fn(&str) -> Option<String>) -> PathBuf {
    if let Some(dir) = non_empty(lookup(OMACHINE_HOMIE_DIR)) {
        return PathBuf::from(dir);
    }
    if let Some(home) = non_empty(lookup("HOME")).or_else(|| non_empty(lookup("USERPROFILE"))) {
        return PathBuf::from(home).join(DEFAULT_HOMIE_DIR_NAME);
    }
    PathBuf::from(DEFAULT_HOMIE_DIR_NAME)
}

/// Resolves Homie environment settings from an injectable lookup closure (pure & unit-testable).
pub fn resolve_env_from(lookup: impl Fn(&str) -> Option<String>) -> ResolvedHomieEnv {
    let homie_dir = default_homie_dir(&lookup);
    let workspace_bin = non_empty(lookup(OMACHINE_HOMIE_WORKSPACE_BIN)).map(PathBuf::from);
    let log_level = non_empty(lookup(OMACHINE_HOMIE_LOG_LEVEL));
    let endpoint = non_empty(lookup(OMACHINE_ENDPOINT));
    let has_token_override = non_empty(lookup(OMACHINE_TOKEN)).is_some();
    let allow_insecure_http = parse_truthy(lookup(OMACHINE_ALLOW_INSECURE_HTTP).as_deref());

    ResolvedHomieEnv {
        homie_dir,
        workspace_bin,
        log_level,
        endpoint,
        has_token_override,
        allow_insecure_http,
    }
}

/// Resolves Homie environment settings from the active OS process environment.
pub fn resolve_process_env() -> ResolvedHomieEnv {
    resolve_env_from(|key| std::env::var(key).ok())
}

fn non_empty(raw: Option<String>) -> Option<String> {
    raw.and_then(|v| {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    })
}

fn parse_truthy(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}
