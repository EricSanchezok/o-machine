// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Four-window (`pet` + `pet-tray` + `pet-bubble` + `panel`) lifecycle orchestration.
//!
//! Box 1 (`pet`) keeps an immutable tight envelope (`avatar_size + 32 × avatar_size + 28`,
//! default `140×136 pt`) and never resizes or shifts on click/tray/bubble transitions, physically
//! eliminating macOS `WKWebView` resize-frame desynchronization flicker. Companion satellites
//! (`pet-tray` and non-focusable `pet-bubble`) remain hidden (`0px` hitbox) until needed and
//! anchor deterministically around `pet` via pure [`PetSatellitePlacement`] math.

use std::time::Duration;

use o_machine_homie_core::contract::{
    ConnectionState, DesktopWorkArea, EVENT_WINDOW_PANEL_STATE, EVENT_WINDOW_PET_OVERLAY,
    PET_BUBBLE_HEIGHT_PT, PET_BUBBLE_WIDTH_PT, PET_TRAY_HEIGHT_PT, PET_TRAY_WIDTH_PT,
    PanelWindowState, PetBodyRect, PetDockSide, PetOverlayState, PetSatelliteKind,
    PetSatellitePlacement, PetTrayMode, pet_tight_size_pt,
};
use tauri::{
    AppHandle, Emitter as _, LogicalPosition, LogicalSize, Manager as _, WebviewWindow, WindowEvent,
};

use crate::app::HomieAppState;
use crate::{drag, menu};

/// Canonical Tauri window label for Box 1 (immutable tight desktop companion body).
pub const WINDOW_PET: &str = "pet";
/// Canonical Tauri window label for the floating Pet Action Bar & Mini Composer satellite.
pub const WINDOW_PET_TRAY: &str = "pet-tray";
/// Canonical Tauri window label for the non-focusable Pet Bubble card-stack satellite.
pub const WINDOW_PET_BUBBLE: &str = "pet-bubble";
/// Canonical Tauri window label for Box 2 (two-column Control Center panel).
pub const WINDOW_PANEL: &str = "panel";

const PANEL_DEFAULT_WIDTH_PT: f64 = 880.0;
const PANEL_DEFAULT_HEIGHT_PT: f64 = 640.0;
const PANEL_MIN_COMFORTABLE_WIDTH_PT: f64 = 520.0;
/// Unified left/right horizontal edge threshold for both magnetic drag preview and release snap.
pub(crate) const EDGE_SNAP_THRESHOLD_PT: f64 = 32.0;

const PANEL_GAP_PT: f64 = 14.0;
const SCREEN_MARGIN_PT: f64 = 16.0;
const FIRST_RUN_PET_RIGHT_MARGIN_PT: f64 = 24.0;
const FIRST_RUN_PET_BOTTOM_MARGIN_PT: f64 = 116.0;
const UNDOCK_INSET_PT: f64 = 56.0;
const SATELLITE_EXIT_FALLBACK_MS: u64 = 280;
const TRAY_BLUR_CLOSE_DELAY_MS: u64 = 80;

fn monitor_work_area_logical(win: &WebviewWindow, scale: f64) -> Option<DesktopWorkArea> {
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
    Some(DesktopWorkArea {
        left,
        top,
        right: left + width,
        bottom: top + height,
    })
}

fn pet_body_and_area(pet: &WebviewWindow) -> Option<(PetBodyRect, DesktopWorkArea)> {
    let scale = pet.scale_factor().unwrap_or(1.0).max(0.5);
    let area = monitor_work_area_logical(pet, scale)?;
    let pos = pet.outer_position().ok()?;
    let size = pet.outer_size().ok()?;
    let rect = PetBodyRect {
        x: f64::from(pos.x) / scale,
        y: f64::from(pos.y) / scale,
        width: f64::from(size.width) / scale,
        height: f64::from(size.height) / scale,
    };
    Some((rect, area))
}

fn compute_satellite_placements(
    app: &AppHandle,
) -> Option<(PetSatellitePlacement, PetSatellitePlacement)> {
    let pet = app.get_webview_window(WINDOW_PET)?;
    let (rect, area) = pet_body_and_area(&pet)?;
    let dock_side = app
        .state::<HomieAppState>()
        .runtime()
        .avatar_snapshot()
        .dock
        .side;
    Some((
        PetSatellitePlacement::compute_tray(rect, area, dock_side),
        PetSatellitePlacement::compute_bubble(rect, area, dock_side),
    ))
}

