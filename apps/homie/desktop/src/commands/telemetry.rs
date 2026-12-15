// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 9 (`telemetry`): live OMS status gauges, usage curves & call ledger.

use o_machine_homie_core::contract::{
    ClientErrorReportInput, TelemetryOverview, TelemetryOverviewInput,
};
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

/// Records a bounded, rate-limited `WebView` error report into Homie's rolling diagnostic log.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_telemetry_report_client_error(
    state: State<'_, HomieAppState>,
    input: ClientErrorReportInput,
) {
    state.record_client_error(&input);
}
