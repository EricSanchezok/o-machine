// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native OS right-click context menu anchored to Box 1 (`pet`).

use o_machine_homie_core::contract::{PetDockSide, PetTrayMode, SettingsPatchInput};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::{AppHandle, Manager as _, WebviewWindow};

use crate::app::HomieAppState;
use crate::windows::{self, WINDOW_PET};

const PET_MENU_TOGGLE_PANEL: &str = "pet_toggle_panel";
const PET_MENU_TOGGLE_DND: &str = "pet_toggle_dnd";
const PET_MENU_TOGGLE_DOCK: &str = "pet_toggle_dock";
const PET_MENU_HIDE_PET: &str = "pet_hide_pet";

/// Registers the native context menu action dispatcher once on Box 1 (`pet`).
pub(crate) fn attach_pet_menu_handler(app: &AppHandle, pet: &WebviewWindow) {
    let handle = app.clone();
    pet.on_menu_event(move |_win, event| match event.id().as_ref() {
        PET_MENU_TOGGLE_PANEL => {
            let _ = windows::toggle_panel_visibility(&handle);
        }
        PET_MENU_TOGGLE_DND => {
            let app_state = handle.state::<HomieAppState>();
            let runtime = app_state.runtime();
            let next_dnd = !runtime.settings_snapshot().preferences.dnd;
            let _ = runtime.patch_settings(&SettingsPatchInput {
                dnd: Some(next_dnd),
                ..SettingsPatchInput::default()
            });
        }
        PET_MENU_TOGGLE_DOCK => windows::toggle_pet_dock(&handle),
        PET_MENU_HIDE_PET => windows::toggle_pet(&handle),
        _ => {}
    });
}

/// Pops up Homie's native OS right-click context menu anchored to Box 1 (`pet`).
pub(crate) fn show_pet_context_menu(app: &AppHandle) {
    let Some(pet) = app.get_webview_window(WINDOW_PET) else {
        return;
    };
    let _ = windows::set_pet_tray(app, PetTrayMode::Closed);
    let app_state = app.state::<HomieAppState>();
    let runtime = app_state.runtime();
    let dnd = runtime.settings_snapshot().preferences.dnd;
    let docked = runtime.avatar_snapshot().dock.side != PetDockSide::None;
    let panel_visible = windows::panel_window_state(app).open;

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
