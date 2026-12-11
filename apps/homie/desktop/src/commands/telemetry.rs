// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 9 (`telemetry`): live OMS status gauges, usage curves & call ledger.

use o_machine_homie_core::contract::{TelemetryOverview, TelemetryOverviewInput};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::State;

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Fetches a combined live OMS telemetry overview over the requested reporting window.
#[tauri::command]
pub(crate) async fn homie_telemetry_overview(
    state: State<'_, HomieAppState>,
    input: TelemetryOverviewInput,
) -> Result<TelemetryOverview, HomieErrorPayload> {
    state
        .runtime()
        .telemetry_overview(input)
        .await
        .map_err(|err| map_err(&err))
}
