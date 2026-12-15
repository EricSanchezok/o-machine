// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `om-ext-workspace` (`oms-ext-workspace`
//! and `om-workspace`).
//!
//! Architectural invariant:
//! - This module is the **only** file in `extensions/workspace/src/` permitted to access
//!   `std::env` (enforced by `scripts/verify-rust-hygiene.mjs`).

#[cfg(feature = "host")]
use std::collections::BTreeMap;
#[cfg(feature = "host")]
use std::path::PathBuf;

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
#[cfg(feature = "client")]
pub use sdk::cli::CLI_ENV_SPECS;
#[cfg(feature = "host")]
pub use sdk::daemon::{DAEMON_ENV_SPECS, ExtensionRuntimeEnv};

/// Standalone / Sidecar O-Machine server endpoint URL(s) (comma-separated for failover).
pub const OMACHINE_WORKSPACE_ENDPOINT: &str = "OMACHINE_WORKSPACE_ENDPOINT";
/// Standalone / Sidecar bearer token with `planes.extension = true`.
pub const OMACHINE_WORKSPACE_TOKEN: &str = "OMACHINE_WORKSPACE_TOKEN";
/// Standalone / Sidecar path to a non-world-readable bearer token secret file (Docker/K8s/systemd).
pub const OMACHINE_WORKSPACE_TOKEN_FILE: &str = "OMACHINE_WORKSPACE_TOKEN_FILE";
/// Explicitly permit connecting to non-loopback plaintext `http://`/`ws://` (e.g. private Docker bridge `http://oms:8080`).
pub const OMACHINE_ALLOW_INSECURE_HTTP: &str =
    host::extension::OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP;
/// Standalone / Sidecar authoritative `SourceId` bound to the bearer token (e.g. `"ext:workspace"`).
pub const OMACHINE_WORKSPACE_SOURCE_ID: &str = "OMACHINE_WORKSPACE_SOURCE_ID";
/// Standalone / Sidecar default workspace root directory (`"default"` workspace).
pub const OMACHINE_WORKSPACE_DIR: &str = "OMACHINE_WORKSPACE_DIR";
/// Optional custom capability claim overriding the auto-generated node claim.
pub const OMACHINE_WORKSPACE_CLAIM: &str = "OMACHINE_WORKSPACE_CLAIM";
/// Optional private spool/tmp directory outside user workdirs.
pub const OMACHINE_WORKSPACE_SPOOL_DIR: &str = "OMACHINE_WORKSPACE_SPOOL_DIR";
/// Optional read-only local directory where OMS skills are synced (`$OMACHINE_SKILLS_DIR`).
pub const OMACHINE_WORKSPACE_SKILLS_DIR: &str = "OMACHINE_WORKSPACE_SKILLS_DIR";
/// Optional boolean toggle exposing `install_skill` / `delete_skill` tools (default `true`).
pub const OMACHINE_WORKSPACE_ALLOW_SKILL_WRITE: &str = "OMACHINE_WORKSPACE_ALLOW_SKILL_WRITE";
/// Child process environment variable pointing to the synced read-only skills directory.
pub use proto::skill::OMACHINE_SKILLS_DIR;
/// Optional OS sandbox mode (`auto`, `strict`, `none`; default `auto`).
pub const OMACHINE_WORKSPACE_SANDBOX: &str = "OMACHINE_WORKSPACE_SANDBOX";
/// Optional package-registry mirror policy (`auto`, `global`, `cn`; default `auto`).
pub const OMACHINE_WORKSPACE_MIRROR: &str = "OMACHINE_WORKSPACE_MIRROR";
/// Optional comma-separated non-secret environment variable names passed through to child commands.
pub const OMACHINE_WORKSPACE_PASS_ENV: &str = "OMACHINE_WORKSPACE_PASS_ENV";
/// Optional Control Plane namespace override for `oms-ext-workspace` or target namespace for `om-workspace`.
pub const OMACHINE_WORKSPACE_CONTROL_NAMESPACE: &str = "OMACHINE_WORKSPACE_CONTROL_NAMESPACE";
/// Per-process `0600` Unix Domain Socket path injected into Unix Bot `exec` children for `om-call`.
pub const OMACHINE_CALL_SOCKET: &str = "OMACHINE_CALL_SOCKET";
/// Ephemeral loopback TCP address injected into Windows Bot `exec` children for `om-call`.
pub const OMACHINE_CALL_URL: &str = "OMACHINE_CALL_URL";
/// Per-process ephemeral 256-bit secret injected into Windows Bot `exec` children for `om-call`.
pub const OMACHINE_CALL_TOKEN: &str = "OMACHINE_CALL_TOKEN";
/// Optional path override to the `oms-ext-workspace` / `om-call` executable materialized onto child `PATH`.
pub const OMACHINE_WORKSPACE_CALL_BIN: &str = "OMACHINE_WORKSPACE_CALL_BIN";