fn emit_pet_overlay(app: &AppHandle, state: &PetOverlayState) {
    if let Err(err) = app.emit(EVENT_WINDOW_PET_OVERLAY, state) {
        tracing::warn!(error = %err, "failed to emit pet overlay state");
    }
}

fn schedule_satellite_hide_fallback(app: &AppHandle, kind: PetSatelliteKind, expected_gen: u64) {
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(SATELLITE_EXIT_FALLBACK_MS)).await;
        let should_hide = app_handle
            .state::<HomieAppState>()
            .with_pet_overlay(|ctrl| match kind {
                PetSatelliteKind::Tray => {
                    ctrl.tray_gen == expected_gen && ctrl.state.tray == PetTrayMode::Closed
                }
                PetSatelliteKind::Bubble => ctrl.bubble_gen == expected_gen && !ctrl.bubble_visible,
            });
        if should_hide {
            let label = match kind {
                PetSatelliteKind::Tray => WINDOW_PET_TRAY,
                PetSatelliteKind::Bubble => WINDOW_PET_BUBBLE,
            };
            if let Some(win) = app_handle.get_webview_window(label) {
                let _ = win.hide();
            }
        }
    });
}

fn schedule_tray_blur_check(app: &AppHandle) {
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(TRAY_BLUR_CLOSE_DELAY_MS)).await;
        let pet_focused = app_handle
            .get_webview_window(WINDOW_PET)
            .is_some_and(|w| w.is_focused().unwrap_or(false));
        let tray_focused = app_handle
            .get_webview_window(WINDOW_PET_TRAY)
            .is_some_and(|w| w.is_focused().unwrap_or(false));
        if pet_focused || tray_focused {
            return;
        }
        let tray_open = app_handle
            .state::<HomieAppState>()
            .with_pet_overlay(|ctrl| ctrl.state.tray != PetTrayMode::Closed);
        if tray_open {
            let _ = set_pet_tray(&app_handle, PetTrayMode::Closed);
        }
    });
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

/// Configures `panel`, immutable tight `pet`, and pre-warmed hidden `pet-tray` / `pet-bubble`
/// satellites with native vibrancy, Pet-First startup visibility, and unified focus-blur rules.
pub fn configure_windows(app: &AppHandle) {
    let is_unpaired = app
        .state::<HomieAppState>()
        .runtime()
        .machine_snapshot()
        .connection
        == ConnectionState::Unpaired;

    configure_panel_window(app, is_unpaired);
    configure_pet_window(app, is_unpaired);
    configure_pet_satellites(app);
    refresh_overlay_anchors(app);
}

fn configure_panel_window(app: &AppHandle, is_unpaired: bool) {
    let Some(panel) = app.get_webview_window(WINDOW_PANEL) else {
        tracing::warn!("panel window missing during desktop setup");
        return;
    };

    let _ = panel.set_decorations(true);
    if let Ok(size) = panel.inner_size() {
        let scale = panel.scale_factor().unwrap_or(1.0).max(0.5);
        let logical_w = f64::from(size.width) / scale;
        if logical_w < PANEL_MIN_COMFORTABLE_WIDTH_PT {
            let _ = panel.set_size(LogicalSize::new(
                PANEL_DEFAULT_WIDTH_PT,
                PANEL_DEFAULT_HEIGHT_PT,
            ));
        }
    }

    let panel_handle = panel.clone();
    let panel_app = app.clone();
    panel.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            let _ = panel_handle.hide();
            publish_panel_open(&panel_app, false);
        }
        WindowEvent::Focused(false) => {
            drag::cancel_active_drag_for(&panel_app, WINDOW_PANEL);
            sync_panel_state(&panel_app);
        }
        WindowEvent::Focused(true) => {
            sync_panel_state(&panel_app);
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

    if is_unpaired {
        focus_panel(app);
    } else {
        let _ = panel.hide();
        publish_panel_open(app, false);
    }
}

