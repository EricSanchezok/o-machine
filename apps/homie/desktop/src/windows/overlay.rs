// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion satellite window (`pet-tray` & non-focusable `pet-bubble`) overlay coordinator.

use std::time::Duration;

use o_machine_homie_core::contract::{
    BlobStageUploadsInput, BlobUploadItem, EVENT_WINDOW_PET_OVERLAY, PetBubblePlacement,
    PetDockSide, PetOverlayState, PetSatelliteKind, PetSatellitePlacement, PetTrayMode,
    PetTrayPlacement, pet_tight_size_pt,
};
use o_machine_homie_core::error::HomieError;
use tauri::{AppHandle, Emitter as _, LogicalPosition, LogicalSize, Manager as _};
use tauri_plugin_dialog::DialogExt as _;

use crate::app::{HomieAppState, PetOverlayController};
use crate::windows::{
    WINDOW_PET, WINDOW_PET_BUBBLE, WINDOW_PET_TRAY, focus_webview_window, is_panel_viewing_chat,
    pet_body_and_area,
};

const SATELLITE_EXIT_FALLBACK_MS: u64 = 320;
const TRAY_BLUR_CLOSE_DELAY_MS: u64 = 80;

enum BubbleSyncAction {
    None,
    Show {
        state: PetOverlayState,
        place: Option<PetSatellitePlacement<PetBubblePlacement>>,
        force_show: bool,
    },
    Hide {
        state: PetOverlayState,
        hide_gen: Option<u64>,
    },
}

fn apply_tray_placement(
    state: &mut PetOverlayState,
    place: PetSatellitePlacement<PetTrayPlacement>,
) {
    state.tray_placement = place.placement;
    state.tray_anchor_x_pt = place.anchor_x_pt;
    state.tray_align = place.align;
}

fn apply_bubble_placement(
    state: &mut PetOverlayState,
    place: PetSatellitePlacement<PetBubblePlacement>,
) {
    state.bubble_placement = place.placement;
    state.bubble_anchor_x_pt = place.anchor_x_pt;
    state.bubble_anchor_y_pt = place.anchor_y_pt;
    state.bubble_align = place.align;
}

fn compute_satellite_placements(
    app: &AppHandle,
    allow_cached: bool,
) -> Option<(
    PetSatellitePlacement<PetTrayPlacement>,
    PetSatellitePlacement<PetBubblePlacement>,
)> {
    let app_state = app.state::<HomieAppState>();
    let now = std::time::Instant::now();
    let cached = allow_cached.then(|| {
        app_state.with_geometry(|geo| match (geo.pet_rect, geo.pet_work_area) {
            (Some(rect), Some(area)) if geo.is_fresh(now, Duration::from_secs(2)) => {
                Some((rect, area))
            }
            _ => None,
        })
    });
    let (rect, area) = if let Some(pair) = cached.flatten() {
        pair
    } else {
        let pet = app.get_webview_window(WINDOW_PET)?;
        let pair = pet_body_and_area(&pet)?;
        let pet_visible = pet.is_visible().unwrap_or(false);
        app_state.with_geometry(|geo| {
            geo.record_pet_snapshot(
                pet_visible,
                Some(pair.0),
                Some(pair.1),
                None,
                std::time::Instant::now(),
            );
        });
        pair
    };
    let (_, dock, _) = app_state.runtime().gaze_context();
    Some((
        PetSatellitePlacement::compute_tray(rect, area, dock.side),
        PetSatellitePlacement::compute_bubble(rect, area, dock.side),
    ))
}