/// Non-secret package registry and mirror environment variables forwarded automatically to child
/// workspace commands alongside [`SAFE_CHILD_BASELINE_ENV_KEYS`] (subject to the same secret and
/// linker denylist checks).
#[cfg(feature = "host")]
pub const SAFE_WORKSPACE_PACKAGE_ENV_KEYS: &[&str] = &[
    "UV_DEFAULT_INDEX",
    "UV_INDEX_URL",
    "UV_EXTRA_INDEX_URL",
    "UV_PYTHON_PREFERENCE",
    "UV_PYTHON_INSTALL_MIRROR",
    "PIP_INDEX_URL",
    "PIP_TRUSTED_HOST",
    "NPM_CONFIG_REGISTRY",
    "GOPROXY",
    "RUSTUP_DIST_SERVER",
    "RUSTUP_UPDATE_ROOT",
    "CARGO_REGISTRIES_CRATES_IO_PROTOCOL",
    "HF_ENDPOINT",
];

const WORKSPACE_CONTROL_NAMESPACE_ENV_SPEC: EnvVarSpec = EnvVarSpec {
    name: OMACHINE_WORKSPACE_CONTROL_NAMESPACE,
    scope: "workspace.control",
    default_hint: "<derived from ext:<id>, or 'workspace'>",
    sensitive: false,
    description: "Control Plane namespace registered by oms-ext-workspace or targeted by om-workspace",
};

/// Standalone workspace sidecar environment variable descriptors.
pub const WORKSPACE_ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_ENDPOINT,
        scope: "workspace.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_ENDPOINT>",
        sensitive: false,
        description: "O-Machine HTTP(S) endpoint URL(s) for standalone sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_TOKEN,
        scope: "workspace.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_TOKEN>",
        sensitive: true,
        description: "Bearer token with Extension Plane permission for standalone sidecar mode",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_TOKEN_FILE,
        scope: "workspace.sidecar",
        default_hint: "<unset>",
        sensitive: false,
        description: "Path to non-world-readable bearer token file (e.g. /run/secrets/workspace_token)",
    },
    EnvVarSpec {
        name: OMACHINE_ALLOW_INSECURE_HTTP,
        scope: "workspace.sidecar",
        default_hint: "false",
        sensitive: false,
        description: "Permit plaintext http:// or ws:// to non-loopback endpoints (e.g. private Docker bridge)",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_SOURCE_ID,
        scope: "workspace.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_SOURCE_ID>",
        sensitive: false,
        description: "Authoritative SourceId bound to the sidecar token (e.g. 'ext:workspace')",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_DIR,
        scope: "workspace.sidecar",
        default_hint: "<unset; falls back to OMACHINE_EXT_WORKSPACE_DIR>",
        sensitive: false,
        description: "Default logical workspace ('default') root directory confined by this node",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_CLAIM,
        scope: "workspace.sidecar",
        default_hint: "<auto-generated>",
        sensitive: false,
        description: "Optional custom capability claim describing this workspace node",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_SPOOL_DIR,
        scope: "workspace.sidecar",
        default_hint: "<XDG state/cache or HOME/.cache>/om-ext-workspace/spools",
        sensitive: false,
        description: "Private temporary directory for bounded process log spools",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_SKILLS_DIR,
        scope: "workspace.sidecar",
        default_hint: "<XDG state/cache or HOME/.cache>/om-ext-workspace/skills",
        sensitive: false,
        description: "Read-only directory where OMS skills are synced and exposed as $OMACHINE_SKILLS_DIR",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_ALLOW_SKILL_WRITE,
        scope: "workspace.sidecar",
        default_hint: "true",
        sensitive: false,
        description: "Expose install_skill/delete_skill tools (set false for read-only workspace sidecars without 'skills' syscall)",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_SANDBOX,
        scope: "workspace.sidecar",
        default_hint: "auto",
        sensitive: false,
        description: "OS sandbox mode ('auto', 'strict', or 'none')",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_MIRROR,
        scope: "workspace.sidecar",
        default_hint: "auto",
        sensitive: false,
        description: "Package registry mirror policy ('auto', 'global', or 'cn')",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_PASS_ENV,
        scope: "workspace.sidecar",
        default_hint: "<unset>",
        sensitive: false,
        description: "Comma-separated non-secret env var names forwarded to child commands",
    },
    EnvVarSpec {
        name: OMACHINE_CALL_SOCKET,
        scope: "workspace.call_cli",
        default_hint: "<injected per Unix exec child>",
        sensitive: false,
        description: "Per-process 0600 Unix Domain Socket path injected into Unix Bot exec children for om-call",
    },
    EnvVarSpec {
        name: OMACHINE_CALL_URL,
        scope: "workspace.call_cli",
        default_hint: "<injected per Windows exec child>",
        sensitive: false,
        description: "Ephemeral loopback TCP address injected into Windows Bot exec children for om-call",
    },
    EnvVarSpec {
        name: OMACHINE_CALL_TOKEN,
        scope: "workspace.call_cli",
        default_hint: "<injected per Windows exec child>",
        sensitive: true,
        description: "Per-process ephemeral 256-bit secret authenticating Windows om-call requests to the local bridge",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_CALL_BIN,
        scope: "workspace.sidecar",
        default_hint: "<current oms-ext-workspace executable>",
        sensitive: false,
        description: "Optional executable path override materialized as om-call onto child PATH",
    },
    WORKSPACE_CONTROL_NAMESPACE_ENV_SPEC,
];

