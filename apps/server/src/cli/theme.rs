// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Server terminal theme facade delegating core O-Machine styling and tables to [`host::theme`]
//! and adding server-specific provider credential status tables.

pub use host::theme::{
    ColorMode, accent, error_badge, format_ttl_short, is_interactive_tty, is_stdout_tty, muted,
    render_env_table, render_header, render_kv_table, render_table, running_badge, success_badge,
    warning_badge,
};

use crate::env::{ProviderEnvStatus, is_no_color_set};

/// Auto-detects [`ColorMode`] from `stdout` TTY state and the process `NO_COLOR` flag.
#[must_use]
pub fn detect_color_mode() -> ColorMode {
    ColorMode::resolve(is_stdout_tty(), is_no_color_set())
}

/// Renders active LLM provider credentials (values always redacted) with single-track provenance
/// (`secrets.env > Process Env`) for `o-machine-server config env`.
#[must_use]
pub fn render_provider_env_table(entries: &[ProviderEnvStatus], mode: ColorMode) -> String {
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| {
            let status = if entry.shadows_process_env {
                "[SET · secrets.env (overrides env)]".to_owned()
            } else {
                format!("[SET · {}]", entry.source.as_str())
            };
            vec![
                format!("{} ({})", entry.provider_name, entry.provider_id),
                entry.env_var.clone(),
                status,
            ]
        })
        .collect();
    render_table(&["Provider", "Variable", "Status"], &rows, &[1, 2], mode)
}