fn configure_pet_window(app: &AppHandle, is_unpaired: bool) {
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        tracing::warn!("pet window missing during desktop setup");
        return;
    };
    let _ = pet.set_decorations(false);
    // Restore only saved desktop coordinates for `pet` — never restore legacy persisted `SIZE`.
    #[cfg(desktop)]
    {
        use tauri_plugin_window_state::{StateFlags, WindowExt as _};
        let _ = pet.restore_state(StateFlags::POSITION);
    }
    let app_state = app.state::<HomieAppState>();
    let (tight_w, tight_h) = pet_tight_size_pt(app_state.runtime().avatar_size());
    let _ = pet.set_size(LogicalSize::new(f64::from(tight_w), f64::from(tight_h)));

    let pet_app = app.clone();
    pet.on_window_event(move |event| {
        if let WindowEvent::Focused(false) = event {
            drag::cancel_active_drag_for(&pet_app, WINDOW_PET);
            schedule_tray_blur_check(&pet_app);
        }
    });
    place_pet_cleanly_on_startup(app, &pet, is_unpaired, tight_w, tight_h);
    menu::attach_pet_menu_handler(app, &pet);

    let initial_side = sync_pet_dock(app);
    let _ = app_state.runtime().set_pet_dock(initial_side, false);
    let _ = pet.show();
}

fn configure_pet_satellites(app: &AppHandle) {
    if let Some(pet_tray) = app.get_webview_window(WINDOW_PET_TRAY) {
        let _ = pet_tray.set_decorations(false);
        let _ = pet_tray.set_size(LogicalSize::new(
            f64::from(PET_TRAY_WIDTH_PT),
            f64::from(PET_TRAY_HEIGHT_PT),
        ));
        let _ = pet_tray.hide();
        let tray_app = app.clone();
        pet_tray.on_window_event(move |event| {
            if let WindowEvent::Focused(false) = event {
                schedule_tray_blur_check(&tray_app);
            }
        });
    } else {
        tracing::warn!("pet-tray satellite window missing during desktop setup");
    }

    if let Some(pet_bubble) = app.get_webview_window(WINDOW_PET_BUBBLE) {
        let _ = pet_bubble.set_decorations(false);
        let _ = pet_bubble.set_size(LogicalSize::new(
            f64::from(PET_BUBBLE_WIDTH_PT),
            f64::from(PET_BUBBLE_HEIGHT_PT),
        ));
        // Critical: non-focusable floating surface so incoming replies never steal keyboard focus
        // from external apps, `panel`, or `pet-tray`'s composer (`acceptFirstMouse` handles clicks).
        let _ = pet_bubble.set_focusable(false);
        let _ = pet_bubble.hide();
    } else {
        tracing::warn!("pet-bubble satellite window missing during desktop setup");
    }
}

fn place_pet_cleanly_on_startup(
    app: &AppHandle,
    pet: &WebviewWindow,
    panel_visible: bool,
    tight_w: u16,
    tight_h: u16,
) {
    let scale = pet.scale_factor().unwrap_or(1.0).max(0.5);
    let Some(area) = monitor_work_area_logical(pet, scale) else {
        return;
    };
    let Ok(pet_pos) = pet.outer_position() else {
        return;
    };
    let pet_x = f64::from(pet_pos.x) / scale;
    let pet_y = f64::from(pet_pos.y) / scale;
    let stage_w = f64::from(tight_w);
    let stage_h = f64::from(tight_h);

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
            pet_x < px + pw && pet_x + stage_w > px && pet_y < py + ph && pet_y + stage_h > py
        });

    let max_x = (area.right - stage_w).max(area.left);
    let max_y = (area.bottom - stage_h).max(area.top);

    if overlaps_visible_panel || (pet_x <= area.left + 2.0 && pet_y <= area.top + 2.0) {
        let target_x = (area.right - stage_w - FIRST_RUN_PET_RIGHT_MARGIN_PT).max(area.left);
        let target_y = (area.bottom - stage_h - FIRST_RUN_PET_BOTTOM_MARGIN_PT).max(area.top);
        let _ = pet.set_position(LogicalPosition::new(target_x, target_y));
    } else if pet_x < area.left || pet_x > max_x || pet_y < area.top || pet_y > max_y {
        let clamped_x = pet_x.clamp(area.left, max_x);
        let clamped_y = pet_y.clamp(area.top, max_y);
        let _ = pet.set_position(LogicalPosition::new(clamped_x, clamped_y));
    }
}

