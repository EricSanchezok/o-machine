// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native-only audio transfers. The JavaScript boundary receives settings and meter levels.

use crate::{
    BridgeError, FailureCode, SessionHandle,
    capture::{CaptureMode, SpeechCapture},
    executor::{Cursor, execute},
    types::{ResolvedSpeech, UtteranceOutcome},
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

    pub fn cancel(&self) {
        self.cursor.cancel();
    }

    pub async fn next_wave(self: Arc<Self>) -> Result<Option<Vec<u8>>, BridgeError> {
        struct CancelOnDrop {
            cursor: Arc<Cursor<runtime::SpeechReading>>,
            armed: bool,
        }
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                if self.armed {
                    self.cursor.cancel();
                }
            }
        }
        let mut cancel_on_drop = CancelOnDrop {
            cursor: self.cursor.clone(),
            armed: true,
        };
        let result = execute(async move {
            let mut attempted = false;
            let result = self
                .cursor
                .read(async |reading| {
                    attempted = true;
                    reading.next_wave().await
                })
                .await;
            if attempted && result.is_err() {
                self.cursor.cancel();
            }
            result
        })
        .await;
        cancel_on_drop.armed = false;
        result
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

    /// Open and bind a microphone stream to the active `Listening` capture operation.
    pub async fn open_capture(
        &self,
        operation_id: String,
        mode: CaptureMode,
    ) -> Result<Arc<SpeechCapture>, BridgeError> {
        let session = self.session.clone();
        execute(async move {
            let input = session.open_capture(operation_id.try_into()?, mode).await?;
            Ok(Arc::new(SpeechCapture::from_input(input)))
        })
        .await
    }

    /// Recognize closed microphone input from the session-bound capture and enqueue
    /// only a complete transcript.
    pub async fn transcribe_utterance(
        &self,
        namespace: String,
        operation_id: String,
        local_message_id: String,
    ) -> Result<UtteranceOutcome, BridgeError> {
        let session = self.session.clone();
        execute(async move {
            let outcome = session
                .transcribe_utterance(
                    namespace,
                    operation_id.try_into()?,
                    local_message_id.try_into()?,
                )
                .await?;
            Ok(outcome.into())
        })
        .await
    }

    /// Clear a recoverable hands-free playback error without ending the call.
    /// Returns false when the error is non-recoverable and must fail the call.
    pub async fn recover_failed_playback(
        &self,
        operation_id: String,
        failure: FailureCode,
    ) -> Result<bool, BridgeError> {
        let Some(error) = failure.to_runtime_error() else {
            return Ok(false);
        };
        let session = self.session.clone();
        execute(async move {
            session
                .recover_failed_playback(operation_id.try_into()?, error)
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