fn emit_pet_overlay(app: &AppHandle, state: &PetOverlayState) {
    for label in [WINDOW_PET, WINDOW_PET_TRAY, WINDOW_PET_BUBBLE] {
        if let Err(err) = app.emit_to(label, EVENT_WINDOW_PET_OVERLAY, state.clone()) {
            tracing::warn!(error = %err, label, "failed to emit pet overlay state");
        }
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

pub(crate) fn schedule_tray_blur_check(app: &AppHandle) {
    let app_state = app.state::<HomieAppState>();
    if app_state.is_tray_blur_suspended() {
        return;
    }
    let Some(expected_gen) =
        app_state.with_pet_overlay(|ctrl| PetOverlayController::open_tray_generation(ctrl))
    else {
        return;
    };
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(TRAY_BLUR_CLOSE_DELAY_MS)).await;
        if app_handle.state::<HomieAppState>().is_tray_blur_suspended() {
            return;
        }
        let pet_focused = app_handle
            .get_webview_window(WINDOW_PET)
            .is_some_and(|w| w.is_focused().unwrap_or(false));
        let tray_focused = app_handle
            .get_webview_window(WINDOW_PET_TRAY)
            .is_some_and(|w| w.is_focused().unwrap_or(false));
        if pet_focused || tray_focused {
            return;
        }
        let still_matching = app_handle
            .state::<HomieAppState>()
            .with_pet_overlay(|ctrl| ctrl.should_close_tray_for_blur(expected_gen));
        if still_matching {
            let _ = set_pet_tray(&app_handle, PetTrayMode::Closed);
        }
    });
}

pub(crate) fn refresh_overlay_anchors(app: &AppHandle) {
    let Some((tray_place, bubble_place)) = compute_satellite_placements(app, false) else {
        return;
    };
    app.state::<HomieAppState>().with_pet_overlay(|ctrl| {
        apply_tray_placement(&mut ctrl.state, tray_place);
        apply_bubble_placement(&mut ctrl.state, bubble_place);
    });
}

/// Returns the current single-source [`PetOverlayState`] shared by `pet`, `pet-tray`, and `pet-bubble`.
pub(crate) fn pet_overlay_state(app: &AppHandle) -> PetOverlayState {
    app.state::<HomieAppState>().pet_overlay_snapshot()
}

/// Transitions `pet-tray` (`closed` | `actions` | `composer`) while keeping `pet` 100% stationary.
pub(crate) fn set_pet_tray(app: &AppHandle, mode: PetTrayMode) -> PetOverlayState {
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
    let (_, dock, _) = runtime.gaze_context();
    if dock.side != PetDockSide::None && !dock.peeking {
        let _ = runtime.set_pet_dock(dock.side, true);
    }

    let tray_place = compute_satellite_placements(app, false).map(|(tray, _)| tray);
    let state = app_state.with_pet_overlay(|ctrl| {
        ctrl.state.tray = mode;
        if let Some(place) = tray_place {
            apply_tray_placement(&mut ctrl.state, place);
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
            focus_webview_window(app, WINDOW_PET_TRAY);
        }
    } else {
        emit_pet_overlay(app, &state);
    }

    state
}

/// Opens `pet-tray` directly in `composer` mode, immediately staging any approved local file
/// paths into Domain 11 (`blob`) so compression and streaming upload start right away.
pub(crate) async fn open_pet_composer(
    app: &AppHandle,
    session: Option<String>,
    attachments: Vec<String>,
) -> PetOverlayState {
    if !attachments.is_empty() {
        let app_state = app.state::<HomieAppState>();
        let runtime = app_state.runtime();
        let existing_paths: std::collections::HashSet<String> = {
            let staged_ids =
                app_state.with_pet_overlay(|ctrl| ctrl.state.staged_upload_ids.clone());
            let live = runtime.blob_upload_snapshot();
            live.into_iter()
                .filter(|item| staged_ids.iter().any(|id| id == &item.upload_id))
                .map(|item| item.local_path)
                .collect()
        };

        let mut to_stage = Vec::new();
        for raw in attachments {
            let trimmed = raw.trim();
            if !trimmed.is_empty()
                && runtime.is_attachment_path_approved(std::path::Path::new(trimmed))
                && !existing_paths.contains(trimmed)
                && !to_stage.iter().any(|p: &String| p == trimmed)
            {
                to_stage.push(trimmed.to_owned());
            }
        }

        if !to_stage.is_empty() {
            let result = if session.is_some() {
                runtime
                    .stage_blob_uploads(&BlobStageUploadsInput {
                        session,
                        paths: to_stage,
                    })
                    .await
            } else {
                Err(HomieError::NotConnected)
            };
            match result {
                Ok(staged) => app_state.with_pet_overlay(|ctrl| {
                    // A native upload ID is minted once, independently of its file path.
                    ctrl.state
                        .staged_upload_ids
                        .extend(staged.into_iter().map(|item| item.upload_id));
                }),
                Err(error) => {
                    let message = match error {
                        HomieError::NotConnected => "请连接后重新添加附件".to_owned(),
                        HomieError::InvalidArgument(message) => message,
                        _ => "暂时无法添加附件，请重试".to_owned(),
                    };
                    app.dialog().message(message).title("Homie").show(|_| {});
                }
            }
        }
    }
    set_pet_tray(app, PetTrayMode::Composer)
}

/// Opens a native OS file picker for `PetMiniComposer` while temporarily suspending `pet-tray`
/// blur auto-close, approves selected paths in Rust, immediately stages them for background
/// compression/upload, and returns focus cleanly to `pet-tray`.
pub(crate) async fn pick_pet_files(app: &AppHandle) -> PetOverlayState {
    let app_state = app.state::<HomieAppState>();
    let session = app_state.runtime().machine_snapshot().session;
    let blur_guard = app_state.suspend_tray_blur();
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_files(move |picked| {
        let paths: Vec<std::path::PathBuf> = picked
            .unwrap_or_default()
            .into_iter()
            .filter_map(|fp| fp.into_path().ok())
            .collect();
        let _ = tx.send(paths);
    });
    let picked = rx.await.unwrap_or_default();
    if !picked.is_empty() {
        app_state.runtime().approve_attachment_paths(picked.clone());
    }
    let display_paths: Vec<String> = picked
        .into_iter()
        .map(|p| p.display().to_string())
        .collect();
    let state = open_pet_composer(app, session, display_paths).await;
    drop(blur_guard);
    focus_webview_window(app, WINDOW_PET_TRAY);
    state
}

/// Toggles `pet-tray`'s inline mini composer via the global wake shortcut (`Alt+Space`).
pub(crate) fn toggle_pet_composer(app: &AppHandle) {
    let app_state = app.state::<HomieAppState>();
    let composer_open = app_state.with_pet_overlay(|ctrl| ctrl.state.tray == PetTrayMode::Composer);
    let tray_focused = app
        .get_webview_window(WINDOW_PET_TRAY)
        .is_some_and(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false));

    if composer_open && tray_focused {
        let _ = set_pet_tray(app, PetTrayMode::Closed);
        return;
    }

    let revealed_pet = if let Some(pet) = app.get_webview_window(WINDOW_PET) {
        let was_visible = pet.is_visible().unwrap_or(false);
        let _ = pet.show();
        let _ = pet.unminimize();
        !was_visible
    } else {
        false
    };
    if revealed_pet {
        restore_pet_bubble_after_move(app);
    }
    let _ = set_pet_tray(app, PetTrayMode::Composer);
}