fn refresh_overlay_anchors(app: &AppHandle) {
    let Some((tray_place, bubble_place)) = compute_satellite_placements(app) else {
        return;
    };
    app.state::<HomieAppState>().with_pet_overlay(|ctrl| {
        ctrl.state.tray_placement = tray_place.placement;
        ctrl.state.tray_anchor_x_pt = tray_place.anchor_x_pt;
        ctrl.state.tray_align = tray_place.align;
        ctrl.state.bubble_anchor_x_pt = bubble_place.anchor_x_pt;
        ctrl.state.bubble_align = bubble_place.align;
    });
}

/// Returns the current single-source [`PetOverlayState`] shared by `pet`, `pet-tray`, and `pet-bubble`.
pub fn pet_overlay_state(app: &AppHandle) -> PetOverlayState {
    app.state::<HomieAppState>().pet_overlay_snapshot()
}

/// Transitions `pet-tray` (`closed` | `actions` | `composer`) while keeping `pet` 100% stationary.
pub fn set_pet_tray(app: &AppHandle, mode: PetTrayMode) -> PetOverlayState {
    let app_state = app.state::<HomieAppState>();
    if mode == PetTrayMode::Closed {
        let (state, hide_gen) = app_state.with_pet_overlay(|ctrl| {
            if ctrl.state.tray == PetTrayMode::Closed {
                return (ctrl.state.clone(), None);
            }
            ctrl.state.tray = PetTrayMode::Closed;
            ctrl.tray_gen = ctrl.tray_gen.wrapping_add(1);
            (ctrl.state.clone(), Some(ctrl.tray_gen))
        });
        if let Some(generation) = hide_gen {
            emit_pet_overlay(app, &state);
            schedule_satellite_hide_fallback(app, PetSatelliteKind::Tray, generation);
        }
        return state;
    }

    let runtime = app_state.runtime();
    let dock = runtime.avatar_snapshot().dock;
    if dock.side != PetDockSide::None && !dock.peeking {
        let _ = runtime.set_pet_dock(dock.side, true);
    }

    let tray_place = compute_satellite_placements(app).map(|(tray, _)| tray);
    let state = app_state.with_pet_overlay(|ctrl| {
        ctrl.state.tray = mode;
        if let Some(place) = tray_place {
            ctrl.state.tray_placement = place.placement;
            ctrl.state.tray_anchor_x_pt = place.anchor_x_pt;
            ctrl.state.tray_align = place.align;
        }
        ctrl.tray_gen = ctrl.tray_gen.wrapping_add(1);
        ctrl.state.clone()
    });

    if let Some(pet_tray) = app.get_webview_window(WINDOW_PET_TRAY) {
        if let Some(place) = tray_place {
            let _ = pet_tray.set_position(LogicalPosition::new(place.x, place.y));
        }
        emit_pet_overlay(app, &state);
        if !pet_tray.is_visible().unwrap_or(false) {
            let _ = pet_tray.show();
        }
        if mode == PetTrayMode::Composer {
            let _ = pet_tray.set_focus();
        }
    } else {
        emit_pet_overlay(app, &state);
    }

    state
}

/// Opens `pet-tray` directly in `composer` mode, appending any non-empty file paths to
/// `staged_attachments` (used by Finder file-drop onto `pet`, bubble reply, and file picker).
pub fn open_pet_composer(app: &AppHandle, attachments: Vec<String>) -> PetOverlayState {
    if !attachments.is_empty() {
        app.state::<HomieAppState>().with_pet_overlay(|ctrl| {
            for raw in attachments {
                let trimmed = raw.trim();
                if !trimmed.is_empty()
                    && !ctrl.state.staged_attachments.iter().any(|p| p == trimmed)
                {
                    ctrl.state.staged_attachments.push(trimmed.to_owned());
                }
            }
        });
    }
    set_pet_tray(app, PetTrayMode::Composer)
}

