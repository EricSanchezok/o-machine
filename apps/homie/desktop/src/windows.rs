// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strictly two-window (`pet` + `panel`) lifecycle management, Pet-First startup posture,
//! zero-jump dynamic Pet tray expansion, native OS vibrancy, and edge-dock snapping.

use o_machine_homie_core::contract::{ConnectionState, EVENT_WINDOW_PET_SUMMON, PetDockSide};
use tauri::{
    AppHandle, Emitter as _, LogicalPosition, LogicalSize, Manager as _, WebviewWindow, WindowEvent,
};

use crate::app::HomieAppState;
use crate::{drag, menu};

/// Canonical Tauri window label for Box 1 (ambient floating companion stage).
pub const WINDOW_PET: &str = "pet";
/// Canonical Tauri window label for Box 2 (focused companion panel).
pub const WINDOW_PANEL: &str = "panel";

/// Compact resting dimensions of Box 1 (`pet`): `84pt` bubble slot + `184pt` 3D avatar stage.
pub(crate) const PET_COMPACT_WIDTH_PT: f64 = 260.0;
pub(crate) const PET_COMPACT_HEIGHT_PT: f64 = 268.0;
/// Expanded dimensions when `PetActionBar` or `PetMiniComposer` (`108pt` bottom slot) is open.
pub(crate) const PET_EXPANDED_WIDTH_PT: f64 = 288.0;
pub(crate) const PET_EXPANDED_HEIGHT_PT: f64 = 376.0;
/// Constant vertical offset from window top to Homie's eye/head center (`84 + 92 = 176pt`).
pub(crate) const PET_AVATAR_CENTER_Y_PT: f64 = 176.0;
/// Unified left/right horizontal edge threshold for both magnetic drag preview and release snap.
pub(crate) const EDGE_SNAP_THRESHOLD_PT: f64 = 32.0;

const PANEL_GAP_PT: f64 = 14.0;
const SCREEN_MARGIN_PT: f64 = 16.0;
const TRAY_BOTTOM_MARGIN_PT: f64 = 8.0;
const FIRST_RUN_PET_MARGIN_PT: f64 = 28.0;
const UNDOCK_INSET_PT: f64 = 56.0;

#[derive(Debug, Clone, Copy)]
struct WorkAreaLogical {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

fn monitor_work_area_logical(win: &WebviewWindow, scale: f64) -> Option<WorkAreaLogical> {
    let monitor = win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| win.primary_monitor().ok().flatten())?;
    let area = monitor.work_area();
    let left = f64::from(area.position.x) / scale;
    let top = f64::from(area.position.y) / scale;
    let width = f64::from(area.size.width) / scale;
    let height = f64::from(area.size.height) / scale;
    Some(WorkAreaLogical {
        left,
        top,
        right: left + width,
        bottom: top + height,
    })
}

/// Evaluates whether a window at logical `(win_x, win_w)` lies inside the magnetic left/right
/// screen-edge dock band (`EDGE_SNAP_THRESHOLD_PT`).
pub(crate) fn detect_near_edge(win: &WebviewWindow, win_x: f64, win_w: f64) -> PetDockSide {
    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);
    let Some(area) = monitor_work_area_logical(win, scale) else {
        return PetDockSide::None;
    };
    if win_x <= area.left + EDGE_SNAP_THRESHOLD_PT {
        PetDockSide::Left
    } else if win_x + win_w >= area.right - EDGE_SNAP_THRESHOLD_PT {
        PetDockSide::Right
    } else {
        PetDockSide::None
    }
}

