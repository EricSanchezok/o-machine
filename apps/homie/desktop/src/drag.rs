// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native 120Hz OS-cursor window dragging and Pet click-vs-hold-vs-drag arbitration.
//!
//! Bypasses both `tao 0.38.0`'s macOS `drag_window()` teleport bug and `WebKit`'s `WKWebView`
//! `setPointerCapture` / `PointerEvent.screenX` quirks by tracking live desktop cursor positions
//! directly from `AppHandle::cursor_position()` and reading hardware button release state via
//! safe `objc2_app_kit::NSEvent::pressedMouseButtons()` on macOS.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use o_machine_homie_core::contract::{AvatarInteraction, PetDockSide, WindowDragOutcome};
use tauri::{AppHandle, LogicalPosition, Manager as _, WebviewWindow};

use crate::app::HomieAppState;
use crate::windows::{self, WINDOW_PET};

const DRAG_TICK: Duration = Duration::from_millis(8);
const MAX_DRAG_DURATION: Duration = Duration::from_secs(60);
const DRAG_ACTIVATION_PT: f64 = 4.5;
const CLICK_MAX_HOLD_MS: u32 = 320;
const BUTTON_FALLBACK_TIMEOUT: Duration = Duration::from_millis(120);
const SHAKE_MIN_STEP_PT: f64 = 10.0;
const SHAKE_WINDOW: Duration = Duration::from_millis(750);
const SHAKE_FLIPS_TO_DIZZY: u8 = 3;

static ACTIVE_DRAG_GEN: AtomicU64 = AtomicU64::new(0);
static IS_DRAGGING: AtomicBool = AtomicBool::new(false);
static ACTIVE_DRAG_LABEL: Mutex<Option<String>> = Mutex::new(None);

struct DragActiveGuard {
    generation: u64,
}

impl Drop for DragActiveGuard {
    fn drop(&mut self) {
        if ACTIVE_DRAG_GEN.load(Ordering::Acquire) == self.generation {
            IS_DRAGGING.store(false, Ordering::Release);
            if let Ok(mut guard) = ACTIVE_DRAG_LABEL.lock() {
                *guard = None;
            }
        }
    }
}

/// Returns `true` while either desktop window is actively tracking a native OS-cursor drag.
#[inline]
pub fn is_dragging() -> bool {
    IS_DRAGGING.load(Ordering::Acquire)
}

/// Immediately stops any in-flight native OS-cursor window drag.
pub fn cancel_active_drag(source: &'static str) {
    let prev_gen = ACTIVE_DRAG_GEN.fetch_add(1, Ordering::AcqRel);
    let was_dragging = IS_DRAGGING.swap(false, Ordering::AcqRel);
    let prev_label = ACTIVE_DRAG_LABEL
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    if was_dragging {
        tracing::debug!(
            source,
            label = prev_label.as_deref().unwrap_or("none"),
            generation = prev_gen,
            btn_raw = raw_pressed_mouse_buttons(),
            "homie drag cancelled"
        );
    }
}

/// Stops an in-flight drag ONLY if it belongs to `window_label` (preventing a blurring sibling
/// window like `panel` from killing a newly started drag on `pet`, or vice versa).
pub fn cancel_active_drag_for(window_label: &str) {
    let matches = ACTIVE_DRAG_LABEL
        .lock()
        .is_ok_and(|guard| guard.as_deref() == Some(window_label));
    if matches {
        cancel_active_drag("window_blur");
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
    generation: u64,
    started_at: Instant,
    saw_button_down: &mut bool,
) -> Option<&'static str> {
    if ACTIVE_DRAG_GEN.load(Ordering::Acquire) != generation {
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
    shake: ShakeTracker,
}

impl DragStepState {
    fn step(
        &mut self,
        app: &AppHandle,
        window: &WebviewWindow,
        generation: u64,
        ticks: u32,
        cursor: Point,
    ) {
        let step_x = cursor.x - self.prev_cursor.x;
        let step_y = cursor.y - self.prev_cursor.y;
        self.prev_cursor = cursor;
        self.moved_dist += step_x.hypot(step_y);

        let offset_x = cursor.x - self.origin_cursor.x;
        let offset_y = cursor.y - self.origin_cursor.y;
        if !self.moved && offset_x.hypot(offset_y) >= DRAG_ACTIVATION_PT {
            self.moved = true;
            tracing::debug!(
                label = window.label(),
                generation,
                ticks,
                offset_x,
                offset_y,
                btn_raw = raw_pressed_mouse_buttons(),
                "homie drag activated"
            );
            if window.label() == WINDOW_PET {
                let app_state = app.state::<HomieAppState>();
                let _ = app_state.runtime().set_pet_dock(PetDockSide::None, false);
            }
        }
        if self.moved {
            self.shake.record(step_x, Instant::now());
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
        }
    }
}

/// Tracks a native OS-cursor press/drag on `window` until mouse button release or cancellation.
///
/// For Box 1 (`pet`), also arbitrates crisp clicks (toggle anchored Panel + `AvatarInteraction::Click`),
/// long holds (preserve `BoopFace` native `press-squeeze`), and drags (120Hz reposition + edge-dock snap).
pub async fn track_window_drag(app: AppHandle, window: WebviewWindow) -> WindowDragOutcome {
    let generation = ACTIVE_DRAG_GEN
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    IS_DRAGGING.store(true, Ordering::Release);
    if let Ok(mut guard) = ACTIVE_DRAG_LABEL.lock() {
        *guard = Some(window.label().to_owned());
    }
    let _guard = DragActiveGuard { generation };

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
        shake: ShakeTracker::default(),
    };
    let mut saw_button_down = primary_mouse_button_down();
    let mut ticks: u32 = 0;
    let mut interval = tokio::time::interval(DRAG_TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let stop_reason = loop {
        if let Some(reason) = poll_stop_reason(generation, started_at, &mut saw_button_down) {
            break reason;
        }
        ticks = ticks.saturating_add(1);
        if let Some(cursor) = logical_cursor(&app, win_scale) {
            state.step(&app, &window, generation, ticks, cursor);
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
    finalize_pet_release(&app, window.label(), state.moved, hold_ms);

    WindowDragOutcome {
        moved: state.moved,
        moved_dist: state.moved_dist,
        hold_ms,
        shook: state.shake.shook,
    }
}

fn finalize_pet_release(app: &AppHandle, label: &str, moved: bool, hold_ms: u32) {
    if label != WINDOW_PET {
        return;
    }
    let app_state = app.state::<HomieAppState>();
    let runtime = app_state.runtime();
    if moved {
        let side = windows::sync_pet_dock(app);
        let _ = runtime.set_pet_dock(side, side != PetDockSide::None);
    } else if hold_ms < CLICK_MAX_HOLD_MS {
        windows::toggle_panel_near_pet(app);
        let _ = runtime.interact_avatar(&AvatarInteraction::Click);
    }
}
