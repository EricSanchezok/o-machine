// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strictly two-window (`pet` + `panel`) lifecycle management and native OS vibrancy setup.

use tauri::{AppHandle, Manager as _};

/// Canonical Tauri window label for Box 1 (ambient floating companion stage).
pub const WINDOW_PET: &str = "pet";
/// Canonical Tauri window label for Box 2 (focused companion panel).
pub const WINDOW_PANEL: &str = "panel";

/// Applies initial platform-native visual effects (macOS frosted glass / Windows Mica) to `panel`.
pub fn configure_windows(app: &AppHandle) {
    let Some(panel) = app.get_webview_window(WINDOW_PANEL) else {
        tracing::warn!("panel window missing during desktop setup");
        return;
    };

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
}

/// Updates the `always_on_top` OS window flag for Box 1 (`pet`).
pub fn apply_pet_always_on_top(app: &AppHandle, always_on_top: bool) {
    if let Some(pet) = app.get_webview_window(WINDOW_PET)
        && let Err(err) = pet.set_always_on_top(always_on_top)
    {
        tracing::warn!(error = %err, always_on_top, "failed to update pet always_on_top");
    }
}

/// Shows and focuses Box 2 (`panel`).
pub fn focus_panel(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        let _ = panel.show();
        let _ = panel.unminimize();
        let _ = panel.set_focus();
    }
}

/// Hides Box 2 (`panel`) back to background/tray.
pub fn hide_panel(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        let _ = panel.hide();
    }
}

/// Toggles Box 2 (`panel`): hides when currently visible and focused, otherwise shows and focuses.
pub fn toggle_panel(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window(WINDOW_PANEL) {
        let visible = panel.is_visible().unwrap_or(false);
        let focused = panel.is_focused().unwrap_or(false);
        if visible && focused {
            let _ = panel.hide();
        } else {
            let _ = panel.show();
            let _ = panel.unminimize();
            let _ = panel.set_focus();
        }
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