/// Applies platform-native vibrancy to `panel`, enforces Pet-First startup visibility (hiding
/// `panel` when already paired and showing it only for first-run onboarding), normalizes `pet`
/// to its compact resting frame, and attaches window/menu listeners.
pub fn configure_windows(app: &AppHandle) {
    let is_unpaired = app
        .state::<HomieAppState>()
        .runtime()
        .machine_snapshot()
        .connection
        == ConnectionState::Unpaired;

    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        let _ = panel.set_decorations(false);

        let panel_handle = panel.clone();
        let panel_app = app.clone();
        panel.on_window_event(move |event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = panel_handle.hide();
            }
            WindowEvent::Focused(false) => {
                drag::cancel_active_drag_for(&panel_app, WINDOW_PANEL);
            }
            _ => {}
        });

        #[cfg(target_os = "macos")]
        {
            use window_vibrancy::{NSVisualEffectMaterial, apply_vibrancy};
            if let Err(err) =
                apply_vibrancy(&panel, NSVisualEffectMaterial::HudWindow, None, Some(20.0))
            {
                tracing::warn!(error = %err, "failed to apply macOS HudWindow vibrancy to panel");
            }
        }

        #[cfg(target_os = "windows")]
        {
            use window_vibrancy::apply_mica;
            if let Err(err) = apply_mica(&panel, None) {
                tracing::warn!(error = %err, "failed to apply Windows Mica vibrancy to panel");
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let _ = &panel;

        if is_unpaired {
            let _ = panel.show();
            let _ = panel.set_focus();
        } else {
            let _ = panel.hide();
        }
    } else {
        tracing::warn!("panel window missing during desktop setup");
    }

    if let Some(pet) = app.get_webview_window(WINDOW_PET) {
        let _ = pet.set_decorations(false);
        // Always normalize `pet` back to its compact resting frame on startup even if the
        // window-state plugin previously persisted an expanded tray size.
        let _ = pet.set_size(LogicalSize::new(
            PET_COMPACT_WIDTH_PT,
            PET_COMPACT_HEIGHT_PT,
        ));
        app.state::<HomieAppState>().pet_layout().reset_compact();

        let pet_app = app.clone();
        pet.on_window_event(move |event| {
            if let WindowEvent::Focused(false) = event {
                drag::cancel_active_drag_for(&pet_app, WINDOW_PET);
            }
        });
        place_pet_cleanly_on_first_run(app, &pet, is_unpaired);
        menu::attach_pet_menu_handler(app, &pet);

        let initial_side = sync_pet_dock(app);
        let _ = app
            .state::<HomieAppState>()
            .runtime()
            .set_pet_dock(initial_side, false);
        let _ = pet.show();
    }
}

fn place_pet_cleanly_on_first_run(app: &AppHandle, pet: &WebviewWindow, panel_visible: bool) {
    let scale = pet.scale_factor().unwrap_or(1.0).max(0.5);
    let Some(area) = monitor_work_area_logical(pet, scale) else {
        return;
    };
    let Ok(pet_pos) = pet.outer_position() else {
        return;
    };
    let pet_x = f64::from(pet_pos.x) / scale;
    let pet_y = f64::from(pet_pos.y) / scale;

    let overlaps_visible_panel = panel_visible
        && app.get_webview_window(WINDOW_PANEL).is_some_and(|panel| {
            let Ok(p_pos) = panel.outer_position() else {
                return false;
            };
            let Ok(p_size) = panel.outer_size() else {
                return false;
            };
            let px = f64::from(p_pos.x) / scale;
            let py = f64::from(p_pos.y) / scale;
            let pw = f64::from(p_size.width) / scale;
            let ph = f64::from(p_size.height) / scale;
            pet_x < px + pw
                && pet_x + PET_COMPACT_WIDTH_PT > px
                && pet_y < py + ph
                && pet_y + PET_COMPACT_HEIGHT_PT > py
        });

    if overlaps_visible_panel || (pet_x <= area.left + 2.0 && pet_y <= area.top + 2.0) {
        let target_x = (area.right - PET_COMPACT_WIDTH_PT - FIRST_RUN_PET_MARGIN_PT).max(area.left);
        let target_y =
            (area.bottom - PET_COMPACT_HEIGHT_PT - FIRST_RUN_PET_MARGIN_PT).max(area.top);
        let _ = pet.set_position(LogicalPosition::new(target_x, target_y));
    }
}

/// Dynamically expands or collapses Box 1 (`pet`)'s bottom micro-interaction tray while keeping
/// Homie's 3D body pinned in place horizontally (and vertically unless near the bottom screen edge).
pub fn set_pet_tray_expanded(app: &AppHandle, expanded: bool) {
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        return;
    };
    let scale = pet.scale_factor().unwrap_or(1.0).max(0.5);
    let Some(area) = monitor_work_area_logical(&pet, scale) else {
        return;
    };
    let app_state = app.state::<HomieAppState>();
    let layout = app_state.pet_layout();

    if expanded {
        let Ok(pos) = pet.outer_position() else {
            return;
        };
        let pet_x = f64::from(pos.x) / scale;
        let pet_y = f64::from(pos.y) / scale;
        if !layout.mark_expanded((pet_x, pet_y)) {
            return;
        }

        let half_width_delta = (PET_EXPANDED_WIDTH_PT - PET_COMPACT_WIDTH_PT) * 0.5;
        let max_x = (area.right - PET_EXPANDED_WIDTH_PT).max(area.left);
        let target_x = (pet_x - half_width_delta).clamp(area.left, max_x);
        let max_y = (area.bottom - PET_EXPANDED_HEIGHT_PT - TRAY_BOTTOM_MARGIN_PT).max(area.top);
        let target_y = pet_y.clamp(area.top, max_y);

        let _ = pet.set_size(LogicalSize::new(
            PET_EXPANDED_WIDTH_PT,
            PET_EXPANDED_HEIGHT_PT,
        ));
        let _ = pet.set_position(LogicalPosition::new(target_x, target_y));
        let _ = pet.set_focus();
    } else if let Some((saved_x, saved_y)) = layout.take_collapsed() {
        let max_x = (area.right - PET_COMPACT_WIDTH_PT).max(area.left);
        let max_y = (area.bottom - PET_COMPACT_HEIGHT_PT).max(area.top);
        let target_x = saved_x.clamp(area.left, max_x);
        let target_y = saved_y.clamp(area.top, max_y);

        let _ = pet.set_size(LogicalSize::new(
            PET_COMPACT_WIDTH_PT,
            PET_COMPACT_HEIGHT_PT,
        ));
        let _ = pet.set_position(LogicalPosition::new(target_x, target_y));
    }
}

