// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared host-OS executable primitives used across O-Machine Rust binaries (`apps/server`,
//! `apps/cli`, `crates/sdk`, and standalone extensions):
//!
//! - [`fs`] *(default leaf)*: crash-safe atomic writes (`temp -> sync_all -> rename`), `0700`/`0600`
//!   POSIX permission guards, and lexical path normalization.
//! - [`env`] *(default leaf)*: pure environment registry descriptors (`EnvVarSpec`, `EnvVarStatus`,
//!   `EnvSource`) and terminal graphics protocol detection (`TerminalGraphics`) with **zero** direct
//!   `std::env` reads (every executable retains sole ownership of `std::env` in its `src/env.rs`).
//! - [`extension`] *(constants always available; `.tar.gz` bundle pack/extract behind `bundle` feature)*:
//!   canonical `OMACHINE_*` environment keys and hardened archive validation/extraction.
//! - [`migrate`] *(`migrate` feature)*: versioned TOML pre-flight migration pipeline.
//! - [`process`] *(`process` feature)*: non-UTF-8-safe bounded child pipe draining, AWS-derived
//!   jittered exponential backoff, and cross-platform OS shutdown signals.
//! - [`theme`] & [`qr`] *(`tui` feature)*: cohesive O-Machine visual palette, responsive UTF-8
//!   tables, JSON output helpers, and adaptive 1:1 inline PNG / half-block terminal QR rendering.

pub mod env;
pub mod error;
pub mod extension;
pub mod fs;
#[cfg(feature = "migrate")]
pub mod migrate;
#[cfg(feature = "process")]
pub mod process;
#[cfg(feature = "tui")]
pub mod qr;
#[cfg(feature = "tui")]
pub mod theme;

pub use env::{
    ENV_HOME, ENV_USERPROFILE, EnvSource, EnvVarSpec, EnvVarStatus, NO_COLOR, TerminalGraphics,
    detect_terminal_graphics_from, env_status_snapshot_from, resolve_home_subdir_from,
};
pub use error::{HostError, Result};
#[cfg(feature = "bundle")]
pub use extension::{
    BundleLimits, MAX_MANIFEST_BYTES, extract_extension_bundle_tar_gz,
    extract_extension_bundle_tar_gz_reader, extract_file_from_tar_gz,
    load_extension_manifest_from_dir, load_extension_manifest_with_sha256_from_dir,
    pack_extension_bundle_tar_gz, parse_extension_manifest, read_manifest_with_sha256_from_tar_gz,
    sha256_hex,
};
pub use extension::{
    OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP, OMACHINE_CLI_ENV_DIR, OMACHINE_CLI_ENV_ENDPOINT,
    OMACHINE_CLI_ENV_JSON, OMACHINE_CLI_ENV_MACHINE, OMACHINE_CLI_ENV_MACHINE_ID,
    OMACHINE_CLI_ENV_TOKEN, OMACHINE_ENV_PREFIX, OMACHINE_EXT_DATA_DIR, OMACHINE_EXT_ENDPOINT,
    OMACHINE_EXT_ID, OMACHINE_EXT_SOURCE_ID, OMACHINE_EXT_TOKEN, OMACHINE_EXT_WORKSPACE_DIR,
    SAFE_CHILD_BASELINE_ENV_KEYS, install_executable_atomic,
};
pub use fs::{
    ensure_secure_dir, normalize_lexical, read_secret_token_file,
    verify_secret_file_not_world_readable, verify_secret_file_permissions, write_bytes_atomic,
    write_executable_0700_atomic, write_json_atomic, write_secret_0600_atomic,
    write_secret_0600_create_new,
};
#[cfg(feature = "migrate")]
pub use migrate::{
    INITIAL_TOML_SCHEMA_VERSION, PreparedToml, TomlMigrationError, TomlMigrationOutcome,
    TomlSchemaSpec, migrate_versioned_toml_file, prepare_versioned_toml,
};
#[cfg(feature = "process")]
pub use process::{
    DEFAULT_MAX_DRAIN_LINE_BYTES, compute_jittered_backoff, spawn_bounded_pipe_drain,
    wait_os_shutdown_signal,
};
#[cfg(feature = "tui")]
pub use qr::{encode_qr_png, render_adaptive_terminal_qr, render_pairing_qr_block};
#[cfg(feature = "tui")]
pub use theme::{
    ColorMode, accent, detect_color_mode_from, error_badge, format_ttl_short, is_interactive_tty,
    is_stdout_tty, muted, print_json, render_env_table, render_env_table_for_width, render_header,
    render_kv_borderless, render_kv_table, render_kv_table_for_width, render_table,
    render_table_for_width, resolve_terminal_width, running_badge, success_badge, terminal_width,
    truncate_single_line, warning_badge,
};
