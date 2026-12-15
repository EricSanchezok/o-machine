// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Low-power adaptive global cursor gaze sampler and edge-dock peek detector for Box 1 (`pet`).
//!
//! Batches all required OS window queries into a single asynchronous `run_on_main_thread` hop
//! (never blocking Tokio worker threads), caches `pet` / monitor geometry between move/resize
//! events, skips satellite hit-testing entirely when floating undocked, downclocks automatically
//! from 20Hz (`50ms`) to 3.3Hz (`300ms`) when idle and 1Hz (`1000ms`) when hidden or sleeping,
//! and polls `panel` OS chrome fallback (`sync_panel_state`) at most once per second.

use std::time::{Duration, Instant};

use o_machine_homie_core::contract::{
    AvatarGaze, DesktopWorkArea, PetBodyRect, PetDockSide, PetDockState, PetTrayMode,
};
use tauri::{AppHandle, Manager as _};

use crate::app::{HomieAppState, WindowBounds};
use crate::windows::{self, WINDOW_PANEL, WINDOW_PET, WINDOW_PET_BUBBLE, WINDOW_PET_TRAY};

/// Active cursor tracking cadence (`20Hz`) while pointer is moving or peeking out from an edge.
pub const GAZE_ACTIVE_INTERVAL: Duration = Duration::from_millis(50);
/// Idle floating/tucked cadence (`3.3Hz`) once pointer has been stationary beyond relax window.
pub const GAZE_IDLE_INTERVAL: Duration = Duration::from_millis(300);
/// Deep sleep cadence (`1Hz`) when `pet` is hidden or sleeping undocked in DND.
pub const GAZE_SLEEP_INTERVAL: Duration = Duration::from_millis(1_000);

const GEOMETRY_CACHE_TTL: Duration = Duration::from_secs(2);
const PANEL_FALLBACK_SYNC_INTERVAL: Duration = Duration::from_secs(1);
const GAZE_RADIUS_PT: f64 = 480.0;
const NEAR_RADIUS_PT: f64 = 135.0;
const CURSOR_IDLE_RELAX: Duration = Duration::from_secs(6);
const PEEK_TUCK_DELAY: Duration = Duration::from_millis(1_100);
const PEEK_TRIGGER_MIN_DEPTH_PT: f64 = 52.0;

/// Pure cadence selector determining the next sleep duration for the adaptive gaze loop.
#[must_use]
pub const fn next_gaze_poll_interval(
    pet_visible: bool,
    dnd: bool,
    dock: PetDockState,
    cursor_idle: bool,
) -> Duration {
    if !pet_visible {
        return GAZE_SLEEP_INTERVAL;
    }
    if !cursor_idle || dock.peeking {
        return GAZE_ACTIVE_INTERVAL;
    }
    if dnd && matches!(dock.side, PetDockSide::None) {
        return GAZE_SLEEP_INTERVAL;
    }
    GAZE_IDLE_INTERVAL
}

type SatellitePair = (WindowBounds, WindowBounds);

struct BatchedTickSample {
    pet_visible: bool,
    cursor_phys: Option<(f64, f64)>,
    refreshed_geometry: Option<RefreshedGeometry>,
    satellites: Option<SatellitePair>,
    pet_focused: bool,
    panel_flags: Option<(bool, bool)>,
}

struct RefreshedGeometry {
    pet_rect: PetBodyRect,
    work_area: Option<DesktopWorkArea>,
    primary_scale: f64,
    satellites: Option<SatellitePair>,
}

struct GazeLoopState {
    last_cursor: Option<(f64, f64)>,
    last_move_at: Instant,
    leave_peek_at: Option<Instant>,
    last_panel_sync: Instant,
}

impl GazeLoopState {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            last_cursor: None,
            last_move_at: now,
            leave_peek_at: None,
            last_panel_sync: now.checked_sub(PANEL_FALLBACK_SYNC_INTERVAL).unwrap_or(now),
        }
    }
}

/// Spawns the adaptive low-power global cursor gaze & edge-dock peek sampler.
///
/// Deliberately avoids toggling `NSWindow::setIgnoresMouseEvents(true/false)` at runtime: on
/// macOS 26 (`WKWebView` inside a transparent `NSWindow`), toggling `setIgnoresMouseEvents(true)`
/// and back to `false` permanently stalls subsequent `WebView` pointer delivery.
pub(crate) fn spawn_gaze_sampler(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut loop_state = GazeLoopState::new();
        let mut next_delay = GAZE_ACTIVE_INTERVAL;
        loop {
            tokio::time::sleep(next_delay).await;
            if app.state::<HomieAppState>().is_shutting_down() {
                break;
            }
            next_delay = step_gaze_tick(&app, &mut loop_state).await;
        }
    });
}

