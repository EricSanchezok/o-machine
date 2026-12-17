// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin Tauri v2 desktop host shell for O-Machine's first-party desktop companion (`apps/homie`).

mod app;
mod commands;
mod drag;
pub mod env;
pub mod gaze;
pub mod logging;
mod menu;
pub mod oauth;
mod shortcuts;
mod tray;
mod windows;

pub use app::{
    ClientErrorRateLimiter, DesktopDragState, DesktopGeometryCache, PanelWindowController,
    PetOverlayController, WindowBounds,
};
pub use gaze::next_gaze_poll_interval;
pub use windows::validate_external_url;

use std::process::ExitCode;

use tauri::{Manager as _, RunEvent};

use crate::app::HomieAppState;
use crate::env::{current_exe_dir, no_color_enabled, resolve_process_env};

/// Boots the Tauri v2 desktop application with Homie's official plugin suite, native vibrancy,
/// global wake shortcut, reactive `HomieRuntime` event bridge, and symmetrical 11-domain IPC commands.
pub fn run() -> ExitCode {
    let resolved_env = resolve_process_env();
    let layout = o_machine_homie_core::HomieLayout::with_default_downloads(
        resolved_env.homie_dir,
        resolved_env.download_dir,
    );
    let _log_guard = logging::init_tracing(
        resolved_env.log_level.as_deref(),
        layout.logs_dir(),
        no_color_enabled(),
    );
    let state = HomieAppState::new(layout, resolved_env.workspace_bin, current_exe_dir());

    let builder = tauri::Builder::default()
        .manage(state)
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init());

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
            if let Err(err) = shortcuts::register_wake_shortcut(
                app.handle(),
                &settings.preferences.wake_shortcut,
                None,
            ) {
                tracing::warn!(error = %err, "startup wake shortcut registration skipped");
            }
            app_state.start_background_bridge(app.handle().clone());

            tracing::info!(
                data_dir = %settings.data_dir,
                logs_dir = %settings.logs_dir,
                dnd = settings.preferences.dnd,
                "homie desktop host initialized"
            );
            Ok(())
        })
        .invoke_handler(commands::invoke_handler())
        .build(tauri::generate_context!());

    match built {
        Ok(app) => {
            app.run(|app_handle, event| match event {
                RunEvent::Exit => {
                    app_handle.state::<HomieAppState>().shutdown_blocking();
                }
                #[cfg(target_os = "macos")]
                RunEvent::Reopen { .. } => {
                    windows::focus_panel(app_handle);
                }
                _ => {}
            });
            ExitCode::SUCCESS
        }
        Err(err) => {
            tracing::error!(error = %err, "homie desktop host failed to initialize");
            ExitCode::FAILURE
        }
    }
}
