// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native-only audio transfers. The JavaScript boundary receives settings and meter levels.

use crate::{BridgeError, SessionHandle, executor::execute, types::ResolvedSpeech};
use o_machine_roamie_core::{RoamieError, runtime};
use std::sync::Arc;

#[derive(uniffi::Object)]
pub struct SpeechReading {
    reading: runtime::SpeechReading,
}

#[uniffi::export]
impl SpeechReading {
    pub fn part_count(&self) -> u32 {
        u32::try_from(self.reading.part_count()).unwrap_or_default()
    }

    pub fn hands_free(&self) -> bool {
        self.reading.hands_free
    }

    pub async fn synthesize_part(self: Arc<Self>, index: u32) -> Result<Vec<u8>, BridgeError> {
        execute(async move { self.reading.synthesize_part(index as usize).await }).await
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
            Ok(Arc::new(SpeechReading { reading }))
        })
        .await
    }
}