/// Toggles `pet-tray`'s inline mini composer via the global wake shortcut (`Alt+Space`).
pub fn toggle_pet_composer(app: &AppHandle) {
    let app_state = app.state::<HomieAppState>();
    let composer_open = app_state.with_pet_overlay(|ctrl| ctrl.state.tray == PetTrayMode::Composer);
    let tray_focused = app
        .get_webview_window(WINDOW_PET_TRAY)
        .is_some_and(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false));

    if composer_open && tray_focused {
        let _ = set_pet_tray(app, PetTrayMode::Closed);
        return;
    }

    if let Some(pet) = app.get_webview_window(WINDOW_PET) {
        let _ = pet.show();
        let _ = pet.unminimize();
    }
    let _ = open_pet_composer(app, Vec::new());
}

/// Removes one staged attachment path (`Some`) or clears all staged attachments (`None`).
pub fn clear_pet_attachments(app: &AppHandle, path: Option<String>) -> PetOverlayState {
    let state = app.state::<HomieAppState>().with_pet_overlay(|ctrl| {
        match path {
            Some(target) => ctrl.state.staged_attachments.retain(|item| item != &target),
            None => ctrl.state.staged_attachments.clear(),
        }
        ctrl.state.clone()
    });
    emit_pet_overlay(app, &state);
    state
}

/// Folds (`true`) or unfolds (`false`) active replies between `pet-bubble` and Homie's unread badge.
pub fn set_pet_bubble_folded(app: &AppHandle, folded: bool) -> PetOverlayState {
    app.state::<HomieAppState>().with_pet_overlay(|ctrl| {
        ctrl.state.bubble_folded = folded;
    });
    sync_pet_bubble_from_runtime(app);
    pet_overlay_state(app)
}

/// Immediately hides a companion satellite window after React's exit animation completes, guarded
/// by live state so a rapid re-open is never mistakenly hidden.
pub fn hide_pet_satellite(app: &AppHandle, kind: PetSatelliteKind) {
    let can_hide = app
        .state::<HomieAppState>()
        .with_pet_overlay(|ctrl| match kind {
            PetSatelliteKind::Tray => ctrl.state.tray == PetTrayMode::Closed,
            PetSatelliteKind::Bubble => !ctrl.bubble_visible,
        });
    if !can_hide {
        return;
    }
    let label = match kind {
        PetSatelliteKind::Tray => WINDOW_PET_TRAY,
        PetSatelliteKind::Bubble => WINDOW_PET_BUBBLE,
    };
    if let Some(win) = app.get_webview_window(label) {
        let _ = win.hide();
    }
}

enum BubbleSyncAction {
    None,
    Show {
        state: PetOverlayState,
        place: Option<PetSatellitePlacement>,
        force_show: bool,
    },
    Hide {
        state: PetOverlayState,
        hide_gen: Option<u64>,
    },
}

/// Synchronizes `pet-bubble` visibility, auto-unfold, and desktop anchor from live runtime state.
pub fn sync_pet_bubble_from_runtime(app: &AppHandle) {
    let app_state = app.state::<HomieAppState>();
    let runtime = app_state.runtime();
    let avatar = runtime.avatar_snapshot();
    let chat = runtime.chat_snapshot();
    let streaming = chat.stream.active && !chat.stream.silent;
    let top_bubble_id = avatar.bubbles.first().map(|b| b.id.clone());
    let pet_visible = app
        .get_webview_window(WINDOW_PET)
        .is_some_and(|w| w.is_visible().unwrap_or(false));
    let bubble_place = compute_satellite_placements(app).map(|(_, bubble)| bubble);

    let action = app_state.with_pet_overlay(|ctrl| {
        let prev_state = ctrl.state.clone();
        let was_visible = ctrl.bubble_visible;

        match (&top_bubble_id, &ctrl.last_top_bubble_id) {
            (None, _) => {
                ctrl.last_top_bubble_id = None;
                ctrl.state.bubble_folded = false;
            }
            (Some(new_id), prev) if prev.as_deref() != Some(new_id.as_str()) => {
                ctrl.last_top_bubble_id = Some(new_id.clone());
                ctrl.state.bubble_folded = false;
            }
            _ => {}
        }
        if streaming {
            ctrl.state.bubble_folded = false;
        }

        let should_show = !ctrl.dragging_hidden
            && pet_visible
            && !avatar.dnd
            && (streaming || (!avatar.bubbles.is_empty() && !ctrl.state.bubble_folded));

        if let Some(place) = bubble_place {
            ctrl.state.bubble_anchor_x_pt = place.anchor_x_pt;
            ctrl.state.bubble_align = place.align;
        }

        if should_show {
            ctrl.bubble_visible = true;
            if !was_visible {
                ctrl.bubble_gen = ctrl.bubble_gen.wrapping_add(1);
            }
            if !was_visible || ctrl.state != prev_state {
                return BubbleSyncAction::Show {
                    state: ctrl.state.clone(),
                    place: bubble_place,
                    force_show: !was_visible,
                };
            }
            return BubbleSyncAction::None;
        }

        ctrl.bubble_visible = false;
        if was_visible {
            ctrl.bubble_gen = ctrl.bubble_gen.wrapping_add(1);
            BubbleSyncAction::Hide {
                state: ctrl.state.clone(),
                hide_gen: Some(ctrl.bubble_gen),
            }
        } else if ctrl.state != prev_state {
            BubbleSyncAction::Hide {
                state: ctrl.state.clone(),
                hide_gen: None,
            }
        } else {
            BubbleSyncAction::None
        }
    });

    apply_bubble_sync_action(app, action);
}

