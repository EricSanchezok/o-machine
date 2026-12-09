// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native OS system tray / menu-bar skeleton for Homie.

use tauri::AppHandle;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;

use crate::windows;

const TRAY_OPEN_PANEL: &str = "open_panel";
const TRAY_TOGGLE_PET: &str = "toggle_pet";
const TRAY_QUIT: &str = "quit";

/// Registers Homie's native system tray icon and minimal 3-item menu.
pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let open_panel = MenuItem::with_id(app, TRAY_OPEN_PANEL, "Open Homie", true, None::<&str>)?;
    let toggle_pet =
        MenuItem::with_id(app, TRAY_TOGGLE_PET, "Show / Hide Pet", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, TRAY_QUIT, "Quit Homie", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open_panel, &toggle_pet, &quit])?;

    let mut builder = TrayIconBuilder::new()
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app_handle, event| match event.id().as_ref() {
            TRAY_OPEN_PANEL => windows::focus_panel(app_handle),
            TRAY_TOGGLE_PET => windows::toggle_pet(app_handle),
            TRAY_QUIT => app_handle.exit(0),
            _ => {}
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let _tray = builder.build(app)?;
    Ok(())
}
