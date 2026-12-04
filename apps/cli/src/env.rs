// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment registry for `o-machine` (`o-machine-cli`).
//!
//! Architectural invariant:
//! - This module is the **only** place in `apps/cli` that defines environment variable names
//!   or reads `std::env` (enforced by `scripts/verify-rust-hygiene.mjs`).

use std::path::PathBuf;

pub use host::env::{
    EnvVarSpec, EnvVarStatus, NO_COLOR, TerminalGraphics, detect_terminal_graphics_from,
};
use host::env::{
    env_status_snapshot_from as host_env_status_snapshot_from, resolve_home_subdir_from,
};
use host::theme::{ColorMode, is_stdout_tty};

/// Default client home directory (`--cli-dir`, default `~/.o-machine`).
pub const OMACHINE_CLI_DIR: &str = "OMACHINE_CLI_DIR";
/// Overrides the active machine profile alias selected from `machines.toml` (`--machine`).
pub const OMACHINE_MACHINE: &str = "OMACHINE_MACHINE";
/// Ad-hoc stateless server HTTP(S) endpoint URL (`--endpoint`).
pub const OMACHINE_ENDPOINT: &str = "OMACHINE_ENDPOINT";
/// Ad-hoc stateless bearer token (`--token`, redacted in `config env`).
pub const OMACHINE_TOKEN: &str = "OMACHINE_TOKEN";
/// Optional `SourceId` override for ad-hoc `--endpoint`/`--token` Data Plane sessions.
pub const OMACHINE_SOURCE_ID: &str = "OMACHINE_SOURCE_ID";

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
        name: OMACHINE_ENDPOINT,
        scope: "connection",
        default_hint: "<paired profile>",
        sensitive: false,
        description: "Stateless HTTP(S) server endpoint URL (used with OMACHINE_TOKEN)",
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

/// Returns `true` when `NO_COLOR` is present in the process environment.
#[must_use]
pub fn is_no_color_set() -> bool {
    std::env::var_os(NO_COLOR).is_some()
}

/// Auto-detects [`ColorMode`] from `stdout` TTY state and the process `NO_COLOR` flag.
#[must_use]
pub fn detect_color_mode() -> ColorMode {
    ColorMode::resolve(is_stdout_tty(), is_no_color_set())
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