#[cfg(all(feature = "host", feature = "client"))]
const COMBINED_ENV_SPECS: [EnvVarSpec;
    WORKSPACE_ENV_SPECS.len() + DAEMON_ENV_SPECS.len() + CLI_ENV_SPECS.len() - 2] = {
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
    let mut out = [WORKSPACE_ENV_SPECS[0];
        WORKSPACE_ENV_SPECS.len() + DAEMON_ENV_SPECS.len() + CLI_ENV_SPECS.len() - 2];
    let mut idx = 0;
    let mut i = 0;
    while i < WORKSPACE_ENV_SPECS.len() {
        out[idx] = WORKSPACE_ENV_SPECS[i];
        idx += 1;
        i += 1;
    }
    let mut j = 0;
    while j < DAEMON_ENV_SPECS.len() {
        out[idx] = DAEMON_ENV_SPECS[j];
        idx += 1;
        j += 1;
    }
    let mut k = 0;
    while k < CLI_ENV_SPECS.len() {
        if !str_eq(CLI_ENV_SPECS[k].name, host::extension::OMACHINE_EXT_ID)
            && !str_eq(CLI_ENV_SPECS[k].name, OMACHINE_ALLOW_INSECURE_HTTP)
        {
            out[idx] = CLI_ENV_SPECS[k];
            idx += 1;
        }
        k += 1;
    }
    out
};

#[cfg(all(feature = "host", not(feature = "client")))]
const HOST_ONLY_ENV_SPECS: [EnvVarSpec; WORKSPACE_ENV_SPECS.len() + DAEMON_ENV_SPECS.len()] = {
    let mut out = [WORKSPACE_ENV_SPECS[0]; WORKSPACE_ENV_SPECS.len() + DAEMON_ENV_SPECS.len()];
    let mut i = 0;
    while i < WORKSPACE_ENV_SPECS.len() {
        out[i] = WORKSPACE_ENV_SPECS[i];
        i += 1;
    }
    let mut j = 0;
    while j < DAEMON_ENV_SPECS.len() {
        out[WORKSPACE_ENV_SPECS.len() + j] = DAEMON_ENV_SPECS[j];
        j += 1;
    }
    out
};

#[cfg(all(feature = "client", not(feature = "host")))]
const CLIENT_ONLY_ENV_SPECS: [EnvVarSpec; 1 + CLI_ENV_SPECS.len()] = {
    let mut out = [WORKSPACE_CONTROL_NAMESPACE_ENV_SPEC; 1 + CLI_ENV_SPECS.len()];
    let mut i = 0;
    while i < CLI_ENV_SPECS.len() {
        out[1 + i] = CLI_ENV_SPECS[i];
        i += 1;
    }
    out
};

