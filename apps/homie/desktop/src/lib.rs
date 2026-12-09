// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin Tauri v2 desktop host shell for O-Machine's first-party desktop companion (`apps/homie`).

pub mod app;
pub mod commands;
pub mod env;
pub mod gaze;
pub mod tray;
pub mod windows;

use std::process::ExitCode;

use tauri::Manager as _;
use tracing_subscriber::EnvFilter;

use crate::app::HomieAppState;
use crate::env::resolve_process_env;

fn init_tracing(log_level: Option<&str>) {
    let filter = log_level.map_or_else(
        || EnvFilter::new("info"),
        |level| EnvFilter::try_new(level).unwrap_or_else(|_| EnvFilter::new("info")),
    );
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

/// Boots the Tauri v2 desktop application with Homie's official plugin suite, native vibrancy,
/// tray skeleton, and domain-sliced IPC commands.
pub fn run() -> ExitCode {
    let resolved_env = resolve_process_env();
    init_tracing(resolved_env.log_level.as_deref());
    let state = HomieAppState::new(resolved_env.homie_dir);

    let builder = tauri::Builder::default()
        .manage(state)
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_shell::init());

    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            windows::focus_panel(app);
        }))
        .plugin(tauri_plugin_window_state::Builder::new().build());

    let result = builder
        .setup(|app| {
            windows::configure_windows(app.handle());
            tray::setup_tray(app.handle())?;
            gaze::init_placeholder();
            tracing::info!(
                data_dir = %app.state::<HomieAppState>().runtime().settings_snapshot().data_dir,
                "homie desktop host initialized (Phase 0 scaffold)"
            );
            Ok(())
        })
        .invoke_handler(commands::invoke_handler())
        .run(tauri::generate_context!());

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "homie desktop host exited with error");
            ExitCode::FAILURE
        }
    }
}
