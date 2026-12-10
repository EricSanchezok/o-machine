// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native 120Hz OS-cursor window dragging with live tactile pendulum tilt and pre-release
//! magnetic screen-edge preview for Box 1 (`pet`).
//!
//! Bypasses both `tao 0.38.0`'s macOS `drag_window()` teleport bug and `WebKit`'s `WKWebView`
//! `setPointerCapture` / `PointerEvent.screenX` quirks by tracking live desktop cursor positions
//! directly from `AppHandle::cursor_position()` and reading hardware button release state via
//! safe `objc2_app_kit::NSEvent::pressedMouseButtons()` on macOS.

use std::sync::Arc;
use std::time::{Duration, Instant};

use o_machine_homie_core::contract::{
    EVENT_WINDOW_PET_DRAG, PetDockSide, PetDragFeedback, WindowDragOutcome,
};
use tauri::{AppHandle, Emitter as _, LogicalPosition, Manager as _, WebviewWindow};

use crate::app::{DesktopDragState, HomieAppState};
use crate::windows::{self, PET_COMPACT_WIDTH_PT, WINDOW_PET};

const DRAG_TICK: Duration = Duration::from_millis(8);
const MAX_DRAG_DURATION: Duration = Duration::from_secs(60);
const DRAG_ACTIVATION_PT: f64 = 4.0;
const DRAG_FEEDBACK_INTERVAL: Duration = Duration::from_millis(32);
const BUTTON_FALLBACK_TIMEOUT: Duration = Duration::from_millis(120);
const SHAKE_MIN_STEP_PT: f64 = 10.0;
const SHAKE_WINDOW: Duration = Duration::from_millis(750);
const SHAKE_FLIPS_TO_DIZZY: u8 = 3;
const MAX_TILT_DEG: f64 = 13.0;

struct DragActiveGuard {
    drag_state: Arc<DesktopDragState>,
    generation: u64,
}

impl Drop for DragActiveGuard {
    fn drop(&mut self) {
        self.drag_state.finish_if_current(self.generation);
    }
}

/// Immediately stops any in-flight native OS-cursor window drag.
pub fn cancel_active_drag(app: &AppHandle, source: &'static str) {
    if let Some((label, prev_gen)) = app.state::<HomieAppState>().drag_state().cancel() {
        tracing::debug!(
            source,
            label = label.as_str(),
            generation = prev_gen,
            btn_raw = raw_pressed_mouse_buttons(),
            "homie drag cancelled"
        );
    }
}

/// Stops an in-flight drag ONLY if it belongs to `window_label` (preventing a blurring sibling
/// window like `panel` from killing a newly started drag on `pet`, or vice versa).
pub fn cancel_active_drag_for(app: &AppHandle, window_label: &str) {
    if let Some((label, prev_gen)) = app
        .state::<HomieAppState>()
        .drag_state()
        .cancel_for(window_label)
    {
        tracing::debug!(
            source = "window_blur",
            label = label.as_str(),
            generation = prev_gen,
            btn_raw = raw_pressed_mouse_buttons(),
            "homie drag cancelled"
        );
    }
}

#[cfg(target_os = "macos")]
fn raw_pressed_mouse_buttons() -> usize {
    objc2_app_kit::NSEvent::pressedMouseButtons()
}

#[cfg(not(target_os = "macos"))]
fn raw_pressed_mouse_buttons() -> usize {
    1
}

#[cfg(target_os = "macos")]
fn primary_mouse_button_down() -> bool {
    (raw_pressed_mouse_buttons() & 1) != 0
}

#[cfg(not(target_os = "macos"))]
fn primary_mouse_button_down() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}

fn logical_cursor(app: &AppHandle, fallback_scale: f64) -> Option<Point> {
    let cursor_phys = app.cursor_position().ok()?;
    let primary_scale = app
        .primary_monitor()
        .ok()
        .flatten()
        .map_or(fallback_scale, |m| m.scale_factor().max(0.5));
    Some(Point {
        x: cursor_phys.x / primary_scale,
        y: cursor_phys.y / primary_scale,
    })
}

fn emit_pet_drag_feedback(app: &AppHandle, feedback: PetDragFeedback) {
    let _ = app.emit_to(WINDOW_PET, EVENT_WINDOW_PET_DRAG, feedback);
}

#[derive(Default)]
struct ShakeTracker {
    last_dir: i8,
    flips: u8,
    window_start: Option<Instant>,
    shook: bool,
}

