// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native entry points that never open a session or start the connection worker.

use crate::{
    BridgeError,
    callbacks::NativeSecretVault,
    executor::execute,
    types::{PairingPreview, StagedAttachment},
};
use o_machine_roamie_core::{contract::machine, runtime};
use zeroize::Zeroizing;

/// Import metadata only. The prefix never authorizes decoding or export.
#[derive(uniffi::Record)]
pub struct ImageFileType {
    pub mime: String,
    pub suffix: String,
    pub can_optimize_upload: bool,
}

/// Detect the encoding before showing a camera or provider file in a draft.
/// Native callers pass the first 32 bytes of their private copy.
#[uniffi::export]
#[expect(
    clippy::needless_pass_by_value,
    reason = "UniFFI maps owned bytes to Kotlin ByteArray and Swift Data, like the other photo entry points."
)]
pub fn detect_image_type(prefix: Vec<u8>) -> Option<ImageFileType> {
    let format = raster::RasterFormat::detect(&prefix)?;
    Some(ImageFileType {
        mime: format.mime().to_owned(),
        suffix: format.extension().to_owned(),
        can_optimize_upload: format.can_optimize_upload(),
    })
}

#[uniffi::export]
pub fn preview_pairing(uri: String, now_ms: i64) -> Result<PairingPreview, BridgeError> {
    let preview = machine::PairingPreview::from_uri(&Zeroizing::new(uri), now_ms)?;
    Ok(PairingPreview {
        machine_id: preview.machine_id.to_string(),
        expires_at_ms: preview.expires_at_ms,
    })
}

#[uniffi::export]
pub async fn photo_thumbnail(bytes: Vec<u8>) -> Result<Option<Vec<u8>>, BridgeError> {
    execute(async move { runtime::photo_thumbnail(bytes).await }).await
}

#[uniffi::export]
pub async fn preview_original_photo(bytes: Vec<u8>) -> Result<Option<Vec<u8>>, BridgeError> {
    execute(async move { runtime::preview_original_photo(bytes).await }).await
}

#[uniffi::export]
pub async fn prepare_photo(photo: StagedAttachment) -> Result<StagedAttachment, BridgeError> {
    execute(async move { Ok(runtime::prepare_photo(photo.try_into()?).await?.into()) }).await
}

#[uniffi::export]
pub fn recognizes_notification(
    vault: &NativeSecretVault,
    instance_id: &str,
    hint: String,
    trusted_origins: &[String],
) -> bool {
    runtime::recognizes_notification(vault, instance_id, &Zeroizing::new(hint), trusted_origins)
}
