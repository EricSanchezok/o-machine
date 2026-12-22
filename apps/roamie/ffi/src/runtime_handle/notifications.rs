// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The host constructs the enrollment address directly from platform callbacks.
//! Only snapshots, preferences and already authenticated destinations can reach JS.

use super::{RoamieRuntimeHandle, SessionHandle, presentation::encode};
use crate::{BridgeError, executor::execute};
use o_machine_roamie_core::{
    contract::push::{PushAddress, PushLanguage, PushPreferences},
    runtime::{PushEnrollment, RuntimeError},
};
use zeroize::Zeroizing;

#[uniffi::export]
impl SessionHandle {
    pub async fn notification_settings(&self) -> Result<String, BridgeError> {
        let session = self.session.clone();
        execute(async move { encode(&session.push_snapshot().await?) }).await
    }

    pub async fn notification_directory(
        &self,
        trusted_origins: Vec<String>,
    ) -> Result<String, BridgeError> {
        let session = self.session.clone();
        execute(async move { encode(&session.push_directory(trusted_origins).await?) }).await
    }

    /// Native only. Never forward the address, callback extras or credentials to a UI event.
    pub async fn enroll_notifications(
        &self,
        namespace: String,
        trusted_origins: Vec<String>,
        address: String,
        chinese: bool,
    ) -> Result<(), BridgeError> {
        let session = self.session.clone();
        let encoded = Zeroizing::new(address);
        execute(async move {
            if encoded.len() > 6144 {
                return Err(RuntimeError::InvalidConfiguration);
            }
            let address: PushAddress =
                serde_json::from_str(&encoded).map_err(|_| RuntimeError::InvalidConfiguration)?;
            let language = if chinese {
                PushLanguage::ZhHans
            } else {
                PushLanguage::En
            };
            session
                .enroll_push(PushEnrollment {
                    namespace,
                    trusted_origins,
                    address,
                    language,
                })
                .await
        })
        .await
    }

    pub async fn update_notification_preferences(
        &self,
        preferences: String,
    ) -> Result<(), BridgeError> {
        let session = self.session.clone();
        execute(async move {
            if preferences.len() > 16_384 {
                return Err(RuntimeError::InvalidConfiguration);
            }
            let settings: PushPreferences = serde_json::from_str(&preferences)
                .map_err(|_| RuntimeError::InvalidConfiguration)?;
            session.update_push_preferences(settings).await
        })
        .await
    }

    pub async fn disable_notifications(&self) -> Result<bool, BridgeError> {
        let session = self.session.clone();
        execute(async move { session.disable_push().await }).await
    }
}

#[uniffi::export]
impl RoamieRuntimeHandle {
    /// Only invoke after a notification action or a native enrollment callback.
    pub async fn accept_notification(
        &self,
        hint: String,
        trusted_origins: Vec<String>,
    ) -> Result<String, BridgeError> {
        let runtime = self.runtime.clone();
        let hint = Zeroizing::new(hint);
        execute(async move { encode(&runtime.accept_notification(&hint, trusted_origins).await?) })
            .await
    }
}