/// Summons Box 1 (`pet`)'s inline mini composer via the global wake shortcut (`Alt+Space`).
///
/// Ensures `pet` is visible and peeked out from any docked edge, focuses `pet`, and emits
/// [`EVENT_WINDOW_PET_SUMMON`] so `PetSurface` opens (or cleanly toggles closed) `PetMiniComposer`.
pub fn summon_pet_composer(app: &AppHandle) {
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        return;
    };
    let app_state = app.state::<HomieAppState>();
    let runtime = app_state.runtime();

    let _ = pet.show();
    let _ = pet.unminimize();
    let dock = runtime.avatar_snapshot().dock;
    if dock.side != PetDockSide::None && !dock.peeking {
        let _ = runtime.set_pet_dock(dock.side, true);
    }
    let _ = pet.set_focus();
    if let Err(err) = app.emit_to(WINDOW_PET, EVENT_WINDOW_PET_SUMMON, ()) {
        tracing::warn!(error = %err, "failed to emit pet summon event");
    }
}

/// Updates the `always_on_top` OS window flag for Box 1 (`pet`).
pub fn apply_pet_always_on_top(app: &AppHandle, always_on_top: bool) {
    if let Some(pet) = app.get_webview_window(WINDOW_PET)
        && let Err(err) = pet.set_always_on_top(always_on_top)
    {
        tracing::warn!(error = %err, always_on_top, "failed to update pet always_on_top");
    }
}

/// Positions Box 2 (`panel`) neatly beside Box 1 (`pet`) inside the active monitor work area.
pub fn position_panel_near_pet(app: &AppHandle) {
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        return;
    };
    let Some(panel) = app.get_webview_window(WINDOW_PANEL) else {
        return;
    };
    if !pet.is_visible().unwrap_or(false) {
        return;
    }

    let scale = pet.scale_factor().unwrap_or(1.0).max(0.5);
    let Some(area) = monitor_work_area_logical(&pet, scale) else {
        return;
    };
    let (Ok(pet_pos), Ok(pet_size), Ok(panel_size)) =
        (pet.outer_position(), pet.outer_size(), panel.outer_size())
    else {
        return;
    };

    let pet_x = f64::from(pet_pos.x) / scale;
    let pet_y = f64::from(pet_pos.y) / scale;
    let pet_w = f64::from(pet_size.width) / scale;
    let pet_h = f64::from(pet_size.height) / scale;
    let panel_w = f64::from(panel_size.width) / scale;
    let panel_h = f64::from(panel_size.height) / scale;

    let left_candidate = pet_x - panel_w - PANEL_GAP_PT;
    let right_candidate = pet_x + pet_w + PANEL_GAP_PT;
    let min_x = area.left + SCREEN_MARGIN_PT;
    let max_x = (area.right - panel_w - SCREEN_MARGIN_PT).max(min_x);

    let target_x = if left_candidate >= min_x {
        left_candidate
    } else if right_candidate <= max_x {
        right_candidate
    } else {
        left_candidate.clamp(min_x, max_x)
    };

    let min_y = area.top + SCREEN_MARGIN_PT;
    let max_y = (area.bottom - panel_h - SCREEN_MARGIN_PT).max(min_y);
    let target_y = (pet_y + pet_h - panel_h).clamp(min_y, max_y);

    let _ = panel.set_position(LogicalPosition::new(target_x, target_y));
}

/// Shows and focuses Box 2 (`panel`).
pub fn focus_panel(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        let _ = panel.show();
        let _ = panel.unminimize();
        let _ = panel.set_focus();
    }
}

