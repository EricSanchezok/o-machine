// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strictly two-window (`pet` + `panel`) lifecycle management, native OS vibrancy,
//! smart pet-anchored panel positioning, edge-dock snapping, and native pet context menu.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use o_machine_homie_core::contract::{PetDockSide, SettingsPatchInput};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::{AppHandle, LogicalPosition, Manager as _, WebviewWindow, WindowEvent};

use crate::app::HomieAppState;

/// Canonical Tauri window label for Box 1 (ambient floating companion stage).
pub const WINDOW_PET: &str = "pet";
/// Canonical Tauri window label for Box 2 (focused companion panel).
pub const WINDOW_PANEL: &str = "panel";

const EDGE_SNAP_THRESHOLD_PT: f64 = 24.0;
const PANEL_GAP_PT: f64 = 14.0;
const SCREEN_MARGIN_PT: f64 = 16.0;
const FIRST_RUN_PET_MARGIN_PT: f64 = 28.0;
const UNDOCK_INSET_PT: f64 = 56.0;
const DIRECT_FOCUS_HANDOFF_WINDOW: Duration = Duration::from_millis(400);

static PANEL_WAS_FRONT_BEFORE_PET: AtomicBool = AtomicBool::new(false);
static PANEL_LAST_BLURRED_AT: Mutex<Option<Instant>> = Mutex::new(None);

fn record_panel_focus(focused: bool) {
    if focused {
        PANEL_WAS_FRONT_BEFORE_PET.store(false, Ordering::Relaxed);
        if let Ok(mut guard) = PANEL_LAST_BLURRED_AT.lock() {
            *guard = None;
        }
    } else if let Ok(mut guard) = PANEL_LAST_BLURRED_AT.lock() {
        *guard = Some(Instant::now());
    }
}

fn record_pet_focus(focused: bool) {
    if focused {
        let handed_off_from_panel = PANEL_LAST_BLURRED_AT
            .lock()
            .ok()
            .and_then(|guard| *guard)
            .is_some_and(|blurred_at| blurred_at.elapsed() <= DIRECT_FOCUS_HANDOFF_WINDOW);
        PANEL_WAS_FRONT_BEFORE_PET.store(handed_off_from_panel, Ordering::Relaxed);
    }
}

const PET_MENU_TOGGLE_PANEL: &str = "pet_toggle_panel";
const PET_MENU_TOGGLE_DND: &str = "pet_toggle_dnd";
const PET_MENU_TOGGLE_DOCK: &str = "pet_toggle_dock";
const PET_MENU_HIDE_PET: &str = "pet_hide_pet";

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

/// Applies initial platform-native visual effects (macOS frosted glass / Windows Mica) to `panel`,
/// places `pet` cleanly at the bottom-right corner on first run if overlapping `panel`, and
/// registers the native right-click context menu handler on `pet`.
pub fn configure_windows(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        // Always enforce frameless glass chrome even if an older window-state file stored `decorated: true`.
        let _ = panel.set_decorations(false);

        let panel_handle = panel.clone();
        panel.on_window_event(move |event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = panel_handle.hide();
            }
            WindowEvent::Focused(focused) => {
                record_panel_focus(*focused);
                if !focused {
                    crate::drag::cancel_active_drag_for(WINDOW_PANEL);
                }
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
        let _ = panel;
    } else {
        tracing::warn!("panel window missing during desktop setup");
    }

    if let Some(pet) = app.get_webview_window(WINDOW_PET) {
        let _ = pet.set_decorations(false);
        pet.on_window_event(|event| {
            if let WindowEvent::Focused(focused) = event {
                record_pet_focus(*focused);
                if !focused {
                    crate::drag::cancel_active_drag_for(WINDOW_PET);
                }
            }
        });
        place_pet_cleanly_if_overlapping(app, &pet);

        // Register native context menu event dispatcher once on the `pet` window.
        let handle = app.clone();
        pet.on_menu_event(move |_win, event| match event.id().as_ref() {
            PET_MENU_TOGGLE_PANEL => toggle_panel_near_pet(&handle),
            PET_MENU_TOGGLE_DND => {
                let app_state = handle.state::<HomieAppState>();
                let runtime = app_state.runtime();
                let next_dnd = !runtime.settings_snapshot().preferences.dnd;
                let _ = runtime.patch_settings(&SettingsPatchInput {
                    dnd: Some(next_dnd),
                    ..SettingsPatchInput::default()
                });
            }
            PET_MENU_TOGGLE_DOCK => toggle_pet_dock(&handle),
            PET_MENU_HIDE_PET => toggle_pet(&handle),
            _ => {}
        });

        // Synchronize initial dock state in case saved window-state sits flush on an edge.
        let initial_side = sync_pet_dock(app);
        let _ = app
            .state::<HomieAppState>()
            .runtime()
            .set_pet_dock(initial_side, false);
    }
}

