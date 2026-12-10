// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Low-power global cursor gaze sampler, edge-dock peek detector, and dynamic click-through
//! hitbox manager for Box 1 (`pet`).

use std::time::{Duration, Instant};

use o_machine_homie_core::contract::{AvatarGaze, PetDockSide, PetDockState};
use tauri::{AppHandle, Manager as _};

use crate::app::HomieAppState;
use crate::windows::WINDOW_PET;

const POLL_INTERVAL: Duration = Duration::from_millis(50);
const GAZE_RADIUS_PT: f64 = 480.0;
const NEAR_RADIUS_PT: f64 = 135.0;
const CURSOR_IDLE_RELAX: Duration = Duration::from_secs(4);
const PEEK_TUCK_DELAY: Duration = Duration::from_millis(1_100);
const PEEK_TRIGGER_DEPTH_PT: f64 = 78.0;

#[derive(Debug, Clone, Copy)]
struct LogicalRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl LogicalRect {
    fn contains(self, px: f64, py: f64) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

/// Spawns the background 20Hz global cursor gaze & smart click-through sampler.
pub fn spawn_gaze_sampler(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(POLL_INTERVAL);
        let mut last_cursor: Option<(f64, f64)> = None;
        let mut last_move_at = Instant::now();
        let mut leave_peek_at: Option<Instant> = None;
        let mut last_ignore_cursor: Option<bool> = None;

        loop {
            interval.tick().await;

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

            let runtime = app.state::<HomieAppState>().runtime().clone();
            let snapshot = runtime.avatar_snapshot();

            // Local cursor coordinates relative to the `pet` window top-left corner.
            let local_x = cx - pet_x;
            let local_y = cy - pet_y;

            // Compute next edge-dock peek state when docked to Left or Right edge.
            let next_dock = evaluate_dock_peek(
                snapshot.dock,
                local_x,
                local_y,
                pet_w,
                pet_h,
                now,
                &mut leave_peek_at,
            );

            // Only enable click-through when the cursor is over a transparent void *inside* the
            // pet window (empty top bubble slot or tucked edge-dock void). Keeping
            // `ignoresMouseEvents = false` while outside the window eliminates the 50ms race where
            // flicking from another app onto Homie clicks straight through to the background app.
            let inside_window =
                local_x >= 0.0 && local_x <= pet_w && local_y >= 0.0 && local_y <= pet_h;
            let interactive = is_over_pet_hit_region(
                local_x,
                local_y,
                pet_w,
                pet_h,
                next_dock,
                snapshot.bubble.is_some(),
            );
            let want_ignore = !crate::drag::is_dragging() && inside_window && !interactive;
            if last_ignore_cursor != Some(want_ignore) {
                if let Err(err) = pet.set_ignore_cursor_events(want_ignore) {
                    tracing::debug!(error = %err, want_ignore, "failed to toggle pet click-through");
                } else {
                    last_ignore_cursor = Some(want_ignore);
                }
            }

            // Compute smooth normalized global gaze vector (freezes neutral in DND or after idle).
            let gaze = if snapshot.dnd || now.duration_since(last_move_at) > CURSOR_IDLE_RELAX {
                AvatarGaze::default()
            } else {
                let center_x = pet_x + pet_w * 0.5;
                let center_y = pet_y + pet_h * 0.64;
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

fn evaluate_dock_peek(
    current: PetDockState,
    local_x: f64,
    local_y: f64,
    pet_w: f64,
    pet_h: f64,
    now: Instant,
    leave_peek_at: &mut Option<Instant>,
) -> PetDockState {
    if current.side == PetDockSide::None {
        *leave_peek_at = None;
        return current;
    }

    let in_vertical_band = local_y >= 48.0 && local_y <= pet_h + 16.0;
    let in_trigger_zone = match current.side {
        PetDockSide::Left => in_vertical_band && (-12.0..=PEEK_TRIGGER_DEPTH_PT).contains(&local_x),
        PetDockSide::Right => {
            in_vertical_band && (pet_w - PEEK_TRIGGER_DEPTH_PT..=pet_w + 12.0).contains(&local_x)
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

fn is_over_pet_hit_region(
    local_x: f64,
    local_y: f64,
    pet_w: f64,
    pet_h: f64,
    dock: PetDockState,
    has_bubble: bool,
) -> bool {
    // Bubble slot at top when an active bubble is visible.
    if has_bubble {
        let bubble_rect = LogicalRect {
            x: 8.0,
            y: 0.0,
            w: (pet_w - 16.0).max(0.0),
            h: 82.0,
        };
        if bubble_rect.contains(local_x, local_y) {
            return true;
        }
    }

    // Active 3D BoopFace companion silhouette hitbox (shrunk strictly to the exposed peek sliver
    // when docked & tucked, padded generously when free-floating or actively peeking).
    let body_rect = match (dock.side, dock.peeking) {
        (PetDockSide::Left, false) => LogicalRect {
            x: 0.0,
            y: 72.0,
            w: PEEK_TRIGGER_DEPTH_PT + 10.0,
            h: (pet_h - 72.0).max(0.0),
        },
        (PetDockSide::Right, false) => LogicalRect {
            x: (pet_w - PEEK_TRIGGER_DEPTH_PT - 10.0).max(0.0),
            y: 72.0,
            w: PEEK_TRIGGER_DEPTH_PT + 10.0,
            h: (pet_h - 72.0).max(0.0),
        },
        _ => LogicalRect {
            x: 0.0,
            y: 56.0,
            w: pet_w,
            h: (pet_h - 56.0).max(0.0),
        },
    };
    body_rect.contains(local_x, local_y)
}