/// Removes and cancels one staged Pet upload (`Some(upload_id)`) or clears all (`None`).
pub(crate) fn clear_pet_attachments(app: &AppHandle, upload_id: Option<String>) -> PetOverlayState {
    let app_state = app.state::<HomieAppState>();
    let (removed_ids, state) = app_state.with_pet_overlay(|ctrl| {
        let removed = match upload_id {
            Some(target) => {
                let mut out = Vec::new();
                ctrl.state.staged_upload_ids.retain(|item| {
                    if item == &target {
                        out.push(item.clone());
                        false
                    } else {
                        true
                    }
                });
                out
            }
            None => std::mem::take(&mut ctrl.state.staged_upload_ids),
        };
        (removed, ctrl.state.clone())
    });
    for id in removed_ids {
        app_state.runtime().cancel_blob_upload(&id);
    }
    emit_pet_overlay(app, &state);
    state
}

/// Prunes any `staged_upload_ids` that were consumed on send or cleared during a host switch.
pub(crate) fn reconcile_pet_staged_uploads(app: &AppHandle, live_uploads: &[BlobUploadItem]) {
    let app_state = app.state::<HomieAppState>();
    let maybe_next = app_state.with_pet_overlay(|ctrl| {
        if ctrl
            .state
            .staged_upload_ids
            .iter()
            .all(|id| live_uploads.iter().any(|item| item.upload_id == *id))
        {
            return None;
        }
        // A progress event queued before a file was picked may arrive after staging it.
        let current = app_state.runtime().blob_upload_snapshot();
        let before = ctrl.state.staged_upload_ids.len();
        ctrl.state.staged_upload_ids.retain(|id| {
            current
                .iter()
                .any(|item| item.upload_id.as_str() == id.as_str())
        });
        (ctrl.state.staged_upload_ids.len() != before).then(|| ctrl.state.clone())
    });
    if let Some(state) = maybe_next {
        emit_pet_overlay(app, &state);
    }
}

