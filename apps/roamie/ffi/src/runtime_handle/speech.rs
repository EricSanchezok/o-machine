// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native-only audio transfers. The JavaScript boundary receives settings and meter levels.

use crate::{
    BridgeError, SessionHandle,
    executor::{Cursor, execute},
    types::ResolvedSpeech,
};
use o_machine_roamie_core::{RoamieError, runtime};
use std::sync::Arc;

#[derive(uniffi::Object)]
pub struct SpeechReading {
    cursor: Arc<Cursor<runtime::SpeechReading>>,
    hands_free: bool,
}

#[uniffi::export]
impl SpeechReading {
    pub fn hands_free(&self) -> bool {
        self.hands_free
    }

    pub async fn next_wave(self: Arc<Self>) -> Result<Option<Vec<u8>>, BridgeError> {
        execute(async move {
            self.cursor
                .read(async |reading| reading.next_wave().await)
                .await
        })
        .await
    }
}

#[uniffi::export]
impl SessionHandle {
    /// Resolve recognition and playback independently. The domain checks which
    /// capabilities the requested interaction needs before starting any audio.
    pub async fn resolve_speech(
        &self,
        preferred: Option<String>,
    ) -> Result<ResolvedSpeech, BridgeError> {
        let session = self.session.clone();
        execute(async move {
            let target = session.resolve_speech(preferred).await?;
            Ok(ResolvedSpeech {
                namespace: target.namespace,
                revision: target.revision.to_string(),
                recognition: target.recognition.into(),
                playback: target.playback.into(),
            })
        })
        .await
    }

    pub async fn preview_voice(
        &self,
        namespace: String,
        voice: String,
        chinese: bool,
        revision: String,
        synthesis_speed: Option<f64>,
    ) -> Result<Vec<u8>, BridgeError> {
        let session = self.session.clone();
        execute(async move {
            let revision = revision
                .parse()
                .map_err(|_| RoamieError::InvalidTransition)?;
            session
                .preview_voice(namespace, voice, chinese, revision, synthesis_speed)
                .await
        })
        .await
    }

    pub async fn recognize_capture(
        &self,
        namespace: String,
        operation_id: String,
        audio: Vec<u8>,
    ) -> Result<String, BridgeError> {
        let session = self.session.clone();
        execute(async move {
            session
                .recognize_capture(namespace, operation_id.try_into()?, audio)
                .await
        })
        .await
    }

    pub async fn prepare_reading(
        &self,
        namespace: String,
        operation_id: String,
    ) -> Result<Arc<SpeechReading>, BridgeError> {
        let session = self.session.clone();
        execute(async move {
            let reading = session
                .prepare_reading(namespace, operation_id.try_into()?)
                .await?;
            Ok(Arc::new(SpeechReading {
                hands_free: reading.hands_free,
                cursor: Cursor::new(reading),
            }))
        })
        .await
    }
}
