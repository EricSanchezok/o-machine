// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Four-window (`pet` + `pet-tray` + `pet-bubble` + `panel`) desktop lifecycle management.
//!
//! - This module owns OS window setup, `panel` Control Center visibility/anchoring, `pet` body
//!   docking/visibility, and safe external browser launching (`open_external_url`).
//! - [`overlay`] owns single-source `PetOverlayState` orchestration for the `pet-tray` and
//!   non-focusable `pet-bubble` satellite windows.

pub(crate) mod overlay;

use std::time::{Duration, Instant};

use o_machine_homie_core::contract::{
    ConnectionState, DesktopWorkArea, EVENT_WINDOW_PANEL_STATE, PET_BUBBLE_HEIGHT_PT,
    PET_BUBBLE_WIDTH_PT, PET_TRAY_HEIGHT_PT, PET_TRAY_WIDTH_PT, PanelWindowState, PetBodyRect,
    PetDockSide, pet_tight_size_pt,
};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::{
    AppHandle, DragDropEvent, Emitter as _, LogicalPosition, LogicalSize, Manager as _,
    WebviewWindow, WindowEvent,
};
use tauri_plugin_dialog::DialogExt as _;
use tauri_plugin_opener::OpenerExt as _;

use crate::app::{HomieAppState, PanelWindowController};
use crate::{drag, menu};

pub(crate) use overlay::{
    clear_pet_attachments, hide_pet_satellite, hide_pet_satellites_immediately, open_pet_composer,
    pet_overlay_state, pick_pet_files, reconcile_pet_staged_uploads, restore_pet_bubble_after_move,
    set_pet_bubble_folded, set_pet_tray, sync_pet_bubble_from_runtime, sync_pet_size,
    toggle_pet_composer,
};

/// Canonical Tauri window label for Box 1 (immutable tight desktop companion body).
pub(crate) const WINDOW_PET: &str = "pet";
/// Canonical Tauri window label for the floating Pet Action Bar & Mini Composer satellite.
pub(crate) const WINDOW_PET_TRAY: &str = "pet-tray";
/// Canonical Tauri window label for the non-focusable Pet Bubble card-stack satellite.
pub(crate) const WINDOW_PET_BUBBLE: &str = "pet-bubble";
/// Canonical Tauri window label for Box 2 (two-column Control Center panel).
pub(crate) const WINDOW_PANEL: &str = "panel";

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
const PANEL_BLUR_CHECK_DELAY_MS: u64 = 80;
const PANEL_UNMINIMIZE_FOCUS_SETTLE_MS: u64 = 180;