fn apply_bubble_sync_action(app: &AppHandle, action: BubbleSyncAction) {
    match action {
        BubbleSyncAction::None => {}
        BubbleSyncAction::Show {
            state,
            place,
            force_show,
        } => {
            if let Some(pet_bubble) = app.get_webview_window(WINDOW_PET_BUBBLE) {
                if let Some(p) = place {
                    let _ = pet_bubble.set_position(LogicalPosition::new(p.x, p.y));
                }
                emit_pet_overlay(app, &state);
                if force_show || !pet_bubble.is_visible().unwrap_or(false) {
                    let _ = pet_bubble.set_focusable(false);
                    let _ = pet_bubble.show();
                }
            } else {
                emit_pet_overlay(app, &state);
            }
        }
        BubbleSyncAction::Hide { state, hide_gen } => {
            emit_pet_overlay(app, &state);
            if let Some(generation) = hide_gen {
                schedule_satellite_hide_fallback(app, PetSatelliteKind::Bubble, generation);
            }
        }
    }
}

/// Immediately hides both companion satellites when the user lifts Box 1 (`pet`) to drag it.
pub fn hide_pet_satellites_for_drag(app: &AppHandle) {
    let state = app.state::<HomieAppState>().with_pet_overlay(|ctrl| {
        ctrl.dragging_hidden = true;
        ctrl.state.tray = PetTrayMode::Closed;
        ctrl.bubble_visible = false;
        ctrl.tray_gen = ctrl.tray_gen.wrapping_add(1);
        ctrl.bubble_gen = ctrl.bubble_gen.wrapping_add(1);
        ctrl.state.clone()
    });
    emit_pet_overlay(app, &state);
    if let Some(pet_tray) = app.get_webview_window(WINDOW_PET_TRAY) {
        let _ = pet_tray.hide();
    }
    if let Some(pet_bubble) = app.get_webview_window(WINDOW_PET_BUBBLE) {
        let _ = pet_bubble.hide();
    }
}

/// Recomputes satellite anchors and restores any active unfolded bubble after `pet` finishes moving.
pub fn restore_pet_bubble_after_move(app: &AppHandle) {
    app.state::<HomieAppState>().with_pet_overlay(|ctrl| {
        ctrl.dragging_hidden = false;
    });
    refresh_overlay_anchors(app);
    sync_pet_bubble_from_runtime(app);
}

