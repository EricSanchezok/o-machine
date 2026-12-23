// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 11 (`blob`): eager staged attachment compression & streaming uploads,
//! authenticated UTF-8 text preview, Chrome-style instant downloads into the configured downloads
//! directory, and cached native OS attachment opening.

use o_machine_homie_core::contract::{
    AttachmentReference, BlobDownloadInput, BlobDownloadOutput, BlobOpenNativeInput,
    BlobOpenNativeOutput, BlobPresignInput, BlobPresignOutput, BlobPreviewInput, BlobReadTextInput,
    BlobReadTextOutput, BlobStageUploadsInput, BlobUploadItem,
};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt as _;

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Returns all currently tracked staged attachment uploads in insertion order.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_blob_upload_snapshot(state: State<'_, HomieAppState>) -> Vec<BlobUploadItem> {
    state.runtime().blob_upload_snapshot()
}

/// Registers approved local files for immediate background compression and concurrent upload.
#[tauri::command]
pub(crate) async fn homie_blob_stage_uploads(
    state: State<'_, HomieAppState>,
    input: BlobStageUploadsInput,
) -> Result<Vec<BlobUploadItem>, HomieErrorPayload> {
    state
        .runtime()
        .stage_blob_uploads(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Immediately cancels an in-flight or staged attachment upload and removes it from staging.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_blob_cancel_upload(state: State<'_, HomieAppState>, upload_id: String) {
    state.runtime().cancel_blob_upload(&upload_id);
}

/// Retries a failed staged attachment upload in place, preserving its `upload_id`.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_blob_retry_upload(
    state: State<'_, HomieAppState>,
    upload_id: String,
) -> Result<BlobUploadItem, HomieErrorPayload> {
    state
        .runtime()
        .retry_blob_upload(&upload_id)
        .map_err(|err| map_err(&err))
}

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

/// Materializes a server blob in Homie's local content-addressed cache and opens safe
/// non-executable preview types with the default OS app (revealing scripts, executables,
/// HTML/SVG, and package bundles in the file manager instead of executing them).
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
    let target_path = std::path::Path::new(&out.opened_path);
    if o_machine_homie_core::runtime::is_safe_native_open_extension(target_path) {
        app.opener()
            .open_path(&out.opened_path, None::<&str>)
            .map_err(|err| HomieErrorPayload {
                code: "io".to_owned(),
                message: format!("failed to open attachment in system app: {err}"),
            })?;
    } else {
        app.opener()
            .reveal_item_in_dir(target_path)
            .map_err(|err| HomieErrorPayload {
                code: "io".to_owned(),
                message: format!("failed to reveal attachment in file manager: {err}"),
            })?;
    }
    Ok(out)
}

/// Mints (or returns a cached) short-lived inline presigned download URL for any server blob.
#[tauri::command]
pub(crate) async fn homie_blob_presign(
    state: State<'_, HomieAppState>,
    input: BlobPresignInput,
) -> Result<BlobPresignOutput, HomieErrorPayload> {
    state
        .runtime()
        .presign_blob(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Reuse the selected attachment without transferring the original.
#[tauri::command]

pub(crate) async fn homie_blob_stage_history(
    state: State<'_, HomieAppState>,
    input: AttachmentReference,
) -> Result<BlobUploadItem, HomieErrorPayload> {
    state
        .runtime()
        .stage_history_attachment(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Grant a local URL for one image size in this session.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_blob_preview(
    state: State<'_, HomieAppState>,
    input: BlobPreviewInput,
) -> Result<String, HomieErrorPayload> {
    state
        .runtime()
        .blob_preview_url(&input)
        .map_err(|err| map_err(&err))
}