async fn step_gaze_tick(app: &AppHandle, state: &mut GazeLoopState) -> Duration {
    let now = Instant::now();
    let app_state = app.state::<HomieAppState>();
    let (dnd, dock, avatar_size) = app_state.runtime().gaze_context();
    let is_peeking = dock.peeking;
    let need_panel_sync =
        now.saturating_duration_since(state.last_panel_sync) >= PANEL_FALLBACK_SYNC_INTERVAL;
    let (cached_rect, cached_scale, cache_fresh) = app_state.with_geometry(|geo| {
        (
            geo.pet_rect,
            geo.primary_scale,
            geo.is_fresh(now, GEOMETRY_CACHE_TTL),
        )
    });

    let Some(sample) = sample_desktop_tick(
        app,
        !cache_fresh,
        is_peeking,
        need_panel_sync,
        cached_scale.unwrap_or(1.0),
    )
    .await
    else {
        return GAZE_SLEEP_INTERVAL;
    };

    if let Some((visible_unminimized, focused)) = sample.panel_flags {
        state.last_panel_sync = now;
        windows::apply_panel_os_flags(app, visible_unminimized, focused, now);
    }

    if !sample.pet_visible {
        app_state.with_geometry(|geo| {
            geo.pet_visible = false;
        });
        return next_gaze_poll_interval(false, dnd, dock, true);
    }

    let Some((pet_rect, primary_scale, satellites)) =
        reconcile_tick_geometry(&app_state, &sample, cached_rect, cached_scale, now)
    else {
        return GAZE_IDLE_INTERVAL;
    };

    let Some((cursor_phys_x, cursor_phys_y)) = sample.cursor_phys else {
        return GAZE_IDLE_INTERVAL;
    };

    let cx = cursor_phys_x / primary_scale;
    let cy = cursor_phys_y / primary_scale;
    if state
        .last_cursor
        .is_none_or(|(lx, ly)| (lx - cx).hypot(ly - cy) > 1.5)
    {
        state.last_cursor = Some((cx, cy));
        state.last_move_at = now;
    }
    let cursor_idle = now.saturating_duration_since(state.last_move_at) > CURSOR_IDLE_RELAX;

    let over_satellite = is_peeking
        && satellites.is_some_and(|(tray, bubble)| {
            tray.contains_point(cx, cy, 12.0) || bubble.contains_point(cx, cy, 12.0)
        });
    let next_dock = if dock.side == PetDockSide::None {
        state.leave_peek_at = None;
        dock
    } else {
        let tray_open = app_state.pet_overlay_snapshot().tray != PetTrayMode::Closed;
        evaluate_dock_peek(
            dock,
            cx - pet_rect.x,
            cy - pet_rect.y,
            pet_rect.width,
            pet_rect.height,
            avatar_size,
            sample.pet_focused || tray_open || over_satellite,
            now,
            &mut state.leave_peek_at,
        )
    };

    let gaze = compute_avatar_gaze(pet_rect, cx, cy, dnd || cursor_idle);
    let dock_update = (next_dock != dock).then_some(next_dock);
    let _ = app_state.runtime().update_gaze_and_dock(gaze, dock_update);
    next_gaze_poll_interval(true, dnd, next_dock, cursor_idle)
}

fn reconcile_tick_geometry(
    app_state: &HomieAppState,
    sample: &BatchedTickSample,
    cached_rect: Option<PetBodyRect>,
    cached_scale: Option<f64>,
    now: Instant,
) -> Option<(PetBodyRect, f64, Option<SatellitePair>)> {
    if let Some(fresh) = sample.refreshed_geometry.as_ref() {
        app_state.with_geometry(|geo| {
            geo.record_pet_snapshot(
                true,
                Some(fresh.pet_rect),
                fresh.work_area,
                Some(fresh.primary_scale),
                now,
            );
            if let Some((tray, bubble)) = fresh.satellites {
                geo.tray = tray;
                geo.bubble = bubble;
            }
        });
        Some((fresh.pet_rect, fresh.primary_scale, fresh.satellites))
    } else {
        let rect = cached_rect?;
        app_state.with_geometry(|geo| {
            geo.pet_visible = true;
        });
        Some((rect, cached_scale.unwrap_or(1.0), sample.satellites))
    }
}