/// Resizes Box 1 (`pet`)'s immutable tight envelope ONLY when the user edits `avatarSize` in
/// Settings, keeping Homie centered (or docked flush to its monitor edge) and re-anchoring any
/// visible satellites cleanly.
pub fn sync_pet_size(app: &AppHandle) {
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        return;
    };
    let app_state = app.state::<HomieAppState>();
    let runtime = app_state.runtime();
    let (tight_width, tight_height) = pet_tight_size_pt(runtime.avatar_size());
    let next_w = f64::from(tight_width);
    let next_h = f64::from(tight_height);

    if let Some((cur, area)) = pet_body_and_area(&pet) {
        let dock_side = runtime.avatar_snapshot().dock.side;
        let max_x = (area.right - next_w).max(area.left);
        let max_y = (area.bottom - next_h).max(area.top);
        let target_x = match dock_side {
            PetDockSide::Left => area.left,
            PetDockSide::Right => max_x,
            PetDockSide::None => (cur.x + cur.width * 0.5 - next_w * 0.5).clamp(area.left, max_x),
        };
        let target_y = (cur.y + cur.height * 0.5 - next_h * 0.5).clamp(area.top, max_y);
        let _ = pet.set_position(LogicalPosition::new(target_x.round(), target_y.round()));
    }
    let _ = pet.set_size(LogicalSize::new(next_w, next_h));

    let Some((tray_place, bubble_place)) = compute_satellite_placements(app) else {
        return;
    };
    let (state, tray_open, bubble_open) = app_state.with_pet_overlay(|ctrl| {
        ctrl.state.tray_placement = tray_place.placement;
        ctrl.state.tray_anchor_x_pt = tray_place.anchor_x_pt;
        ctrl.state.tray_align = tray_place.align;
        ctrl.state.bubble_anchor_x_pt = bubble_place.anchor_x_pt;
        ctrl.state.bubble_align = bubble_place.align;
        (
            ctrl.state.clone(),
            ctrl.state.tray != PetTrayMode::Closed,
            ctrl.bubble_visible,
        )
    });
    if tray_open && let Some(pet_tray) = app.get_webview_window(WINDOW_PET_TRAY) {
        let _ = pet_tray.set_position(LogicalPosition::new(tray_place.x, tray_place.y));
    }
    if bubble_open && let Some(pet_bubble) = app.get_webview_window(WINDOW_PET_BUBBLE) {
        let _ = pet_bubble.set_position(LogicalPosition::new(bubble_place.x, bubble_place.y));
    }
    emit_pet_overlay(app, &state);
}

/// Updates the `always_on_top` OS window flag across `pet` and both companion satellites.
pub fn apply_pet_always_on_top(app: &AppHandle, always_on_top: bool) {
    for label in [WINDOW_PET, WINDOW_PET_TRAY, WINDOW_PET_BUBBLE] {
        if let Some(win) = app.get_webview_window(label)
            && let Err(err) = win.set_always_on_top(always_on_top)
        {
            tracing::warn!(
                error = %err,
                label,
                always_on_top,
                "failed to update pet cluster always_on_top"
            );
        }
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

    let Some((pet_rect, area)) = pet_body_and_area(&pet) else {
        return;
    };
    let scale = pet.scale_factor().unwrap_or(1.0).max(0.5);
    let Ok(panel_size) = panel.outer_size() else {
        return;
    };
    let panel_w = f64::from(panel_size.width) / scale;
    let panel_h = f64::from(panel_size.height) / scale;

    let left_candidate = pet_rect.x - panel_w - PANEL_GAP_PT;
    let right_candidate = pet_rect.x + pet_rect.width + PANEL_GAP_PT;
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
    let target_y = (pet_rect.y + pet_rect.height - panel_h).clamp(min_y, max_y);

    let _ = panel.set_position(LogicalPosition::new(target_x, target_y));
}

/// Returns the current live OS visibility state of Box 2 (`panel`).
pub fn panel_window_state(app: &AppHandle) -> PanelWindowState {
    let open = app.get_webview_window(WINDOW_PANEL).is_some_and(|panel| {
        panel.is_visible().unwrap_or(false) && !panel.is_minimized().unwrap_or(false)
    });
    PanelWindowState { open }
}

fn publish_panel_open(app: &AppHandle, open: bool) {
    if app.state::<HomieAppState>().record_panel_open(open) {
        let _ = app.emit(EVENT_WINDOW_PANEL_STATE, PanelWindowState { open });
    }
}

/// Synchronizes Box 2 (`panel`)'s real OS visibility (`visible && !minimized`) across all windows.
pub(crate) fn sync_panel_state(app: &AppHandle) {
    let open = panel_window_state(app).open;
    publish_panel_open(app, open);
}

/// Shows and focuses Box 2 (`panel`), broadcasting [`EVENT_WINDOW_PANEL_STATE`] (`open: true`).
pub fn focus_panel(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        let _ = panel.show();
        let _ = panel.unminimize();
        let _ = panel.set_focus();
        publish_panel_open(app, true);
    }
}