pub(crate) fn monitor_work_area_logical(
    win: &WebviewWindow,
    scale: f64,
) -> Option<DesktopWorkArea> {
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

pub(crate) fn pet_body_and_area(pet: &WebviewWindow) -> Option<(PetBodyRect, DesktopWorkArea)> {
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
pub(crate) fn configure_windows(app: &AppHandle) {
    let is_unpaired = app
        .state::<HomieAppState>()
        .runtime()
        .machine_snapshot()
        .connection
        == ConnectionState::Unpaired;

    configure_panel_window(app, is_unpaired);
    configure_pet_window(app, is_unpaired);
    configure_pet_satellites(app);
    overlay::refresh_overlay_anchors(app);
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
            let transitioned = panel_app
                .state::<HomieAppState>()
                .with_panel_ctrl(PanelWindowController::mark_hidden);
            if transitioned {
                emit_panel_open(&panel_app, false);
            }
        }
        WindowEvent::Focused(false) => {
            drag::cancel_active_drag_for(&panel_app, WINDOW_PANEL);
            schedule_panel_blur_check(&panel_app);
        }
        WindowEvent::Focused(true) => {
            let transitioned = panel_app
                .state::<HomieAppState>()
                .with_panel_ctrl(PanelWindowController::mark_focused);
            if transitioned {
                emit_panel_open(&panel_app, true);
            }
        }
        WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) => {
            panel_app
                .state::<HomieAppState>()
                .runtime()
                .approve_attachment_paths(paths.clone());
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
        let transitioned = app
            .state::<HomieAppState>()
            .with_panel_ctrl(PanelWindowController::mark_hidden);
        if transitioned {
            emit_panel_open(app, false);
        }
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
    pet.on_window_event(move |event| match event {
        WindowEvent::Focused(false) => {
            drag::cancel_active_drag_for(&pet_app, WINDOW_PET);
            overlay::schedule_tray_blur_check(&pet_app);
            schedule_panel_blur_check(&pet_app);
        }
        WindowEvent::Moved(_)
        | WindowEvent::Resized(_)
        | WindowEvent::ScaleFactorChanged { .. } => {
            pet_app.state::<HomieAppState>().invalidate_geometry();
        }
        WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) => {
            pet_app
                .state::<HomieAppState>()
                .runtime()
                .approve_attachment_paths(paths.clone());
        }
        _ => {}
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
        let _ = pet_tray.set_focusable(true);
        let _ = pet_tray.set_size(LogicalSize::new(
            f64::from(PET_TRAY_WIDTH_PT),
            f64::from(PET_TRAY_HEIGHT_PT),
        ));
        let _ = pet_tray.hide();
        let tray_app = app.clone();
        pet_tray.on_window_event(move |event| match event {
            WindowEvent::Focused(false) => {
                overlay::schedule_tray_blur_check(&tray_app);
                schedule_panel_blur_check(&tray_app);
            }
            WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) => {
                tray_app
                    .state::<HomieAppState>()
                    .runtime()
                    .approve_attachment_paths(paths.clone());
            }
            _ => {}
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
        // Non-focusable floating surface so incoming replies never steal keyboard focus.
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

/// Updates the `always_on_top` OS window flag across `pet` and both companion satellites.
pub(crate) fn apply_pet_always_on_top(app: &AppHandle, always_on_top: bool) {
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
pub(crate) fn position_panel_near_pet(app: &AppHandle) {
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

fn any_homie_window_focused(app: &AppHandle) -> bool {
    [WINDOW_PANEL, WINDOW_PET, WINDOW_PET_TRAY, WINDOW_PET_BUBBLE]
        .iter()
        .any(|label| {
            app.get_webview_window(label)
                .is_some_and(|w| w.is_focused().unwrap_or(false))
        })
}

fn emit_panel_open(app: &AppHandle, open: bool) {
    let payload = PanelWindowState { open };
    for label in [WINDOW_PANEL, WINDOW_PET_TRAY] {
        let _ = app.emit_to(label, EVENT_WINDOW_PANEL_STATE, payload);
    }
    sync_panel_chat_suppression(app);
}

/// Returns `true` when Box 2 (`panel`) is open/frontmost AND currently showing the `chat` tab.
pub(crate) fn is_panel_viewing_chat(app: &AppHandle) -> bool {
    app.state::<HomieAppState>()
        .with_panel_ctrl(|ctrl| ctrl.is_viewing_chat())
}

/// Updates whether Box 2 (`panel`) is currently displaying the primary `chat` view and reconciles
/// `PetBubble` suppression accordingly.
pub(crate) fn set_panel_chat_active(app: &AppHandle, active: bool) {
    let transitioned = app
        .state::<HomieAppState>()
        .with_panel_ctrl(|ctrl| ctrl.set_on_chat_tab(active));
    if transitioned {
        sync_panel_chat_suppression(app);
    }
}

fn sync_panel_chat_suppression(app: &AppHandle) {
    let viewing_chat = is_panel_viewing_chat(app);
    app.state::<HomieAppState>()
        .runtime()
        .set_bubble_suppressed(viewing_chat);
    overlay::sync_pet_bubble_from_runtime(app);
}

/// Brings a Tauri webview window to key focus AND makes its underlying `WKWebView` the macOS
/// `NSWindow`'s first responder (`wry::WebView::focus`), ensuring TSM / IMK CJK IMEs attach to
/// `WKContentView` instead of remaining on the parent `TaoView`.
pub(crate) fn focus_webview_window(app: &AppHandle, label: &str) {
    if let Some(win) = app.get_webview_window(label) {
        let _ = win.set_focusable(true);
        let _ = win.set_focus();
        let webview: &tauri::Webview = win.as_ref();
        let _ = webview.set_focus();
    }
}

fn read_panel_os_flags(app: &AppHandle) -> (bool, bool) {
    let Some(panel) = app.get_webview_window(WINDOW_PANEL) else {
        return (false, false);
    };
    let visible_unminimized =
        panel.is_visible().unwrap_or(false) && !panel.is_minimized().unwrap_or(false);
    let focused = visible_unminimized && panel.is_focused().unwrap_or(false);
    (visible_unminimized, focused)
}

pub(crate) fn schedule_panel_blur_check(app: &AppHandle) {
    let expected_gen = app
        .state::<HomieAppState>()
        .with_panel_ctrl(PanelWindowController::begin_blur_check);
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(PANEL_BLUR_CHECK_DELAY_MS)).await;
        let any_focused = any_homie_window_focused(&app_handle);
        let (visible_unminimized, _) = read_panel_os_flags(&app_handle);
        let transitioned = app_handle.state::<HomieAppState>().with_panel_ctrl(|ctrl| {
            ctrl.finish_blur_check(
                expected_gen,
                any_focused,
                visible_unminimized,
                Instant::now(),
            )
        });
        if let Some(open) = transitioned {
            emit_panel_open(&app_handle, open);
        }
    });
}

/// Returns the effective frontmost visibility state of Box 2 (`panel`): `true` only when `panel`
/// is visible, not minimized, AND still frontmost relative to external apps (tapping `pet` or
/// `pet-tray` keeps it `true` so clicking the Panel orb toggles it cleanly closed; switching to
/// another app or minimizing sets it `false` so 1 click brings `panel` straight to the front).
pub(crate) fn panel_window_state(app: &AppHandle) -> PanelWindowState {
    let (visible_unminimized, focused) = read_panel_os_flags(app);
    let open = app.state::<HomieAppState>().with_panel_ctrl(|ctrl| {
        let _ = ctrl.sync_os_visibility(visible_unminimized, focused, Instant::now());
        ctrl.is_open()
    });
    PanelWindowState { open }
}

/// Applies freshly sampled OS visibility flags for Box 2 (`panel`), broadcasting
/// [`EVENT_WINDOW_PANEL_STATE`] strictly when effective visibility transitioned.
pub(crate) fn apply_panel_os_flags(
    app: &AppHandle,
    visible_unminimized: bool,
    focused: bool,
    now: Instant,
) {
    let transitioned = app
        .state::<HomieAppState>()
        .with_panel_ctrl(|ctrl| ctrl.sync_os_visibility(visible_unminimized, focused, now));
    if let Some(open) = transitioned {
        emit_panel_open(app, open);
    }
}

/// Restores (unminimizing FIRST on macOS), shows, and focuses Box 2 (`panel`), broadcasting
/// [`EVENT_WINDOW_PANEL_STATE`] (`open: true`).
pub(crate) fn focus_panel(app: &AppHandle) {
    let Some(panel) = app.get_webview_window(WINDOW_PANEL) else {
        return;
    };
    let was_minimized = panel.is_minimized().unwrap_or(false);
    let was_hidden = !panel.is_visible().unwrap_or(false) || was_minimized;
    let (expected_gen, transitioned) = app.state::<HomieAppState>().with_panel_ctrl(|ctrl| {
        ctrl.begin_focus(
            was_minimized,
            Duration::from_millis(PANEL_UNMINIMIZE_FOCUS_SETTLE_MS + 60),
            Instant::now(),
        )
    });
    if was_minimized {
        let _ = panel.unminimize();
    }
    let _ = panel.show();
    focus_webview_window(app, WINDOW_PANEL);
    if was_hidden {
        ensure_panel_webview_painted(&panel);
    }
    if transitioned {
        emit_panel_open(app, true);
    }

    if was_minimized {
        // Re-assert focus once macOS completes its Dock deminiaturize animation, strictly guarded
        // by `expected_gen` so hiding/closing within 180ms never resurrects the dismissed window.
        let app_handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(PANEL_UNMINIMIZE_FOCUS_SETTLE_MS)).await;
            let settle = app_handle
                .state::<HomieAppState>()
                .with_panel_ctrl(|ctrl| ctrl.complete_unminimize(expected_gen));
            let Some(transitioned) = settle else {
                return;
            };
            if let Some(win) = app_handle.get_webview_window(WINDOW_PANEL) {
                let _ = win.show();
                ensure_panel_webview_painted(&win);
            }
            focus_webview_window(&app_handle, WINDOW_PANEL);
            if transitioned {
                emit_panel_open(&app_handle, true);
            }
        });
    }
}

