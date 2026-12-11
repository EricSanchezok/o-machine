// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin Tauri v2 desktop host shell for O-Machine's first-party desktop companion (`apps/homie`).

pub mod app;
pub mod commands;
pub mod drag;
pub mod env;
pub mod gaze;
pub mod menu;
pub mod oauth;
pub mod shortcuts;
pub mod tray;
pub mod windows;

use std::path::Path;
use std::process::ExitCode;

use tauri::{Manager as _, RunEvent};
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
/// global wake shortcut, reactive `HomieRuntime` event bridge, and symmetrical 10-domain IPC commands.
pub fn run() -> ExitCode {
    let resolved_env = resolve_process_env();
    init_tracing(resolved_env.log_level.as_deref());
    let current_exe_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf));
    let state = HomieAppState::new(
        resolved_env.homie_dir,
        resolved_env.workspace_bin,
        current_exe_dir,
    );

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
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::POSITION
                        | tauri_plugin_window_state::StateFlags::SIZE,
                )
                .with_denylist(&[windows::WINDOW_PET_TRAY, windows::WINDOW_PET_BUBBLE])
                .skip_initial_state(windows::WINDOW_PET)
                .build(),
        );

    let built = builder
        .setup(|app| {
            windows::configure_windows(app.handle());
            tray::setup_tray(app.handle())?;
            gaze::spawn_gaze_sampler(app.handle().clone());

            let app_state = app.state::<HomieAppState>();
            let settings = app_state.runtime().settings_snapshot();
            windows::apply_pet_always_on_top(app.handle(), settings.preferences.pet_always_on_top);
            shortcuts::register_wake_shortcut(app.handle(), &settings.preferences.wake_shortcut);
            app_state.start_background_bridge(app.handle().clone());

            tracing::info!(
                data_dir = %settings.data_dir,
                dnd = settings.preferences.dnd,
                "homie desktop host initialized"
            );
            Ok(())
        })
        .invoke_handler(commands::invoke_handler())
        .build(tauri::generate_context!());

    match built {
        Ok(app) => {
            app.run(|app_handle, event| {
                if matches!(event, RunEvent::Exit) {
                    app_handle.state::<HomieAppState>().shutdown_blocking();
                }
            });
            ExitCode::SUCCESS
        }
        Err(err) => {
            tracing::error!(error = %err, "homie desktop host failed to initialize");
            ExitCode::FAILURE
        }
    }
}
