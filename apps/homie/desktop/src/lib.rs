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
    PetBubbleSyncAction, PetBubbleSyncInput, PetOverlayController, WindowBounds,
};
pub use gaze::next_gaze_poll_interval;
pub use windows::validate_external_url;

use std::process::ExitCode;

use o_machine_homie_core::runtime::ProtocolBlobResponse;
use tauri::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_SECURITY_POLICY,
    CONTENT_TYPE, RANGE, X_CONTENT_TYPE_OPTIONS,
};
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
        .register_asynchronous_uri_scheme_protocol("om-blob", |ctx, request, responder| {
            let runtime = ctx.app_handle().state::<HomieAppState>().runtime().clone();
            let method = request.method().as_str().to_owned();
            let raw_path = request.uri().path_and_query().map_or_else(
                || request.uri().path().to_owned(),
                |pq| pq.as_str().to_owned(),
            );
            let range_header = request
                .headers()
                .get(RANGE)
                .and_then(|val| val.to_str().ok())
                .map(str::to_owned);
            tauri::async_runtime::spawn(async move {
                let blob_resp = runtime
                    .fetch_protocol_blob(&method, &raw_path, range_header.as_deref())
                    .await;
                responder.respond(build_protocol_blob_http_response(blob_resp));
            });
        })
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

fn build_protocol_blob_http_response(resp: ProtocolBlobResponse) -> tauri::http::Response<Vec<u8>> {
    let mut builder = tauri::http::Response::builder()
        .status(resp.status)
        .header(CONTENT_TYPE, resp.content_type)
        .header(X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(CONTENT_SECURITY_POLICY, "default-src 'none'; sandbox");
    if resp.accept_ranges {
        builder = builder.header(ACCEPT_RANGES, "bytes");
    }
    if let Some(ref content_range) = resp.content_range {
        builder = builder.header(CONTENT_RANGE, content_range);
    }
    if let Some(content_length) = resp.content_length {
        builder = builder.header(CONTENT_LENGTH, content_length.to_string());
    }
    // Every local request must revalidate its handle against the current paired session.
    builder = builder.header(CACHE_CONTROL, "no-store");
    builder
        .body(resp.body)
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}