/// Nudges a freshly revealed `panel` `WebView` to flush its GPU compositor layer (avoiding blank
/// transparent `WKWebView` tiles on macOS after `visible: false` / `hide()`) and auto-reloads
/// once (guarded against loops) if initial hidden-window navigation never mounted `#root`.
fn ensure_panel_webview_painted(panel: &WebviewWindow) {
    let _ = panel.eval(
        r"(() => {
            const root = document.getElementById('root');
            const mounted = Boolean(root && root.childElementCount > 0);
            if (!mounted && window.__HOMIE_BOOT_STATE__ !== 'loading') {
                try {
                    const retries = Number(sessionStorage.getItem('homie_panel_auto_reload') || '0');
                    if (retries < 2) {
                        sessionStorage.setItem('homie_panel_auto_reload', String(retries + 1));
                        window.location.reload();
                        return;
                    }
                } catch {}
            }
            requestAnimationFrame(() => {
                const el = document.documentElement;
                el.style.opacity = '0.9999';
                void el.offsetHeight;
                requestAnimationFrame(() => { el.style.opacity = ''; });
            });
        })();",
    );
}

/// Brings Box 2 (`panel`) to the foreground: anchors beside Box 1 (`pet`) only when opening from
/// a hidden state, while preserving the user's window position when unminimizing from the Dock or
/// raising a panel occluded by another application.
pub(crate) fn open_panel_near_pet(app: &AppHandle) {
    let should_reposition = app.get_webview_window(WINDOW_PANEL).is_some_and(|panel| {
        !panel.is_visible().unwrap_or(false) && !panel.is_minimized().unwrap_or(false)
    });
    if should_reposition {
        position_panel_near_pet(app);
    }
    focus_panel(app);
}