/// Authoritative registry of every environment variable read by `om-ext-workspace` binaries.
#[cfg(all(feature = "host", feature = "client"))]
pub const ENV_SPECS: &[EnvVarSpec] = &COMBINED_ENV_SPECS;
/// Authoritative registry of every environment variable read by `oms-ext-workspace`.
#[cfg(all(feature = "host", not(feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = &HOST_ONLY_ENV_SPECS;
/// Authoritative registry of every environment variable read by `om-workspace`.
#[cfg(all(feature = "client", not(feature = "host")))]
pub const ENV_SPECS: &[EnvVarSpec] = &CLIENT_ONLY_ENV_SPECS;
/// Empty fallback registry when compiled without binary features.
#[cfg(not(any(feature = "host", feature = "client")))]
pub const ENV_SPECS: &[EnvVarSpec] = &[];

/// Pure helper constructing a sanitized child-process environment map from an ambient env iterator
/// and optional explicit `pass_env` allowlist.
///
/// Always strips `OMACHINE_*` and `proto::extension::is_forbidden_pass_env_key` (credentials and
/// dynamic linker hijack variables), while preserving `SAFE_CHILD_BASELINE_ENV_KEYS` and any
/// explicitly requested non-secret keys (e.g. `AWS_REGION`, `PIP_INDEX_URL`, `HF_ENDPOINT`).
#[cfg(feature = "host")]
#[must_use]
pub fn build_sanitized_child_env<I>(ambient: I, pass_env: &[String]) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut out = BTreeMap::new();
    for (key, value) in ambient {
        if key.starts_with(OMACHINE_ENV_PREFIX) || proto::extension::is_forbidden_pass_env_key(&key)
        {
            continue;
        }
        let allowed = SAFE_CHILD_BASELINE_ENV_KEYS.contains(&key.as_str())
            || SAFE_WORKSPACE_PACKAGE_ENV_KEYS.contains(&key.as_str())
            || pass_env.iter().any(|wanted| wanted == &key);
        if allowed {
            out.insert(key, value);
        }
    }
    out
}

/// Captures sanitized child-process environment variables from the live OS process environment.
#[cfg(feature = "host")]
#[must_use]
pub fn capture_sanitized_child_env(pass_env: &[String]) -> BTreeMap<String, String> {
    build_sanitized_child_env(std::env::vars(), pass_env)
}

/// Splits a `PATH` environment string into search directories using the platform separator.
#[cfg(feature = "host")]
#[must_use]
pub fn split_path_list(raw_path: &str) -> Vec<PathBuf> {
    std::env::split_paths(raw_path).collect()
}

/// Initializes `RUST_LOG`-aware stderr tracing for `oms-ext-workspace` via [`sdk::daemon`].
#[cfg(feature = "host")]
pub fn init_daemon_tracing() {
    sdk::daemon::init_extension_tracing_from(|key| std::env::var(key).ok());
}

/// Loads `oms ExtensionHost`-injected `OMACHINE_EXT_*` variables when running in supervised mode.
#[cfg(feature = "host")]
pub fn try_load_supervised_env() -> std::result::Result<ExtensionRuntimeEnv, String> {
    sdk::daemon::load_daemon_env_from(|key| std::env::var(key).ok())
}

/// Returns `true` when `OMACHINE_EXT_ENDPOINT` is present in the process environment.
#[cfg(feature = "host")]
#[must_use]
pub fn has_supervised_env() -> bool {
    std::env::var(host::extension::OMACHINE_EXT_ENDPOINT).is_ok_and(|v| !v.trim().is_empty())
}

