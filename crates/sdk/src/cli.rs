// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared companion CLI foundation for `om-<id>` external subcommands automatically dispatched by
//! `om <id> ...`: unified target arguments (`--endpoint`, `--token`, `--machine-id`, `--json`),
//! authoritative `CLI_ENV_SPECS`, and structured error rendering.

use std::fmt;

use clap::Args;
use host::env::{EnvVarSpec, NO_COLOR};
use host::extension::{
    OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP, OMACHINE_CLI_ENV_DIR, OMACHINE_CLI_ENV_ENDPOINT,
    OMACHINE_CLI_ENV_JSON, OMACHINE_CLI_ENV_MACHINE, OMACHINE_CLI_ENV_MACHINE_ID,
    OMACHINE_CLI_ENV_TOKEN, OMACHINE_EXT_ID,
};
use host::theme::{ColorMode, error_badge};
use proto::MachineId;
use serde_json::json;

use crate::{ClientConfig, OMachineClient};

/// Authoritative environment variable specification for every `om-<id>` companion CLI binary.
pub const CLI_ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_CLI_ENV_ENDPOINT,
        scope: "extension.cli",
        default_hint: "<injected by om>",
        sensitive: false,
        description: "Active O-Machine HTTP(S) endpoint URL (or comma-separated failover list)",
    },
    EnvVarSpec {
        name: OMACHINE_CLI_ENV_TOKEN,
        scope: "extension.cli",
        default_hint: "<injected by om>",
        sensitive: true,
        description: "Authenticated O-Machine bearer token",
    },
    EnvVarSpec {
        name: OMACHINE_CLI_ENV_MACHINE_ID,
        scope: "extension.cli",
        default_hint: "<unset>",
        sensitive: false,
        description: "Optional pinned cryptographic MachineId for endpoint verification",
    },
    EnvVarSpec {
        name: OMACHINE_CLI_ENV_MACHINE,
        scope: "extension.cli",
        default_hint: "<unset>",
        sensitive: false,
        description: "Optional active paired machine alias from machines.toml",
    },
    EnvVarSpec {
        name: OMACHINE_CLI_ENV_DIR,
        scope: "extension.cli",
        default_hint: "~/.o-machine",
        sensitive: false,
        description: "Resolved O-Machine CLI configuration directory",
    },
    EnvVarSpec {
        name: OMACHINE_CLI_ENV_JSON,
        scope: "extension.cli",
        default_hint: "0",
        sensitive: false,
        description: "Set to 1/true when invoked via 'om --json <ext> ...'",
    },
    EnvVarSpec {
        name: OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP,
        scope: "extension.cli",
        default_hint: "false",
        sensitive: false,
        description: "Explicitly permit non-loopback plaintext http:// or ws:// endpoints",
    },
    EnvVarSpec {
        name: OMACHINE_EXT_ID,
        scope: "extension.cli",
        default_hint: "<injected by om>",
        sensitive: false,
        description: "Mounted extension instance ID dispatched by 'om <id> ...' (auto-selects <id>.* namespace)",
    },
    EnvVarSpec {
        name: NO_COLOR,
        scope: "terminal",
        default_hint: "<unset>",
        sensitive: false,
        description: "Disable ANSI colors when set to any value",
    },
];