fn compute_avatar_gaze(pet_rect: PetBodyRect, cx: f64, cy: f64, relax: bool) -> AvatarGaze {
    if relax {
        return AvatarGaze::default();
    }
    let center_x = pet_rect.x + pet_rect.width * 0.5;
    let center_y = pet_rect.y + pet_rect.height * 0.5;
    let offset_x = cx - center_x;
    let offset_y = cy - center_y;
    let dist = offset_x.hypot(offset_y);
    #[allow(clippy::cast_possible_truncation)]
    AvatarGaze {
        dx: (offset_x / GAZE_RADIUS_PT).clamp(-1.0, 1.0) as f32,
        dy: (offset_y / GAZE_RADIUS_PT).clamp(-1.0, 1.0) as f32,
        is_near: dist <= NEAR_RADIUS_PT,
    }
}

/// Executes all OS window/cursor getters required for one sampler tick inside a single
/// `run_on_main_thread` closure so Tokio workers never block and `AppKit` hops collapse from
/// `10..16` down to `1`.
async fn sample_desktop_tick(
    app: &AppHandle,
    refresh_geometry: bool,
    check_peeking_keepalive: bool,
    read_panel_flags: bool,
    fallback_scale: f64,
) -> Option<BatchedTickSample> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let handle = app.clone();
    if app
        .run_on_main_thread(move || {
            let panel_flags = if read_panel_flags {
                handle.get_webview_window(WINDOW_PANEL).map(|panel| {
                    let visible_unminimized = panel.is_visible().unwrap_or(false)
                        && !panel.is_minimized().unwrap_or(false);
                    let focused = visible_unminimized && panel.is_focused().unwrap_or(false);
                    (visible_unminimized, focused)
                })
            } else {
                None
            };

            let Some(pet) = handle.get_webview_window(WINDOW_PET) else {
                let _ = tx.send(BatchedTickSample {
                    pet_visible: false,
                    cursor_phys: None,
                    refreshed_geometry: None,
                    satellites: None,
                    pet_focused: false,
                    panel_flags,
                });
                return;
            };
            let pet_visible = pet.is_visible().unwrap_or(false);
            if !pet_visible {
                let _ = tx.send(BatchedTickSample {
                    pet_visible: false,
                    cursor_phys: None,
                    refreshed_geometry: None,
                    satellites: None,
                    pet_focused: false,
                    panel_flags,
                });
                return;
            }

            let cursor_phys = handle.cursor_position().ok().map(|p| (p.x, p.y));
            let pet_focused = check_peeking_keepalive && pet.is_focused().unwrap_or(false);
            let satellites = check_peeking_keepalive.then(|| {
                (
                    read_window_bounds(&handle, WINDOW_PET_TRAY),
                    read_window_bounds(&handle, WINDOW_PET_BUBBLE),
                )
            });

            let refreshed_geometry = if refresh_geometry {
                read_pet_geometry(&handle, &pet, satellites, fallback_scale)
            } else {
                None
            };

            let _ = tx.send(BatchedTickSample {
                pet_visible: true,
                cursor_phys,
                refreshed_geometry,
                satellites,
                pet_focused,
                panel_flags,
            });
        })
        .is_err()
    {
        return None;
    }

    rx.await.ok()
}

fn read_pet_geometry(
    app: &AppHandle,
    pet: &tauri::WebviewWindow,
    satellites: Option<(WindowBounds, WindowBounds)>,
    fallback_scale: f64,
) -> Option<RefreshedGeometry> {
    let pet_pos = pet.outer_position().ok()?;
    let pet_size = pet.outer_size().ok()?;
    let pet_scale = pet.scale_factor().unwrap_or(fallback_scale).max(0.5);
    let primary_scale = app
        .primary_monitor()
        .ok()
        .flatten()
        .map_or(pet_scale, |m| m.scale_factor().max(0.5));
    let work_area = windows::monitor_work_area_logical(pet, pet_scale);
    let pet_rect = PetBodyRect {
        x: f64::from(pet_pos.x) / pet_scale,
        y: f64::from(pet_pos.y) / pet_scale,
        width: f64::from(pet_size.width) / pet_scale,
        height: f64::from(pet_size.height) / pet_scale,
    };
    Some(RefreshedGeometry {
        pet_rect,
        work_area,
        primary_scale,
        satellites,
    })
}

fn read_window_bounds(app: &AppHandle, label: &str) -> WindowBounds {
    let Some(win) = app.get_webview_window(label) else {
        return WindowBounds::default();
    };
    if !win.is_visible().unwrap_or(false) {
        return WindowBounds::default();
    }
    let (Ok(pos), Ok(size)) = (win.outer_position(), win.outer_size()) else {
        return WindowBounds::default();
    };
    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);
    WindowBounds {
        visible: true,
        rect: PetBodyRect {
            x: f64::from(pos.x) / scale,
            y: f64::from(pos.y) / scale,
            width: f64::from(size.width) / scale,
            height: f64::from(size.height) / scale,
        },
    }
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