/// Hides Box 2 (`panel`) back to background/tray and broadcasts [`EVENT_WINDOW_PANEL_STATE`] (`open: false`).
pub(crate) fn hide_panel(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        let _ = panel.hide();
        let transitioned = app
            .state::<HomieAppState>()
            .with_panel_ctrl(PanelWindowController::mark_hidden);
        if transitioned {
            emit_panel_open(app, false);
        }
    }
}

/// Toggles Box 2 (`panel`): hides when already frontmost, otherwise immediately unminimizes,
/// shows, and raises `panel` to the front in a single click.
pub(crate) fn toggle_panel_visibility(app: &AppHandle) -> PanelWindowState {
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
pub(crate) fn sync_pet_dock(app: &AppHandle) -> PetDockSide {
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
pub(crate) fn toggle_pet_dock(app: &AppHandle) {
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        return;
    };
    let Some((rect, area)) = pet_body_and_area(&pet) else {
        return;
    };
    let clamped_y = rect
        .y
        .clamp(area.top, (area.bottom - rect.height).max(area.top));

    hide_pet_satellites_immediately(app, true);

    let app_state = app.state::<HomieAppState>();
    let runtime = app_state.runtime();
    let (_, dock, _) = runtime.gaze_context();
    let current = dock.side;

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
    app_state.invalidate_geometry();
    restore_pet_bubble_after_move(app);
}

/// Toggles Box 1 (`pet`) visibility together with its companion satellites.
pub(crate) fn toggle_pet(app: &AppHandle) {
    if let Some(pet) = app.get_webview_window(WINDOW_PET) {
        if pet.is_visible().unwrap_or(false) {
            hide_pet_satellites_immediately(app, false);
            let _ = pet.hide();
        } else {
            let _ = pet.show();
            restore_pet_bubble_after_move(app);
        }
        app.state::<HomieAppState>().invalidate_geometry();
    }
}

/// Opens a native OS multi-file picker for Panel composers, registers every selected local path
/// in `HomieRuntime`'s attachment allowlist, and returns the selected display paths.
pub(crate) async fn pick_panel_files(app: &AppHandle) -> Vec<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_files(move |picked| {
        let paths: Vec<std::path::PathBuf> = picked
            .unwrap_or_default()
            .into_iter()
            .filter_map(|fp| fp.into_path().ok())
            .collect();
        let _ = tx.send(paths);
    });
    let paths = rx.await.unwrap_or_default();
    if paths.is_empty() {
        return Vec::new();
    }
    app.state::<HomieAppState>()
        .runtime()
        .approve_attachment_paths(paths.clone());
    paths
        .into_iter()
        .map(|path| path.display().to_string())
        .collect()
}

