// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Low-power global cursor gaze sampler and edge-dock peek detector for Box 1 (`pet`).

use std::time::{Duration, Instant};

use o_machine_homie_core::contract::{AvatarGaze, PetDockSide, PetDockState, PetTrayMode};
use tauri::{AppHandle, Manager as _};

use crate::app::HomieAppState;
use crate::windows::{self, WINDOW_PET, WINDOW_PET_BUBBLE, WINDOW_PET_TRAY};

const POLL_INTERVAL: Duration = Duration::from_millis(50);
const GAZE_RADIUS_PT: f64 = 480.0;
const NEAR_RADIUS_PT: f64 = 135.0;
const CURSOR_IDLE_RELAX: Duration = Duration::from_secs(6);
const PEEK_TUCK_DELAY: Duration = Duration::from_millis(1_100);
const PEEK_TRIGGER_MIN_DEPTH_PT: f64 = 52.0;

/// Spawns the background 20Hz global cursor gaze & edge-dock peek sampler.
///
/// Deliberately avoids toggling `NSWindow::setIgnoresMouseEvents(true/false)` at runtime: on
/// macOS 26 (`WKWebView` inside a transparent `NSWindow`), toggling `setIgnoresMouseEvents(true)`
/// and back to `false` permanently stalls subsequent `WebView` pointer delivery.
pub(crate) fn spawn_gaze_sampler(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(POLL_INTERVAL);
        let mut last_cursor: Option<(f64, f64)> = None;
        let mut last_move_at = Instant::now();
        let mut leave_peek_at: Option<Instant> = None;

        loop {
            interval.tick().await;

            // Keep `panelOpen` synced automatically even when OS chrome (e.g. macOS yellow
            // minimize, Dock restore, Cmd+H) transitions `panel` without invoking our IPC.
            windows::sync_panel_state(&app);

            let Some(pet) = app.get_webview_window(WINDOW_PET) else {
                continue;
            };
            if !pet.is_visible().unwrap_or(false) {
                continue;
            }

            let Ok(cursor_phys) = app.cursor_position() else {
                continue;
            };
            let Ok(pet_pos_phys) = pet.outer_position() else {
                continue;
            };
            let Ok(pet_size_phys) = pet.outer_size() else {
                continue;
            };
            let pet_scale = pet.scale_factor().unwrap_or(1.0).max(0.5);
            // `tao`'s macOS `cursor_position()` converts logical desktop coordinates using the
            // primary monitor's backing scale factor rather than the target window's scale factor.
            let primary_scale = app
                .primary_monitor()
                .ok()
                .flatten()
                .map_or(pet_scale, |m| m.scale_factor().max(0.5));

            let cx = cursor_phys.x / primary_scale;
            let cy = cursor_phys.y / primary_scale;
            let pet_x = f64::from(pet_pos_phys.x) / pet_scale;
            let pet_y = f64::from(pet_pos_phys.y) / pet_scale;
            let pet_w = f64::from(pet_size_phys.width) / pet_scale;
            let pet_h = f64::from(pet_size_phys.height) / pet_scale;

            let now = Instant::now();
            if last_cursor.is_none_or(|(lx, ly)| (lx - cx).hypot(ly - cy) > 1.5) {
                last_cursor = Some((cx, cy));
                last_move_at = now;
            }

            let app_state = app.state::<HomieAppState>();
            let runtime = app_state.runtime().clone();
            let avatar_size = runtime.avatar_size();
            let tray_open = app_state.pet_overlay_snapshot().tray != PetTrayMode::Closed;
            let pet_focused = pet.is_focused().unwrap_or(false);
            let over_satellite = cursor_in_visible_window(&app, WINDOW_PET_TRAY, cx, cy, 12.0)
                || cursor_in_visible_window(&app, WINDOW_PET_BUBBLE, cx, cy, 12.0);
            let snapshot = runtime.avatar_snapshot();

            // Local cursor coordinates relative to the immutable tight `pet` window top-left corner.
            let local_x = cx - pet_x;
            let local_y = cy - pet_y;

            // Compute next edge-dock peek state when docked to Left or Right edge.
            let next_dock = evaluate_dock_peek(
                snapshot.dock,
                local_x,
                local_y,
                pet_w,
                pet_h,
                avatar_size,
                pet_focused || tray_open || over_satellite,
                now,
                &mut leave_peek_at,
            );

            // Compute smooth normalized global gaze vector (freezes neutral in DND or after idle).
            let gaze = if snapshot.dnd || now.duration_since(last_move_at) > CURSOR_IDLE_RELAX {
                AvatarGaze::default()
            } else {
                let center_x = pet_x + pet_w * 0.5;
                let center_y = pet_y + pet_h * 0.5;
                let offset_x = cx - center_x;
                let offset_y = cy - center_y;
                let dist = offset_x.hypot(offset_y);
                #[allow(clippy::cast_possible_truncation)]
                AvatarGaze {
                    dx: (offset_x / GAZE_RADIUS_PT).clamp(-1.0, 1.0) as f32,
                    dy: (offset_y / GAZE_RADIUS_PT).clamp(-1.0, 1.0) as f32,
                    is_near: dist <= NEAR_RADIUS_PT,
                }
            };

            let dock_update = (next_dock != snapshot.dock).then_some(next_dock);
            let _ = runtime.update_gaze_and_dock(gaze, dock_update);
        }
    });
}

