// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared host-OS executable primitives used across O-Machine Rust binaries (`apps/server`,
//! `apps/cli`, and future `apps/node`):
//!
//! - [`fs`]: crash-safe atomic writes (`temp -> sync_all -> rename`), `0700`/`0600` POSIX
//!   permission guards, and lexical path normalization.
//! - [`env`]: pure environment registry descriptors (`EnvVarSpec`, `EnvVarStatus`, `EnvSource`)
//!   and terminal graphics protocol detection (`TerminalGraphics`) with **zero** direct
//!   `std::env` reads (every executable retains sole ownership of `std::env` in its `src/env.rs`).
//! - [`theme`]: cohesive O-Machine visual palette, badges, and rounded UTF-8 tables with
//!   automatic plain-text degradation under `NO_COLOR` or non-TTY streams.
//! - [`qr`]: adaptive 1:1 inline PNG (`iTerm2`/`WezTerm` `OSC 1337`, `Ghostty`/`Kitty` `APC G`)
//!   and compact Unicode half-block terminal QR rendering.

pub mod env;
pub mod error;
pub mod extension;
pub mod fs;
pub mod migrate;
pub mod qr;
pub mod theme;

pub use env::{
    ENV_HOME, ENV_USERPROFILE, EnvSource, EnvVarSpec, EnvVarStatus, NO_COLOR, TerminalGraphics,
    detect_terminal_graphics_from, env_status_snapshot_from, resolve_home_subdir_from,
};
pub use error::{HostError, Result};
pub use extension::{
    BundleLimits, OMACHINE_CLI_ENV_DIR, OMACHINE_CLI_ENV_ENDPOINT, OMACHINE_CLI_ENV_JSON,
    OMACHINE_CLI_ENV_MACHINE, OMACHINE_CLI_ENV_MACHINE_ID, OMACHINE_CLI_ENV_TOKEN,
    OMACHINE_EXT_DATA_DIR, OMACHINE_EXT_ENDPOINT, OMACHINE_EXT_ID, OMACHINE_EXT_SOURCE_ID,
    OMACHINE_EXT_TOKEN, OMACHINE_EXT_WORKSPACE_DIR, SAFE_CHILD_BASELINE_ENV_KEYS,
    extract_extension_bundle_tar_gz, extract_file_from_tar_gz, install_executable_atomic,
    load_extension_manifest_from_dir, pack_extension_bundle_tar_gz, parse_extension_manifest,
    read_manifest_from_tar_gz,
};
pub use fs::{
    ensure_secure_dir, normalize_lexical, verify_secret_file_permissions, write_bytes_atomic,
    write_json_atomic, write_secret_0600_atomic,
};
pub use migrate::{
    INITIAL_TOML_SCHEMA_VERSION, PreparedToml, TomlMigrationError, TomlMigrationOutcome,
    TomlSchemaSpec, migrate_versioned_toml_file, prepare_versioned_toml,
};
pub use qr::{
    encode_qr_png, render_adaptive_terminal_qr, render_pairing_qr_block, render_terminal_qr,
};
pub use theme::{
    ColorMode, accent, error_badge, format_ttl_short, is_interactive_tty, is_stdout_tty, muted,
    render_env_table, render_env_table_for_width, render_header, render_kv_borderless,
    render_kv_table, render_kv_table_for_width, render_table, render_table_for_width,
    running_badge, success_badge, terminal_width, warning_badge,
};
