// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 11 (`blob`): authenticated UTF-8 text preview, Chrome-style instant
//! downloads into the configured downloads directory, and cached native OS attachment opening.

use o_machine_homie_core::contract::{
    BlobDownloadInput, BlobDownloadOutput, BlobOpenNativeInput, BlobOpenNativeOutput,
    BlobReadTextInput, BlobReadTextOutput,
};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt as _;

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Reads a bounded UTF-8 text slice of a server blob for in-app document/code/CSV preview.
#[tauri::command]
pub(crate) async fn homie_blob_read_text(
    state: State<'_, HomieAppState>,
    input: BlobReadTextInput,
) -> Result<BlobReadTextOutput, HomieErrorPayload> {
    state
        .runtime()
        .read_blob_text(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Downloads a server blob directly into the user's configured downloads directory with atomic
/// collision-free naming.
#[tauri::command]
pub(crate) async fn homie_blob_download(
    state: State<'_, HomieAppState>,
    input: BlobDownloadInput,
) -> Result<BlobDownloadOutput, HomieErrorPayload> {
    state
        .runtime()
        .download_blob(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Materializes a server blob in Homie's local content-addressed cache and opens it with the
/// user's default native OS application.
#[tauri::command]
pub(crate) async fn homie_blob_open_native(
    app: AppHandle,
    state: State<'_, HomieAppState>,
    input: BlobOpenNativeInput,
) -> Result<BlobOpenNativeOutput, HomieErrorPayload> {
    let out = state
        .runtime()
        .prepare_native_blob_file(&input)
        .await
        .map_err(|err| map_err(&err))?;
    app.opener()
        .open_path(&out.opened_path, None::<&str>)
        .map_err(|err| HomieErrorPayload {
            code: "io".to_owned(),
            message: format!("failed to open attachment in system app: {err}"),
        })?;
    Ok(out)
}