/// Opens a native OS directory picker, registers the selected folder in `HomieRuntime`'s
/// download-directory allowlist, and returns its display path.
pub(crate) async fn pick_directory(
    app: &AppHandle,
    input: o_machine_homie_core::contract::WindowPickDirectoryInput,
) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut builder = app.dialog().file();
    if let Some(title) = input
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        builder = builder.set_title(title);
    }
    if let Some(default_path) = input
        .default_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let dir_path = std::path::Path::new(default_path);
        if dir_path.is_dir() {
            builder = builder.set_directory(dir_path);
        }
    }
    builder.pick_folder(move |picked| {
        let path = picked.and_then(|fp| fp.into_path().ok());
        let _ = tx.send(path);
    });
    let picked = rx.await.ok().flatten()?;
    app.state::<HomieAppState>()
        .runtime()
        .approve_download_directory(&picked);
    Some(picked.display().to_string())
}

/// Validates and canonicalizes an external URL before handing it to the OS browser launcher.
///
/// Only well-formed `http://` and `https://` URLs with a non-empty host and zero ASCII control
/// characters are accepted.
pub fn validate_external_url(url: &str) -> Result<String, HomieErrorPayload> {
    if url.chars().any(char::is_control) {
        return Err(HomieErrorPayload {
            code: "invalid_argument".to_owned(),
            message: "only valid http:// and https:// URLs can be opened externally".to_owned(),
        });
    }
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(HomieErrorPayload {
            code: "invalid_argument".to_owned(),
            message: "only valid http:// and https:// URLs can be opened externally".to_owned(),
        });
    }
    let parsed = tauri::Url::parse(trimmed).map_err(|_| HomieErrorPayload {
        code: "invalid_argument".to_owned(),
        message: "only valid http:// and https:// URLs can be opened externally".to_owned(),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none_or(str::is_empty) {
        return Err(HomieErrorPayload {
            code: "invalid_argument".to_owned(),
            message: "only http:// and https:// URLs with a host can be opened externally"
                .to_owned(),
        });
    }
    Ok(parsed.into())
}

/// Opens a validated external `https://` or `http://` URL in the user's default OS browser.
pub(crate) fn open_external_url(app: &AppHandle, url: &str) -> Result<(), HomieErrorPayload> {
    let validated = validate_external_url(url)?;
    app.opener()
        .open_url(validated, None::<&str>)
        .map_err(|err| HomieErrorPayload {
            code: "io".to_owned(),
            message: format!("failed to open external URL: {err}"),
        })
}

/// Reveals a downloaded/cached/log file or opens an exact top-level allowed folder (`download_dir`
/// or `logs_dir`) in the native OS file manager, strictly confined to Homie's allowed directories
/// and never launching macOS `.app`/`.workflow` package bundles.
pub(crate) fn reveal_path(app: &AppHandle, raw_path: &str) -> Result<(), HomieErrorPayload> {
    let state = app.state::<HomieAppState>();
    let runtime = state.runtime();
    let canonical = runtime
        .validate_reveal_path(std::path::Path::new(raw_path))
        .map_err(|err| HomieErrorPayload::from(&err))?;

    if runtime.is_exact_allowed_reveal_root(&canonical) {
        app.opener()
            .open_path(canonical.display().to_string(), None::<&str>)
            .map_err(|err| HomieErrorPayload {
                code: "io".to_owned(),
                message: format!("failed to open folder in file manager: {err}"),
            })
    } else {
        app.opener()
            .reveal_item_in_dir(&canonical)
            .map_err(|err| HomieErrorPayload {
                code: "io".to_owned(),
                message: format!("failed to reveal file in file manager: {err}"),
            })
    }
}