/// Anchors Box 2 (`panel`) neatly beside Box 1 (`pet`), then shows and focuses it.
pub fn open_panel_near_pet(app: &AppHandle) {
    position_panel_near_pet(app);
    focus_panel(app);
}

/// Hides Box 2 (`panel`) back to background/tray and broadcasts [`EVENT_WINDOW_PANEL_STATE`] (`open: false`).
pub fn hide_panel(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        let _ = panel.hide();
        publish_panel_open(app, false);
    }
}

/// Toggles Box 2 (`panel`) open or closed cleanly for the Pet Panel orb and native context menu.
pub fn toggle_panel_visibility(app: &AppHandle) -> PanelWindowState {
    if panel_window_state(app).open {
        hide_panel(app);
        PanelWindowState { open: false }
    } else {
        open_panel_near_pet(app);
        PanelWindowState { open: true }
    }
}

/// Snaps Box 1 (`pet`) flush to the nearest horizontal monitor edge when released within
/// `EDGE_SNAP_THRESHOLD_PT`, returning the resolved [`PetDockSide`].
pub fn sync_pet_dock(app: &AppHandle) -> PetDockSide {
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        return PetDockSide::None;
    };
    let Some((rect, area)) = pet_body_and_area(&pet) else {
        return PetDockSide::None;
    };
    let clamped_y = rect
        .y
        .clamp(area.top, (area.bottom - rect.height).max(area.top));

    match detect_near_edge(&pet, rect.x, rect.width) {
        PetDockSide::Left => {
            let _ = pet.set_position(LogicalPosition::new(area.left, clamped_y));
            PetDockSide::Left
        }
        PetDockSide::Right => {
            let _ = pet.set_position(LogicalPosition::new(
                (area.right - rect.width).max(area.left),
                clamped_y,
            ));
            PetDockSide::Right
        }
        PetDockSide::None => PetDockSide::None,
    }
}

/// Toggles edge-docking manually from the Pet Action Bar or native pet context menu.
pub fn toggle_pet_dock(app: &AppHandle) {
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        return;
    };
    let Some((rect, area)) = pet_body_and_area(&pet) else {
        return;
    };
    let clamped_y = rect
        .y
        .clamp(area.top, (area.bottom - rect.height).max(area.top));

    hide_pet_satellites_for_drag(app);

    let app_state = app.state::<HomieAppState>();
    let runtime = app_state.runtime();
    let current = runtime.avatar_snapshot().dock.side;

    let next_side = match current {
        PetDockSide::Left => {
            let _ = pet.set_position(LogicalPosition::new(
                (area.left + UNDOCK_INSET_PT).min((area.right - rect.width).max(area.left)),
                clamped_y,
            ));
            PetDockSide::None
        }
        PetDockSide::Right => {
            let _ = pet.set_position(LogicalPosition::new(
                (area.right - rect.width - UNDOCK_INSET_PT).max(area.left),
                clamped_y,
            ));
            PetDockSide::None
        }
        PetDockSide::None => {
            let dist_left = (rect.x - area.left).abs();
            let dist_right = (area.right - (rect.x + rect.width)).abs();
            if dist_left < dist_right {
                let _ = pet.set_position(LogicalPosition::new(area.left, clamped_y));
                PetDockSide::Left
            } else {
                let _ = pet.set_position(LogicalPosition::new(
                    (area.right - rect.width).max(area.left),
                    clamped_y,
                ));
                PetDockSide::Right
            }
        }
    };

    let _ = runtime.set_pet_dock(next_side, false);
    restore_pet_bubble_after_move(app);
}

/// Toggles Box 1 (`pet`) visibility together with its companion satellites.
pub fn toggle_pet(app: &AppHandle) {
    if let Some(pet) = app.get_webview_window(WINDOW_PET) {
        if pet.is_visible().unwrap_or(false) {
            hide_pet_satellites_for_drag(app);
            let _ = pet.hide();
        } else {
            let _ = pet.show();
            restore_pet_bubble_after_move(app);
        }
    }
}