/// Resolves the current executable path for Linux self-reexec (`_exec-child`).
#[cfg(feature = "host")]
#[must_use]
pub fn current_exe_path() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// Pure resolver capturing the real host user `$HOME` directory before child environment isolation.
#[cfg(feature = "host")]
#[must_use]
pub fn resolve_host_home_from<F>(mut lookup: F) -> Option<PathBuf>
where
    F: FnMut(&str) -> Option<String>,
{
    lookup("HOME")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Captures the real host user `$HOME` directory once at daemon startup (used on macOS for
/// red-line sensitive deny paths and `RUSTUP_HOME` continuity under isolated child `$HOME`).
#[cfg(feature = "host")]
#[must_use]
pub fn host_home_dir() -> Option<PathBuf> {
    resolve_host_home_from(|key| std::env::var(key).ok())
}

/// Pure fallback resolver extracting a per-user macOS Darwin temp directory from ambient `TMPDIR`
/// only when it lives strictly inside `/var/folders/` or `/private/var/folders/`.
#[cfg(feature = "host")]
#[must_use]
pub fn resolve_darwin_tmpdir_fallback_from<F>(mut lookup: F) -> Option<PathBuf>
where
    F: FnMut(&str) -> Option<String>,
{
    let raw = lookup("TMPDIR")?;
    let trimmed = raw.trim();
    if trimmed.starts_with("/var/folders/") || trimmed.starts_with("/private/var/folders/") {
        Some(PathBuf::from(trimmed))
    } else {
        None
    }
}

/// Captures a per-user macOS Darwin temp directory from ambient `TMPDIR` when `getconf` is
/// unavailable.
#[cfg(feature = "host")]
#[must_use]
pub fn host_darwin_tmpdir() -> Option<PathBuf> {
    resolve_darwin_tmpdir_fallback_from(|key| std::env::var(key).ok())
}

#[cfg(feature = "host")]
fn resolve_default_subdir_from<F>(
    mut lookup: F,
    fallback_temp_dir: &std::path::Path,
    subdir: &str,
) -> PathBuf
where
    F: FnMut(&str) -> Option<String>,
{
    for var in ["XDG_STATE_HOME", "XDG_CACHE_HOME"] {
        if let Some(dir) = lookup(var).filter(|v| !v.trim().is_empty()) {
            return PathBuf::from(dir).join("om-ext-workspace").join(subdir);
        }
    }
    if let Some(home) = lookup("HOME").filter(|v| !v.trim().is_empty()) {
        return PathBuf::from(home)
            .join(".cache")
            .join("om-ext-workspace")
            .join(subdir);
    }
    fallback_temp_dir.join("om-ext-workspace").join(subdir)
}

/// Pure resolver for the default private spool directory, placing spools outside `/tmp`
/// (under `XDG_STATE_HOME`, `XDG_CACHE_HOME`, or `HOME/.cache`) whenever available so Linux
/// Landlock RW access to `/tmp` never exposes other processes' spool logs.
#[cfg(feature = "host")]
#[must_use]
pub fn resolve_default_spool_dir_from<F>(lookup: F, fallback_temp_dir: &std::path::Path) -> PathBuf
where
    F: FnMut(&str) -> Option<String>,
{
    resolve_default_subdir_from(lookup, fallback_temp_dir, "spools")
}

/// Resolves the default private spool directory outside shared `/tmp` when XDG/HOME is set.
#[cfg(feature = "host")]
#[must_use]
pub fn default_spool_dir() -> PathBuf {
    resolve_default_spool_dir_from(|key| std::env::var(key).ok(), &std::env::temp_dir())
}

/// Pure resolver for the default synced skills directory (`$OMACHINE_SKILLS_DIR`), placed outside
/// user workdirs as a sibling to the private spool directory.
#[cfg(feature = "host")]
#[must_use]
pub fn resolve_default_skills_dir_from<F>(lookup: F, fallback_temp_dir: &std::path::Path) -> PathBuf
where
    F: FnMut(&str) -> Option<String>,
{
    resolve_default_subdir_from(lookup, fallback_temp_dir, "skills")
}

/// Resolves the default read-only skills sync directory (`$OMACHINE_SKILLS_DIR`).
#[cfg(feature = "host")]
#[must_use]
pub fn default_skills_dir() -> PathBuf {
    resolve_default_skills_dir_from(|key| std::env::var(key).ok(), &std::env::temp_dir())
}

/// Returns `true` when this binary was invoked via an `om-call` (or `om-call.exe`) multicall alias.
#[cfg(feature = "host")]
#[must_use]
pub fn is_om_call_argv0() -> bool {
    let Some(arg0) = std::env::args_os().next() else {
        return false;
    };
    let Some(file_name) = std::path::Path::new(&arg0)
        .file_name()
        .and_then(|s| s.to_str())
    else {
        return false;
    };
    file_name.eq_ignore_ascii_case("om-call") || file_name.eq_ignore_ascii_case("om-call.exe")
}

/// Returns raw UTF-8 CLI arguments following `argv[0]` for multicall `om-call` dispatch.
#[cfg(feature = "host")]
#[must_use]
pub fn om_call_cli_args() -> Vec<String> {
    std::env::args().skip(1).collect()
}

/// Resolved local transport endpoint for `om-call` inside a Bot `exec` child process.
#[cfg(feature = "host")]
#[derive(Clone)]
pub enum OmCallEndpoint {
    /// Per-process `0600` Unix Domain Socket (Linux / macOS — zero token in child environment).
    #[cfg(unix)]
    UnixSocket(PathBuf),
    /// Auth-first loopback TCP bridge (`host:port` + 64-hex token; used on Windows and tests).
    Tcp {
        /// Loopback `host:port` address (or `http://host:port`).
        addr: String,
        /// Per-process 64-hex ephemeral secret.
        token: zeroize::Zeroizing<String>,
    },
}

#[cfg(feature = "host")]
impl std::fmt::Debug for OmCallEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(unix)]
            Self::UnixSocket(path) => f.debug_tuple("UnixSocket").field(path).finish(),
            Self::Tcp { addr, .. } => f
                .debug_struct("Tcp")
                .field("addr", addr)
                .field("token", &"[REDACTED]")
                .finish(),
        }
    }
}