fn cursor_in_visible_window(app: &AppHandle, label: &str, cx: f64, cy: f64, pad: f64) -> bool {
    let Some(win) = app.get_webview_window(label) else {
        return false;
    };
    if !win.is_visible().unwrap_or(false) {
        return false;
    }
    let (Ok(pos), Ok(size)) = (win.outer_position(), win.outer_size()) else {
        return false;
    };
    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);
    let x = f64::from(pos.x) / scale;
    let y = f64::from(pos.y) / scale;
    let w = f64::from(size.width) / scale;
    let h = f64::from(size.height) / scale;
    cx >= x - pad && cx <= x + w + pad && cy >= y - pad && cy <= y + h + pad
}

#[allow(clippy::too_many_arguments)]
fn evaluate_dock_peek(
    current: PetDockState,
    local_x: f64,
    local_y: f64,
    pet_w: f64,
    pet_h: f64,
    avatar_size: u16,
    keep_peeking: bool,
    now: Instant,
    leave_peek_at: &mut Option<Instant>,
) -> PetDockState {
    if current.side == PetDockSide::None {
        *leave_peek_at = None;
        return current;
    }

    if keep_peeking && current.peeking {
        *leave_peek_at = None;
        return current;
    }

    let trigger_depth = (f64::from(avatar_size) * 0.58).max(PEEK_TRIGGER_MIN_DEPTH_PT);
    let in_vertical_band = local_y >= -8.0 && local_y <= pet_h + 16.0;
    let in_trigger_zone = match current.side {
        PetDockSide::Left => in_vertical_band && (-12.0..=trigger_depth).contains(&local_x),
        PetDockSide::Right => {
            in_vertical_band && (pet_w - trigger_depth..=pet_w + 12.0).contains(&local_x)
        }
        PetDockSide::None => false,
    };
    let in_full_stage =
        local_x >= -12.0 && local_x <= pet_w + 12.0 && local_y >= -8.0 && local_y <= pet_h + 16.0;

    if current.peeking {
        if in_full_stage {
            *leave_peek_at = None;
            current
        } else {
            let started = *leave_peek_at.get_or_insert(now);
            if now.duration_since(started) >= PEEK_TUCK_DELAY {
                *leave_peek_at = None;
                PetDockState {
                    side: current.side,
                    peeking: false,
                }
            } else {
                current
            }
        }
    } else if in_trigger_zone {
        *leave_peek_at = None;
        PetDockState {
            side: current.side,
            peeking: true,
        }
    } else {
        *leave_peek_at = None;
        current
    }
}
