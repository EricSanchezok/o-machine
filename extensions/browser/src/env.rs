// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `om-ext-browser` (`oms-ext-browser`
//! and `om-browser`).
//!
//! Architectural invariant:
//! - This module is the **only** file in `extensions/browser/src/` permitted to access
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

/// Standalone / Sidecar O-Machine server endpoint URL(s) (comma-separated for failover).
pub const OMACHINE_BROWSER_ENDPOINT: &str = "OMACHINE_BROWSER_ENDPOINT";
/// Standalone / Sidecar bearer token with `planes.extension = true`.
pub const OMACHINE_BROWSER_TOKEN: &str = "OMACHINE_BROWSER_TOKEN";
/// Standalone / Sidecar path to a non-world-readable bearer token secret file (Docker/K8s/systemd).
pub const OMACHINE_BROWSER_TOKEN_FILE: &str = "OMACHINE_BROWSER_TOKEN_FILE";
/// Explicitly permit connecting to non-loopback plaintext `http://`/`ws://` (e.g. Docker bridge).
pub const OMACHINE_ALLOW_INSECURE_HTTP: &str =
    host::extension::OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP;
/// Standalone / Sidecar authoritative `SourceId` bound to the bearer token (e.g. `"ext:browser"`).
pub const OMACHINE_BROWSER_SOURCE_ID: &str = "OMACHINE_BROWSER_SOURCE_ID";
/// Capability group name registered by `oms-ext-browser` (default `"browser"`).
pub const OMACHINE_BROWSER_GROUP: &str = "OMACHINE_BROWSER_GROUP";
/// Optional Control Plane namespace override for `oms-ext-browser` or target namespace for `om-browser`.
pub const OMACHINE_BROWSER_CONTROL_NAMESPACE: &str = "OMACHINE_BROWSER_CONTROL_NAMESPACE";
/// Optional Foreground `Zone 0B` claim override.
pub const OMACHINE_BROWSER_CLAIM: &str = "OMACHINE_BROWSER_CLAIM";
/// Root persistent data directory (`BrowserLayout` root; default `"/var/lib/om-browser"`).
pub const OMACHINE_BROWSER_DATA_DIR: &str = "OMACHINE_BROWSER_DATA_DIR";
/// Optional path to a `0400`/`0600` 32-byte master encryption key file (Docker secret or host key).
pub const OMACHINE_BROWSER_MASTER_KEY_FILE: &str = "OMACHINE_BROWSER_MASTER_KEY_FILE";
/// Path or executable name for the pinned `pinchtab` binary (default `"pinchtab"`).
pub const OMACHINE_BROWSER_PINCHTAB_BIN: &str = "OMACHINE_BROWSER_PINCHTAB_BIN";
/// Optional explicit Chromium/Chrome binary path forwarded to `PinchTab`.
pub const OMACHINE_BROWSER_CHROME_BIN: &str = "OMACHINE_BROWSER_CHROME_BIN";
/// Optional external CDP WebSocket URL for attach mode.
pub const OMACHINE_BROWSER_ATTACH_CDP: &str = "OMACHINE_BROWSER_ATTACH_CDP";
/// Enable gated `inspect(kind="eval")` JavaScript evaluation (default `false`).
pub const OMACHINE_BROWSER_ALLOW_EVAL: &str = "OMACHINE_BROWSER_ALLOW_EVAL";
/// Enable `PinchTab` `WS /screencast` capability for future Live View seams (default `false`).
pub const OMACHINE_BROWSER_ALLOW_SCREENCAST: &str = "OMACHINE_BROWSER_ALLOW_SCREENCAST";
/// Comma-separated internal host/port preview allowlist (e.g. `"oms-workspace:3000-9999"`).
pub const OMACHINE_BROWSER_ALLOW_INTERNAL_HOSTS: &str = "OMACHINE_BROWSER_ALLOW_INTERNAL_HOSTS";
/// Stealth level (`light`, `full`, `none`; default `light`).
pub const OMACHINE_BROWSER_STEALTH_LEVEL: &str = "OMACHINE_BROWSER_STEALTH_LEVEL";
/// Pass `--no-sandbox` to Chromium inside unprivileged containers without user namespaces.
pub const OMACHINE_BROWSER_CHROMIUM_NO_SANDBOX: &str = "OMACHINE_BROWSER_CHROMIUM_NO_SANDBOX";
/// Idle timeout before stopping an empty shared ephemeral pool instance (seconds; default `300`).
pub const OMACHINE_BROWSER_POOL_IDLE_SECS: &str = "OMACHINE_BROWSER_POOL_IDLE_SECS";
/// Idle timeout before hibernating an idle persistent profile instance (seconds; default `600`).
pub const OMACHINE_BROWSER_PROFILE_IDLE_SECS: &str = "OMACHINE_BROWSER_PROFILE_IDLE_SECS";