/// Loads the active `om-call` transport endpoint from child process environment variables.
///
/// On Unix, resolves strictly `OMACHINE_CALL_SOCKET` (per-process `0600` UDS; zero bearer token
/// in environment). On Windows, resolves `(OMACHINE_CALL_URL, OMACHINE_CALL_TOKEN)`.
#[cfg(feature = "host")]
pub fn load_om_call_endpoint() -> std::result::Result<OmCallEndpoint, String> {
    #[cfg(unix)]
    {
        let sock = std::env::var(OMACHINE_CALL_SOCKET)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "om-call requires an active workspace exec environment (OMACHINE_CALL_SOCKET is not set)"
                    .to_owned()
            })?;
        Ok(OmCallEndpoint::UnixSocket(PathBuf::from(sock)))
    }
    #[cfg(not(unix))]
    {
        let addr = std::env::var(OMACHINE_CALL_URL)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "om-call requires an active workspace exec environment (OMACHINE_CALL_URL is not set)"
                    .to_owned()
            })?;
        let token = std::env::var(OMACHINE_CALL_TOKEN)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "om-call requires an active workspace exec environment (OMACHINE_CALL_TOKEN is not set)"
                    .to_owned()
            })?;
        Ok(OmCallEndpoint::Tcp {
            addr,
            token: zeroize::Zeroizing::new(token),
        })
    }
}

/// Returns an explicit executable path override for `om-call` materialization, if set.
#[cfg(feature = "host")]
#[must_use]
pub fn workspace_call_bin_override() -> Option<PathBuf> {
    std::env::var(OMACHINE_WORKSPACE_CALL_BIN)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Returns the current working directory of the `om-call` process, if available.
#[cfg(feature = "host")]
#[must_use]
pub fn om_call_current_dir() -> Option<PathBuf> {
    std::env::current_dir().ok()
}

/// Prepends `dir` to a platform `PATH` string without duplicating `dir` if already first.
#[cfg(feature = "host")]
#[must_use]
pub fn prepend_path_dir(current_path: Option<&str>, dir: &std::path::Path) -> String {
    let mut entries = vec![dir.to_path_buf()];
    if let Some(raw) = current_path {
        for existing in std::env::split_paths(raw) {
            if !existing.as_os_str().is_empty() && existing != dir {
                entries.push(existing);
            }
        }
    }
    std::env::join_paths(&entries)
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| {
            let sep = if cfg!(windows) { ";" } else { ":" };
            match current_path {
                Some(raw) if !raw.is_empty() => format!("{}{sep}{raw}", dir.display()),
                _ => dir.display().to_string(),
            }
        })
}

/// Auto-detects [`ColorMode`] for `om-workspace` from `stdout` TTY state and `NO_COLOR`.
#[cfg(feature = "client")]
#[must_use]
pub fn detect_color_mode() -> ColorMode {
    detect_color_mode_from(std::env::var_os(host::env::NO_COLOR).is_some())
}

/// Returns `true` when `om` propagated `OMACHINE_JSON=1` (or `"true"` / `"yes"`).
#[cfg(feature = "client")]
#[must_use]
pub fn is_json_env_set() -> bool {
    sdk::cli::ExtensionCliTarget::is_json_env_set_from(|key| std::env::var(key).ok())
}