impl ShakeTracker {
    fn record(&mut self, step_x: f64, now: Instant) {
        if self.shook || step_x.abs() < SHAKE_MIN_STEP_PT {
            return;
        }
        let dir: i8 = if step_x > 0.0 { 1 } else { -1 };
        let expired = self
            .window_start
            .is_none_or(|start| now.duration_since(start) > SHAKE_WINDOW);
        if expired {
            self.window_start = Some(now);
            self.flips = 0;
            self.last_dir = dir;
            return;
        }
        if self.last_dir != 0 && dir != self.last_dir {
            self.flips = self.flips.saturating_add(1);
            if self.flips >= SHAKE_FLIPS_TO_DIZZY {
                self.shook = true;
            }
        }
        self.last_dir = dir;
    }
}

fn poll_stop_reason(
    drag_state: &DesktopDragState,
    generation: u64,
    started_at: Instant,
    saw_button_down: &mut bool,
) -> Option<&'static str> {
    if !drag_state.is_current(generation) {
        return Some("cancelled_gen");
    }
    if started_at.elapsed() >= MAX_DRAG_DURATION {
        return Some("max_duration");
    }
    if primary_mouse_button_down() {
        *saw_button_down = true;
        None
    } else if *saw_button_down {
        Some("hw_button_up")
    } else if started_at.elapsed() >= BUTTON_FALLBACK_TIMEOUT {
        Some("hw_button_never_down")
    } else {
        None
    }
}

struct DragStepState {
    origin_cursor: Point,
    origin_win: Point,
    prev_cursor: Point,
    last_sent: Option<Point>,
    moved: bool,
    moved_dist: f64,
    smoothed_vx: f64,
    last_feedback_at: Instant,
    last_near_edge: PetDockSide,
    last_tilt_sent: f32,
    shake: ShakeTracker,
}

impl DragStepState {
    fn step(
        &mut self,
        app: &AppHandle,
        window: &WebviewWindow,
        win_scale: f64,
        generation: u64,
        ticks: u32,
        cursor: Point,
    ) {
        let step_x = cursor.x - self.prev_cursor.x;
        let step_y = cursor.y - self.prev_cursor.y;
        self.prev_cursor = cursor;
        self.moved_dist += step_x.hypot(step_y);

        let is_pet = window.label() == WINDOW_PET;
        let mut offset_x = cursor.x - self.origin_cursor.x;
        let mut offset_y = cursor.y - self.origin_cursor.y;
        let mut just_activated = false;

        if !self.moved && offset_x.hypot(offset_y) >= DRAG_ACTIVATION_PT {
            self.moved = true;
            just_activated = true;
            tracing::debug!(
                label = window.label(),
                generation,
                ticks,
                offset_x,
                offset_y,
                btn_raw = raw_pressed_mouse_buttons(),
                "homie drag activated"
            );
            if is_pet {
                let app_state = app.state::<HomieAppState>();
                if app_state.pet_layout().is_expanded() {
                    windows::set_pet_tray_expanded(app, false);
                    // Re-anchor smoothly to the freshly collapsed frame so there is zero 14pt hop.
                    if let Ok(collapsed_phys) = window.outer_position() {
                        self.origin_win = Point {
                            x: f64::from(collapsed_phys.x) / win_scale,
                            y: f64::from(collapsed_phys.y) / win_scale,
                        };
                        self.origin_cursor = cursor;
                        offset_x = 0.0;
                        offset_y = 0.0;
                    }
                }
                let _ = app_state.runtime().set_pet_dock(PetDockSide::None, false);
            }
        }

        if self.moved {
            let now = Instant::now();
            self.shake.record(step_x, now);
            self.smoothed_vx = self.smoothed_vx * 0.72 + step_x * 0.28;

            let next = Point {
                x: (self.origin_win.x + offset_x).round(),
                y: (self.origin_win.y + offset_y).round(),
            };
            if self.last_sent != Some(next) {
                self.last_sent = Some(next);
                if let Err(err) = window.set_position(LogicalPosition::new(next.x, next.y)) {
                    tracing::warn!(
                        error = %err,
                        label = window.label(),
                        "homie drag set_position failed"
                    );
                }
            }

            if is_pet {
                #[allow(clippy::cast_possible_truncation)]
                let tilt_deg = (self.smoothed_vx * 0.85).clamp(-MAX_TILT_DEG, MAX_TILT_DEG) as f32;
                let near_edge = windows::detect_near_edge(window, next.x, PET_COMPACT_WIDTH_PT);
                let edge_changed = near_edge != self.last_near_edge;
                let tilt_changed = (tilt_deg - self.last_tilt_sent).abs() >= 0.4;
                if just_activated
                    || edge_changed
                    || (tilt_changed
                        && now.duration_since(self.last_feedback_at) >= DRAG_FEEDBACK_INTERVAL)
                {
                    self.last_feedback_at = now;
                    self.last_near_edge = near_edge;
                    self.last_tilt_sent = tilt_deg;
                    emit_pet_drag_feedback(
                        app,
                        PetDragFeedback {
                            lifting: true,
                            tilt_deg,
                            near_edge,
                        },
                    );
                }
            }
        }
    }
}