/// Anchors Box 2 (`panel`) neatly beside Box 1 (`pet`), then shows and focuses it.
pub fn open_panel_near_pet(app: &AppHandle) {
    position_panel_near_pet(app);
    focus_panel(app);
}

/// Hides Box 2 (`panel`) back to background/tray.
pub fn hide_panel(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        let _ = panel.hide();
    }
}

/// Toggles Box 2 (`panel`) visibility cleanly for the native pet context menu.
pub fn toggle_panel_visibility(app: &AppHandle) {
    let visible = app
        .get_webview_window(WINDOW_PANEL)
        .is_some_and(|panel| panel.is_visible().unwrap_or(false));
    if visible {
        hide_panel(app);
    } else {
        open_panel_near_pet(app);
    }
}

/// Snaps Box 1 (`pet`) flush to the nearest horizontal monitor edge when released within
/// `EDGE_SNAP_THRESHOLD_PT`, returning the resolved [`PetDockSide`].
pub fn sync_pet_dock(app: &AppHandle) -> PetDockSide {
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        return PetDockSide::None;
    };
    let scale = pet.scale_factor().unwrap_or(1.0).max(0.5);
    let Some(area) = monitor_work_area_logical(&pet, scale) else {
        return PetDockSide::None;
    };
    let (Ok(pos), Ok(size)) = (pet.outer_position(), pet.outer_size()) else {
        return PetDockSide::None;
    };

    let pet_x = f64::from(pos.x) / scale;
    let pet_y = f64::from(pos.y) / scale;
    let pet_w = f64::from(size.width) / scale;
    let pet_h = f64::from(size.height) / scale;
    let clamped_y = pet_y.clamp(area.top, (area.bottom - pet_h).max(area.top));

    match detect_near_edge(&pet, pet_x, pet_w) {
        PetDockSide::Left => {
            let _ = pet.set_position(LogicalPosition::new(area.left, clamped_y));
            PetDockSide::Left
        }
        PetDockSide::Right => {
            let _ = pet.set_position(LogicalPosition::new(
                (area.right - pet_w).max(area.left),
                clamped_y,
            ));
            PetDockSide::Right
        }
        PetDockSide::None => PetDockSide::None,
    }
}

/// Toggles edge-docking manually from the Pet Action Bar or native pet context menu.
pub fn toggle_pet_dock(app: &AppHandle) {
    set_pet_tray_expanded(app, false);
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        return;
    };
    let scale = pet.scale_factor().unwrap_or(1.0).max(0.5);
    let Some(area) = monitor_work_area_logical(&pet, scale) else {
        return;
    };
    let (Ok(pos), Ok(size)) = (pet.outer_position(), pet.outer_size()) else {
        return;
    };

    let pet_x = f64::from(pos.x) / scale;
    let pet_y = f64::from(pos.y) / scale;
    let pet_w = f64::from(size.width) / scale;
    let pet_h = f64::from(size.height) / scale;
    let clamped_y = pet_y.clamp(area.top, (area.bottom - pet_h).max(area.top));

    let app_state = app.state::<HomieAppState>();
    let runtime = app_state.runtime();
    let current = runtime.avatar_snapshot().dock.side;

    let next_side = match current {
        PetDockSide::Left => {
            let _ = pet.set_position(LogicalPosition::new(
                (area.left + UNDOCK_INSET_PT).min((area.right - pet_w).max(area.left)),
                clamped_y,
            ));
            PetDockSide::None
        }
        PetDockSide::Right => {
            let _ = pet.set_position(LogicalPosition::new(
                (area.right - pet_w - UNDOCK_INSET_PT).max(area.left),
                clamped_y,
            ));
            PetDockSide::None
        }
        PetDockSide::None => {
            let dist_left = (pet_x - area.left).abs();
            let dist_right = (area.right - (pet_x + pet_w)).abs();
            if dist_left < dist_right {
                let _ = pet.set_position(LogicalPosition::new(area.left, clamped_y));
                PetDockSide::Left
            } else {
                let _ = pet.set_position(LogicalPosition::new(
                    (area.right - pet_w).max(area.left),
                    clamped_y,
                ));
                PetDockSide::Right
            }
        }
    };

    let _ = runtime.set_pet_dock(next_side, false);
}

/// Toggles Box 1 (`pet`) visibility.
pub fn toggle_pet(app: &AppHandle) {
    if let Some(pet) = app.get_webview_window(WINDOW_PET) {
        match pet.is_visible() {
            Ok(true) => {
                set_pet_tray_expanded(app, false);
                let _ = pet.hide();
            }
            Ok(false) | Err(_) => {
                let _ = pet.show();
            }
        }
    }
}
