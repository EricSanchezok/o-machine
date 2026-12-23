// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 4 (`extension`): universal extension discovery, declarative config,
//! generic Control Plane RPC pass-through, and custom signal emission.

use o_machine_homie_core::contract::{
    ExtensionConfigPatchInput, ExtensionControlCallInput, ExtensionControlCallOutput,
    ExtensionToggleInput, ExtensionsSnapshot, OAuthLoopbackCallback, OAuthLoopbackStart,
};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::State;

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Returns the current [`ExtensionsSnapshot`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_extension_snapshot(state: State<'_, HomieAppState>) -> ExtensionsSnapshot {
    state.runtime().extension_snapshot()
}

/// Forces a fresh reload of `ext.list`, `control.list(Extensions)`, and `signal.list`.
#[tauri::command]
pub(crate) async fn homie_extension_refresh(
    state: State<'_, HomieAppState>,
) -> Result<ExtensionsSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .extension_refresh()
        .await
        .map_err(|err| map_err(&err))
}

/// Inspects full manifest, permissions, contracts, and stderr tail (`ext.get`).
#[tauri::command]
pub(crate) async fn homie_extension_get(
    state: State<'_, HomieAppState>,
    id: String,
) -> Result<String, HomieErrorPayload> {
    state
        .runtime()
        .extension_get(&id)
        .await
        .map_err(|err| map_err(&err))
}

/// Enables or disables a host-supervised extension (`ext.enable` / `ext.disable`).
#[tauri::command]
pub(crate) async fn homie_extension_toggle(
    state: State<'_, HomieAppState>,
    input: ExtensionToggleInput,
) -> Result<ExtensionsSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .extension_toggle(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Restarts an enabled host-supervised extension (`ext.reload`).
#[tauri::command]
pub(crate) async fn homie_extension_reload(
    state: State<'_, HomieAppState>,
    id: String,
) -> Result<ExtensionsSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .extension_reload(&id)
        .await
        .map_err(|err| map_err(&err))
}

/// Uninstalls a host-supervised extension (`ext.remove`).
#[tauri::command]
pub(crate) async fn homie_extension_remove(
    state: State<'_, HomieAppState>,
    id: String,
) -> Result<ExtensionsSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .extension_remove(&id)
        .await
        .map_err(|err| map_err(&err))
}

/// Fetches an extension's declarative `[config]` schema and redacted state (`ext.config.get`).
#[tauri::command]
pub(crate) async fn homie_extension_config_get(
    state: State<'_, HomieAppState>,
    id: String,
) -> Result<String, HomieErrorPayload> {
    state
        .runtime()
        .extension_config_get(&id)
        .await
        .map_err(|err| map_err(&err))
}

/// Applies an atomic delta patch to an extension's host-managed config (`ext.config.patch`).
#[tauri::command]
pub(crate) async fn homie_extension_config_patch(
    state: State<'_, HomieAppState>,
    input: ExtensionConfigPatchInput,
) -> Result<String, HomieErrorPayload> {
    state
        .runtime()
        .extension_config_patch(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Runs an extension's connectivity probe (`ext.config.test`).
#[tauri::command]
pub(crate) async fn homie_extension_config_test(
    state: State<'_, HomieAppState>,
    id: String,
) -> Result<String, HomieErrorPayload> {
    state
        .runtime()
        .extension_config_test(&id)
        .await
        .map_err(|err| map_err(&err))
}

/// Invokes any live extension Control Plane `<namespace>.<action>` RPC.
#[tauri::command]
pub(crate) async fn homie_extension_control_call(
    state: State<'_, HomieAppState>,
    input: ExtensionControlCallInput,
) -> Result<ExtensionControlCallOutput, HomieErrorPayload> {
    state
        .runtime()
        .extension_control_call(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Starts an ephemeral local `127.0.0.1` OAuth loopback callback listener.
#[tauri::command]
pub(crate) async fn homie_extension_oauth_start_loopback(
    state: State<'_, HomieAppState>,
) -> Result<OAuthLoopbackStart, HomieErrorPayload> {
    state.oauth_loopback().start().await
}

/// Awaits the single browser callback captured by `flow_id`.
#[tauri::command]
pub(crate) async fn homie_extension_oauth_wait_loopback(
    state: State<'_, HomieAppState>,
    flow_id: String,
) -> Result<OAuthLoopbackCallback, HomieErrorPayload> {
    state.oauth_loopback().wait(&flow_id).await
}

/// Cancels an active OAuth loopback listener and releases its ephemeral local port.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_extension_oauth_cancel_loopback(
    state: State<'_, HomieAppState>,
    flow_id: String,
) {
    state.oauth_loopback().cancel(&flow_id);
}

#[tauri::command]
pub(crate) async fn homie_review_todo(
    state: State<'_, HomieAppState>,
    session: String,
    target: o_machine_homie_core::CompletionTarget,
) -> Result<o_machine_homie_core::CompletionReview, HomieErrorPayload> {
    state
        .runtime()
        .review_todo(&session, target)
        .await
        .map_err(|err| map_err(&err))
}

#[tauri::command]
pub(crate) async fn homie_confirm_todo(
    state: State<'_, HomieAppState>,
    session: String,
    review: o_machine_homie_core::CompletionReview,
) -> Result<(), HomieErrorPayload> {
    state
        .runtime()
        .confirm_todo(&session, review)
        .await
        .map_err(|err| map_err(&err))
}