/// Flattenable `clap::Args` target flags shared by every `om-<id>` companion CLI.
#[derive(Clone, Args)]
pub struct ExtensionCliTarget {
    /// Target O-Machine HTTP(S) endpoint URL(s), repeatable or comma-separated for failover
    /// (injected automatically by `om <ext> ...`).
    #[arg(
        long = "endpoint",
        global = true,
        value_delimiter = ',',
        env = OMACHINE_CLI_ENV_ENDPOINT
    )]
    pub endpoints: Vec<String>,
    /// Authenticated O-Machine bearer token (injected automatically by `om <ext> ...`).
    #[arg(long, global = true, env = OMACHINE_CLI_ENV_TOKEN, hide_env_values = true)]
    pub token: Option<String>,
    /// Optional pinned cryptographic `MachineId` (injected automatically by `om <ext> ...`).
    #[arg(long, global = true, env = OMACHINE_CLI_ENV_MACHINE_ID)]
    pub machine_id: Option<String>,
    /// Emit machine-readable JSON output for scripting and automation.
    #[arg(long, global = true)]
    pub json: bool,
    /// Mounted extension instance ID (injected automatically by `om <id> ...` for `--as` multi-instance routing).
    #[arg(long = "extension-id", global = true, env = OMACHINE_EXT_ID, hide = true)]
    pub extension_id: Option<String>,
    /// Explicitly permit transmitting bearer tokens over non-loopback plaintext `http://`/`ws://`.
    #[arg(long, global = true, env = OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP)]
    pub allow_insecure_http: bool,
}

impl fmt::Debug for ExtensionCliTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtensionCliTarget")
            .field("endpoints", &self.endpoints)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("machine_id", &self.machine_id)
            .field("extension_id", &self.extension_id)
            .field("json", &self.json)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .finish()
    }
}

impl ExtensionCliTarget {
    /// Resolves the target Control Plane namespace for a companion CLI command:
    /// explicit `--namespace` flag > injected `OMACHINE_EXT_ID` (`om <instance> ...`) > `default_namespace`.
    #[must_use]
    pub fn resolve_control_namespace<'a>(
        &'a self,
        explicit: Option<&'a str>,
        default_namespace: &'a str,
    ) -> &'a str {
        explicit
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.extension_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(default_namespace)
    }

    /// Returns `true` when either `--json` was passed or `OMACHINE_JSON` env was set.
    #[inline]
    #[must_use]
    pub const fn is_json(&self, env_json_set: bool) -> bool {
        self.json || env_json_set
    }

    /// Parses truthy `OMACHINE_JSON` values (`"1"`, `"true"`, `"yes"`) using an injectable lookup.
    #[must_use]
    pub fn is_json_env_set_from(lookup: impl Fn(&str) -> Option<String>) -> bool {
        lookup(OMACHINE_CLI_ENV_JSON)
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    }

    /// Validates target flags and constructs an authenticated, failover-capable [`OMachineClient`].
    pub fn build_client(&self) -> Result<OMachineClient, String> {
        let endpoints: Vec<String> = self
            .endpoints
            .iter()
            .flat_map(|raw| raw.split(','))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if endpoints.is_empty() {
            return Err(format!(
                "missing O-Machine endpoint (pass --endpoint or run via 'om <extension> ...', or set {OMACHINE_CLI_ENV_ENDPOINT})"
            ));
        }
        let token = self
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                format!(
                    "missing O-Machine bearer token (pass --token or run via 'om <extension> ...', or set {OMACHINE_CLI_ENV_TOKEN})"
                )
            })?;

        let mut cfg = ClientConfig::with_endpoints(endpoints, token);
        cfg.allow_insecure_http = self.allow_insecure_http;
        if let Some(raw_mid) = self
            .machine_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mid = MachineId::new(raw_mid)
                .map_err(|err| format!("invalid --machine-id '{raw_mid}': {err}"))?;
            cfg.expected_machine_id = Some(mid);
        }
        OMachineClient::new(cfg).map_err(|err| format!("build OMachineClient failed: {err}"))
    }
}

/// Prints a CLI error consistently in either JSON mode (`{ "ok": false, "code", "error" }`) or
/// styled human-readable stderr mode.
pub fn print_cli_error(json_mode: bool, code: &str, message: &str, mode: ColorMode) {
    if json_mode {
        eprintln!(
            "{}",
            json!({
                "ok": false,
                "code": code,
                "error": message,
            })
        );
    } else {
        eprintln!("{}", error_badge(message, mode));
    }
}