/// Folds (`true`) or unfolds (`false`) active replies between `pet-bubble` and Homie's unread badge.
pub(crate) fn set_pet_bubble_folded(app: &AppHandle, folded: bool) -> PetOverlayState {
    app.state::<HomieAppState>().with_pet_overlay(|ctrl| {
        ctrl.state.bubble_folded = folded;
    });
    sync_pet_bubble_from_runtime(app);
    pet_overlay_state(app)
}

/// Immediately hides a companion satellite window after React's exit animation completes, guarded
/// by live state so a rapid re-open is never mistakenly hidden.
pub(crate) fn hide_pet_satellite(app: &AppHandle, kind: PetSatelliteKind) {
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

/// Synchronizes `pet-bubble` visibility, auto-unfold, and desktop anchor from live runtime state
/// without cloning chat history or forcing redundant OS geometry queries when idle.
pub(crate) fn sync_pet_bubble_from_runtime(app: &AppHandle) {
    let app_state = app.state::<HomieAppState>();
    let (dnd, top_bubble_id, has_bubbles, streaming) = app_state.runtime().bubble_sync_state();
    let panel_viewing_chat = is_panel_viewing_chat(app);
    let now = std::time::Instant::now();
    let pet_visible = app_state
        .with_geometry(|geo| {
            geo.is_fresh(now, Duration::from_secs(2))
                .then_some(geo.pet_visible)
        })
        .unwrap_or_else(|| {
            app.get_webview_window(WINDOW_PET)
                .is_some_and(|w| w.is_visible().unwrap_or(false))
        });

    let wants_visible = !dnd && !panel_viewing_chat && pet_visible && (streaming || has_bubbles);
    let bubble_place = if wants_visible {
        compute_satellite_placements(app, true).map(|(_, bubble)| bubble)
    } else {
        None
    };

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
            && !dnd
            && !panel_viewing_chat
            && (streaming || (has_bubbles && !ctrl.state.bubble_folded));

        if let Some(place) = bubble_place {
            apply_bubble_placement(&mut ctrl.state, place);
        }

        if should_show {
            ctrl.bubble_visible = true;
            ctrl.state.bubble_visible = true;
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
        ctrl.state.bubble_visible = false;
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

/// Immediately hides both companion satellites (setting `dragging_hidden` ONLY when dragging or
/// toggling dock, never when toggling `pet` visibility from the menu).
pub(crate) fn hide_pet_satellites_immediately(app: &AppHandle, mark_dragging: bool) {
    let state = app
        .state::<HomieAppState>()
        .with_pet_overlay(|ctrl| ctrl.hide_satellites_immediately(mark_dragging));
    emit_pet_overlay(app, &state);
    if let Some(pet_tray) = app.get_webview_window(WINDOW_PET_TRAY) {
        let _ = pet_tray.hide();
    }
    if let Some(pet_bubble) = app.get_webview_window(WINDOW_PET_BUBBLE) {
        let _ = pet_bubble.hide();
    }
}

/// Recomputes satellite anchors and restores any active unfolded bubble after `pet` finishes moving.
pub(crate) fn restore_pet_bubble_after_move(app: &AppHandle) {
    app.state::<HomieAppState>().with_pet_overlay(|ctrl| {
        ctrl.dragging_hidden = false;
    });
    refresh_overlay_anchors(app);
    sync_pet_bubble_from_runtime(app);
}

/// Resizes Box 1 (`pet`)'s immutable tight envelope ONLY when the user edits `avatarSize` in
/// Settings, keeping Homie centered (or docked flush to its monitor edge) and re-anchoring any
/// visible satellites cleanly.
pub(crate) fn sync_pet_size(app: &AppHandle) {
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
    app_state.invalidate_geometry();

    let Some((tray_place, bubble_place)) = compute_satellite_placements(app, false) else {
        return;
    };
    let (state, tray_open, bubble_open) = app_state.with_pet_overlay(|ctrl| {
        apply_tray_placement(&mut ctrl.state, tray_place);
        apply_bubble_placement(&mut ctrl.state, bubble_place);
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