fn place_pet_cleanly_if_overlapping(app: &AppHandle, pet: &WebviewWindow) {
    let scale = pet.scale_factor().unwrap_or(1.0).max(0.5);
    let Some(area) = monitor_work_area_logical(pet, scale) else {
        return;
    };
    let Ok(pet_pos) = pet.outer_position() else {
        return;
    };
    let Ok(pet_size) = pet.outer_size() else {
        return;
    };
    let pet_x = f64::from(pet_pos.x) / scale;
    let pet_y = f64::from(pet_pos.y) / scale;
    let pet_w = f64::from(pet_size.width) / scale;
    let pet_h = f64::from(pet_size.height) / scale;

    let overlaps_panel = app.get_webview_window(WINDOW_PANEL).is_some_and(|panel| {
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
        pet_x < px + pw && pet_x + pet_w > px && pet_y < py + ph && pet_y + pet_h > py
    });

    if overlaps_panel || (pet_x <= area.left + 2.0 && pet_y <= area.top + 2.0) {
        let target_x = (area.right - pet_w - FIRST_RUN_PET_MARGIN_PT).max(area.left);
        let target_y = (area.bottom - pet_h - FIRST_RUN_PET_MARGIN_PT).max(area.top);
        let _ = pet.set_position(LogicalPosition::new(target_x, target_y));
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

/// Toggles Box 2 (`panel`) without re-anchoring (used by global shortcut).
pub fn toggle_panel(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        let visible = panel.is_visible().unwrap_or(false);
        let focused = panel.is_focused().unwrap_or(false);
        if visible && focused {
            let _ = panel.hide();
        } else {
            open_panel_near_pet(app);
        }
    }
}

/// Toggles Box 2 (`panel`) anchored smartly beside Box 1 (`pet`) when clicking the companion.
///
/// Only hides `panel` when it was actively front-and-center right before the pet was clicked;
/// if `panel` is hidden or buried behind another OS app (such as a browser or PDF reader),
/// clicking the pet brings `panel` cleanly to the front beside `pet`.
pub fn toggle_panel_near_pet(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        let visible = panel.is_visible().unwrap_or(false);
        let focused = panel.is_focused().unwrap_or(false);
        let was_front = PANEL_WAS_FRONT_BEFORE_PET.swap(false, Ordering::Relaxed);
        let action = if visible && (focused || was_front) {
            "hide"
        } else {
            "open"
        };
        tracing::debug!(visible, focused, was_front, action, "toggle_panel_near_pet");
        if action == "hide" {
            let _ = panel.hide();
        } else {
            open_panel_near_pet(app);
        }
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

    if pet_x <= area.left + EDGE_SNAP_THRESHOLD_PT {
        let _ = pet.set_position(LogicalPosition::new(area.left, clamped_y));
        PetDockSide::Left
    } else if pet_x + pet_w >= area.right - EDGE_SNAP_THRESHOLD_PT {
        let _ = pet.set_position(LogicalPosition::new(
            (area.right - pet_w).max(area.left),
            clamped_y,
        ));
        PetDockSide::Right
    } else {
        PetDockSide::None
    }
}

/// Toggles edge-docking manually from the native pet context menu.
pub fn toggle_pet_dock(app: &AppHandle) {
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

/// Pops up Homie's native OS right-click context menu anchored to Box 1 (`pet`).
pub fn show_pet_context_menu(app: &AppHandle) {
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        return;
    };
    let app_state = app.state::<HomieAppState>();
    let runtime = app_state.runtime();
    let dnd = runtime.settings_snapshot().preferences.dnd;
    let docked = runtime.avatar_snapshot().dock.side != PetDockSide::None;
    let panel_visible = app
        .get_webview_window(WINDOW_PANEL)
        .is_some_and(|panel| panel.is_visible().unwrap_or(false));

    let panel_label = if panel_visible {
        "收起主面板"
    } else {
        "打开主面板"
    };
    let dock_label = if docked {
        "取消贴边躲藏"
    } else {
        "贴边半探头躲藏"
    };

    let Ok(toggle_panel_item) =
        MenuItem::with_id(app, PET_MENU_TOGGLE_PANEL, panel_label, true, None::<&str>)
    else {
        return;
    };
    let Ok(toggle_dnd_item) = CheckMenuItem::with_id(
        app,
        PET_MENU_TOGGLE_DND,
        "勿扰休眠",
        true,
        dnd,
        None::<&str>,
    ) else {
        return;
    };
    let Ok(toggle_dock_item) =
        MenuItem::with_id(app, PET_MENU_TOGGLE_DOCK, dock_label, true, None::<&str>)
    else {
        return;
    };
    let Ok(separator) = PredefinedMenuItem::separator(app) else {
        return;
    };
    let Ok(hide_pet_item) =
        MenuItem::with_id(app, PET_MENU_HIDE_PET, "隐藏桌宠", true, None::<&str>)
    else {
        return;
    };

    if let Ok(menu) = Menu::with_items(
        app,
        &[
            &toggle_panel_item,
            &toggle_dnd_item,
            &toggle_dock_item,
            &separator,
            &hide_pet_item,
        ],
    ) && let Err(err) = pet.popup_menu(&menu)
    {
        tracing::debug!(error = %err, "failed to show pet context menu");
    }
}

/// Toggles Box 1 (`pet`) visibility.
pub fn toggle_pet(app: &AppHandle) {
    if let Some(pet) = app.get_webview_window(WINDOW_PET) {
        match pet.is_visible() {
            Ok(true) => {
                let _ = pet.hide();
            }
            Ok(false) | Err(_) => {
                let _ = pet.show();
            }
        }
    }
}
