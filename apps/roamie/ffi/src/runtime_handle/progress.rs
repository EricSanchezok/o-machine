// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The OS may select only a reference. Rust looks up the paired destination.

use super::{RoamieRuntimeHandle, SessionHandle, presentation::encode};
use crate::{BridgeError, executor::execute};

#[uniffi::export]
impl SessionHandle {
    pub async fn pin_progress(
        &self,
        bot_id: Option<String>,
        expected: Option<String>,
    ) -> Result<(), BridgeError> {
        let session = self.session.clone();
        let recipient = bot_id.map(TryInto::try_into).transpose()?;
        execute(async move { session.pin_progress(recipient, expected).await }).await
    }
}

#[uniffi::export]
impl RoamieRuntimeHandle {
    pub async fn unpin_progress(&self, reference: String) -> Result<(), BridgeError> {
        let runtime = self.runtime.clone();
        execute(async move { runtime.unpin_progress(reference).await }).await
    }

    pub async fn open_progress(&self, reference: String) -> Result<String, BridgeError> {
        let runtime = self.runtime.clone();
        execute(async move { encode(&runtime.open_progress(reference).await?) }).await
    }
}
