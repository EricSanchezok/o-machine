// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stateless native entry points. Neither operation opens a session or a credential vault.

use crate::{
    BridgeError,
    executor::execute,
    types::{PairingPreview, StagedAttachment},
};
use o_machine_roamie_core::{contract::machine, runtime};
use zeroize::Zeroizing;

#[uniffi::export]
pub fn preview_pairing(uri: String, now_ms: i64) -> Result<PairingPreview, BridgeError> {
    let preview = machine::PairingPreview::from_uri(&Zeroizing::new(uri), now_ms)?;
    Ok(PairingPreview {
        machine_id: preview.machine_id.to_string(),
        expires_at_ms: preview.expires_at_ms,
    })
}

#[uniffi::export]
pub async fn prepare_photo(photo: StagedAttachment) -> Result<StagedAttachment, BridgeError> {
    execute(async move { Ok(runtime::prepare_photo(photo.try_into()?).await?.into()) }).await
}