/// Authoritative environment variable descriptors for `om-ext-browser`.
pub const ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_BROWSER_ENDPOINT,
        scope: "browser.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_ENDPOINT>",
        sensitive: false,
        description: "O-Machine HTTP(S) endpoint URL(s) for standalone browser sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_TOKEN,
        scope: "browser.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_TOKEN>",
        sensitive: true,
        description: "Bearer token with Extension Plane permission for standalone browser sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_TOKEN_FILE,
        scope: "browser.sidecar",
        default_hint: "<unset>",
        sensitive: false,
        description: "Path to non-world-readable bearer token file (e.g. /run/secrets/browser_token)",
    },
    EnvVarSpec {
        name: OMACHINE_ALLOW_INSECURE_HTTP,
        scope: "browser.sidecar",
        default_hint: "false",
        sensitive: false,
        description: "Permit plaintext http:// or ws:// to non-loopback endpoints (e.g. Docker bridge)",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_SOURCE_ID,
        scope: "browser.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_SOURCE_ID>",
        sensitive: false,
        description: "Authoritative SourceId bound to the browser sidecar token (e.g. ext:browser)",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_GROUP,
        scope: "browser.sidecar",
        default_hint: "browser",
        sensitive: false,
        description: "Capability group name registered on Extension Plane",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_CONTROL_NAMESPACE,
        scope: "browser.control",
        default_hint: "<derived from ext:<id>, or 'browser'>",
        sensitive: false,
        description: "Control Plane namespace registered by oms-ext-browser or targeted by om-browser",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_CLAIM,
        scope: "browser.sidecar",
        default_hint: "<auto-generated>",
        sensitive: false,
        description: "Optional Foreground Zone 0B capability claim override",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_DATA_DIR,
        scope: "browser.sidecar",
        default_hint: "/var/lib/om-browser (or OMACHINE_EXT_DATA_DIR)",
        sensitive: false,
        description: "Root 0700 directory for master key, credential vault, profiles, and PinchTab state",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_MASTER_KEY_FILE,
        scope: "browser.sidecar",
        default_hint: "<data-dir>/master.key",
        sensitive: false,
        description: "Path to 0400/0600 32-byte master key file deriving vault and PinchTab state keys",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_PINCHTAB_BIN,
        scope: "browser.sidecar",
        default_hint: "pinchtab",
        sensitive: false,
        description: "Path or executable name for pinned pinchtab server binary",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_CHROME_BIN,
        scope: "browser.sidecar",
        default_hint: "<auto-detected>",
        sensitive: false,
        description: "Optional explicit Chromium/Chrome binary path forwarded to PinchTab",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_ATTACH_CDP,
        scope: "browser.sidecar",
        default_hint: "<unset>",
        sensitive: false,
        description: "Optional external CDP WebSocket URL for local Chrome attach mode",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_ALLOW_EVAL,
        scope: "browser.sidecar",
        default_hint: "false",
        sensitive: false,
        description: "Enable gated inspect(kind='eval') JavaScript evaluation",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_ALLOW_SCREENCAST,
        scope: "browser.sidecar",
        default_hint: "false",
        sensitive: false,
        description: "Enable PinchTab WS /screencast frame streaming endpoint",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_ALLOW_INTERNAL_HOSTS,
        scope: "browser.sidecar",
        default_hint: "<empty>",
        sensitive: false,
        description: "Comma-separated internal preview host[:port[-port]] allowlist (never permits oms)",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_STEALTH_LEVEL,
        scope: "browser.sidecar",
        default_hint: "light",
        sensitive: false,
        description: "Chromium stealth posture (light, full, or none)",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_CHROMIUM_NO_SANDBOX,
        scope: "browser.sidecar",
        default_hint: "false",
        sensitive: false,
        description: "Pass --no-sandbox to Chromium inside unprivileged containers without userns",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_POOL_IDLE_SECS,
        scope: "browser.sidecar",
        default_hint: "300",
        sensitive: false,
        description: "Idle timeout before stopping an empty shared ephemeral browser pool instance",
    },
    EnvVarSpec {
        name: OMACHINE_BROWSER_PROFILE_IDLE_SECS,
        scope: "browser.sidecar",
        default_hint: "600",
        sensitive: false,
        description: "Idle timeout before hibernating an idle persistent profile Chrome instance",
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
pub fn try_load_supervised_env() -> Option<ExtensionRuntimeEnv> {
    if !has_supervised_env() {
        return None;
    }
    sdk::daemon::load_daemon_env_from(|key| std::env::var(key).ok()).ok()
}

/// Initializes structured daemon tracing for `oms-ext-browser`.
#[cfg(feature = "host")]
pub fn init_daemon_tracing() {
    sdk::daemon::init_extension_tracing_from(|key| std::env::var(key).ok());
}

/// Resolves the default persistent data directory when `--data-dir` and `OMACHINE_EXT_DATA_DIR` are unset.
#[cfg(feature = "host")]
#[must_use]
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(OMACHINE_BROWSER_DATA_DIR)
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os(host::extension::OMACHINE_EXT_DATA_DIR)
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    std::env::temp_dir().join("om-browser")
}

/// Resolves an executable name against the process `PATH` environment variable.
#[cfg(feature = "host")]
#[must_use]
pub fn find_binary_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

/// Returns `true` when the O-Machine CLI JSON output environment variable is active.
#[cfg(feature = "client")]
#[must_use]
pub fn is_json_env_set() -> bool {
    std::env::var(OMACHINE_CLI_ENV_JSON)
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Detects terminal color preference for `om-browser` CLI output.
#[cfg(feature = "client")]
#[must_use]
pub fn detect_cli_color_mode() -> ColorMode {
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    detect_color_mode_from(no_color)
}
