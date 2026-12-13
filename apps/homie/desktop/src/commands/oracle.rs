// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 10 (`oracle`): LLM provider CRUD, failover routes, `models.dev`
//! catalog lookup, and live connectivity probing.

use o_machine_homie_core::contract::{
    OracleCatalogQueryInput, OracleCatalogSnapshot, OracleDefaultsPatchInput, OracleProbeInput,
    OracleProbeReport, OracleProviderPutInput, OracleRoutePutInput, OracleSnapshot,
};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::State;

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Fetches default model slots, configured LLM providers, failover routes, and exposed models.
#[tauri::command]
pub(crate) async fn homie_oracle_snapshot(
    state: State<'_, HomieAppState>,
) -> Result<OracleSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .oracle_snapshot()
        .await
        .map_err(|err| map_err(&err))
}

/// Hot-patches kernel default model slots and reasoning effort (`config.patch`).
#[tauri::command]
pub(crate) async fn homie_oracle_patch_defaults(
    state: State<'_, HomieAppState>,
    input: OracleDefaultsPatchInput,
) -> Result<OracleSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .oracle_patch_defaults(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Creates or hot-updates an LLM provider and encrypted vault credentials.
#[tauri::command]
pub(crate) async fn homie_oracle_put_provider(
    state: State<'_, HomieAppState>,
    input: OracleProviderPutInput,
) -> Result<OracleSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .oracle_put_provider(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Deletes a managed provider or tombstones a bootstrap provider.
#[tauri::command]
pub(crate) async fn homie_oracle_delete_provider(
    state: State<'_, HomieAppState>,
    id: String,
) -> Result<OracleSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .oracle_delete_provider(&id)
        .await
        .map_err(|err| map_err(&err))
}

/// Resets runtime overlays/tombstones for a provider back to its bootstrap baseline.
#[tauri::command]
pub(crate) async fn homie_oracle_reset_provider(
    state: State<'_, HomieAppState>,
    id: String,
) -> Result<OracleSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .oracle_reset_provider(&id)
        .await
        .map_err(|err| map_err(&err))
}

/// Creates or hot-updates a logical failover route alias.
#[tauri::command]
pub(crate) async fn homie_oracle_put_route(
    state: State<'_, HomieAppState>,
    input: OracleRoutePutInput,
) -> Result<OracleSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .oracle_put_route(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Deletes or tombstones a logical failover route alias.
#[tauri::command]
pub(crate) async fn homie_oracle_delete_route(
    state: State<'_, HomieAppState>,
    alias: String,
) -> Result<OracleSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .oracle_delete_route(&alias)
        .await
        .map_err(|err| map_err(&err))
}

/// Resets runtime overlays/tombstones for a failover route back to its bootstrap baseline.
#[tauri::command]
pub(crate) async fn homie_oracle_reset_route(
    state: State<'_, HomieAppState>,
    alias: String,
) -> Result<OracleSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .oracle_reset_route(&alias)
        .await
        .map_err(|err| map_err(&err))
}

/// Queries vendors and optional vendor models from the live `models.dev` catalog.
#[tauri::command]
pub(crate) async fn homie_oracle_catalog(
    state: State<'_, HomieAppState>,
    input: OracleCatalogQueryInput,
) -> Result<OracleCatalogSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .oracle_catalog(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Runs a live connectivity probe against a saved route/model or unsaved draft provider.
#[tauri::command]
pub(crate) async fn homie_oracle_probe(
    state: State<'_, HomieAppState>,
    input: OracleProbeInput,
) -> Result<OracleProbeReport, HomieErrorPayload> {
    state
        .runtime()
        .oracle_probe(&input)
        .await
        .map_err(|err| map_err(&err))
}
