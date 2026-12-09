// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for cloud extension catalog visibility.

use o_machine_homie_core::contract::ExtensionsSnapshot;
use tauri::State;

use crate::app::HomieAppState;

/// Returns the combined cloud extensions and local workspace snapshot.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_extensions_get_snapshot(state: State<'_, HomieAppState>) -> ExtensionsSnapshot {
    state.runtime().extensions_snapshot()
}