/// Tracks a native OS-cursor press/drag on `window` until mouse button release or cancellation.
///
/// For Box 1 (`pet`), immediately lifts on `>= 4pt` travel with velocity-driven tilt & magnetic
/// edge preview (`EVENT_WINDOW_PET_DRAG`), and snaps flush to left/right screen edges on release.
/// Stationary clicks and holds are returned cleanly via [`WindowDragOutcome`] so `PetSurface`
/// arbitrates Tap (Pet Action Bar) vs Hold (`BoopFace` `press-squeeze`) without ever forcing `panel`.
pub async fn track_window_drag(app: AppHandle, window: WebviewWindow) -> WindowDragOutcome {
    let drag_state = Arc::clone(app.state::<HomieAppState>().drag_state());
    let generation = drag_state.begin(window.label());
    let _guard = DragActiveGuard {
        drag_state: Arc::clone(&drag_state),
        generation,
    };

    let win_scale = window.scale_factor().unwrap_or(1.0).max(0.5);
    let Ok(win_pos_phys) = window.outer_position() else {
        tracing::warn!(
            label = window.label(),
            "homie drag aborted: outer_position failed"
        );
        return WindowDragOutcome::default();
    };
    let Some(origin_cursor) = logical_cursor(&app, win_scale) else {
        tracing::warn!(
            label = window.label(),
            "homie drag aborted: cursor_position failed"
        );
        return WindowDragOutcome::default();
    };

    let origin_win = Point {
        x: f64::from(win_pos_phys.x) / win_scale,
        y: f64::from(win_pos_phys.y) / win_scale,
    };
    let started_at = Instant::now();
    tracing::debug!(
        label = window.label(),
        generation,
        win_scale,
        origin_win_x = origin_win.x,
        origin_win_y = origin_win.y,
        origin_cx = origin_cursor.x,
        origin_cy = origin_cursor.y,
        btn_raw = raw_pressed_mouse_buttons(),
        "homie drag started"
    );

    let mut state = DragStepState {
        origin_cursor,
        origin_win,
        prev_cursor: origin_cursor,
        last_sent: None,
        moved: false,
        moved_dist: 0.0,
        smoothed_vx: 0.0,
        last_feedback_at: started_at,
        last_near_edge: PetDockSide::None,
        last_tilt_sent: 0.0,
        shake: ShakeTracker::default(),
    };
    let mut saw_button_down = primary_mouse_button_down();
    let mut ticks: u32 = 0;
    let mut interval = tokio::time::interval(DRAG_TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let stop_reason = loop {
        if let Some(reason) =
            poll_stop_reason(&drag_state, generation, started_at, &mut saw_button_down)
        {
            break reason;
        }
        ticks = ticks.saturating_add(1);
        if let Some(cursor) = logical_cursor(&app, win_scale) {
            state.step(&app, &window, win_scale, generation, ticks, cursor);
        }
        interval.tick().await;
    };

    let hold_ms = u32::try_from(started_at.elapsed().as_millis()).unwrap_or(u32::MAX);
    tracing::debug!(
        label = window.label(),
        generation,
        stop_reason,
        ticks,
        moved = state.moved,
        moved_dist = state.moved_dist,
        hold_ms,
        saw_button_down,
        end_btn_raw = raw_pressed_mouse_buttons(),
        "homie drag finished"
    );
    finalize_pet_release(&app, window.label(), state.moved);

    WindowDragOutcome {
        moved: state.moved,
        moved_dist: state.moved_dist,
        hold_ms,
        shook: state.shake.shook,
    }
}

fn finalize_pet_release(app: &AppHandle, label: &str, moved: bool) {
    if label != WINDOW_PET || !moved {
        return;
    }
    emit_pet_drag_feedback(app, PetDragFeedback::default());
    let app_state = app.state::<HomieAppState>();
    let runtime = app_state.runtime();
    let side = windows::sync_pet_dock(app);
    let _ = runtime.set_pet_dock(side, side != PetDockSide::None);
}
