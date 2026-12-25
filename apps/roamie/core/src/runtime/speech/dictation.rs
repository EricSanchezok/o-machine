// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A hands-free utterance is the unit of delivery. Each provider call
//! consumes only a bounded, completed piece of that utterance.

use std::sync::Arc;

use om_ext_speech::{RECOGNIZE_PART, SpeechClient, SpeechState};
use zeroize::Zeroizing;

use super::{
    RuntimeError, RuntimeResult, SessionHandle, is_recoverable_hands_free_speech_error,
    require_service,
};
use crate::{
    RoamieError,
    capture::{MicrophoneInput, NextUtterance},
    contract::{
        identifiers::{LocalMessageId, VoiceOperationId},
        voice::{
            SpeechRecognitionState, UtteranceAcceptance, VoiceCaptureState, VoiceInteractionMode,
        },
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtteranceOutcome {
    /// Complete utterance group was accepted and enqueued into the outbox.
    Enqueued,
    /// Utterance text was retained; waiting for an in-progress continuation to end.
    AwaitingContinuation,
    /// Recoverable recognition error retired this group; caller should surface a notice.
    Skipped,
    /// Utterance belonged to an already-discarded group; drop silently with no notice.
    AlreadyDiscarded,
}

fn is_recoverable_recognition_error(error: RuntimeError) -> bool {
    is_recoverable_hands_free_speech_error(error)
        || matches!(error, RuntimeError::Domain(RoamieError::InvalidAttachment))
}

fn is_no_space_script(c: char) -> bool {
    matches!(
        c,
        '\u{0E00}'..='\u{0E7F}' // Thai
            | '\u{0E80}'..='\u{0EFF}' // Lao
            | '\u{0F00}'..='\u{0FFF}' // Tibetan
            | '\u{1000}'..='\u{109F}' // Myanmar
            | '\u{1780}'..='\u{17FF}' // Khmer
            | '\u{3000}'..='\u{303F}' // CJK Symbols and Punctuation
            | '\u{3040}'..='\u{309F}' // Hiragana
            | '\u{30A0}'..='\u{30FF}' // Katakana
            | '\u{31F0}'..='\u{31FF}' // Katakana Phonetic Extensions
            | '\u{3400}'..='\u{4DBF}' // CJK Unified Ideographs Extension A
            | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
            | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
            | '\u{FF00}'..='\u{FFEF}' // Halfwidth and Fullwidth Forms
            | '\u{20000}'..='\u{3FFFF}' // CJK Unified Ideographs Extensions B-I
    )
}

fn is_opening_punctuation(c: char) -> bool {
    matches!(c, '(' | '[' | '{' | '“' | '‘' | '«' | '/' | '-')
}

fn is_closing_or_trailing_punctuation(c: char) -> bool {
    matches!(
        c,
        ',' | '.' | '!' | '?' | ';' | ':' | ')' | ']' | '}' | '”' | '’' | '»' | '%'
    )
}

pub fn append_part_text(target: &mut String, part: &str) {
    let next = part.trim();
    if next.is_empty() {
        return;
    }
    if let (Some(last), Some(first)) = (target.chars().next_back(), next.chars().next())
        && !last.is_whitespace()
        && !first.is_whitespace()
        && !is_no_space_script(last)
        && !is_no_space_script(first)
        && !is_opening_punctuation(last)
        && !is_closing_or_trailing_punctuation(first)
    {
        target.push(' ');
    }
    target.push_str(next);
}

impl SessionHandle {
    /// Drain completed hands-free utterances from the session-bound `MicrophoneInput`,
    /// pinning one Speech revision across the entire utterance group.
    pub async fn transcribe_utterance(
        &self,
        namespace: String,
        operation: VoiceOperationId,
        message: LocalMessageId,
    ) -> RuntimeResult<UtteranceOutcome> {
        let mut supports_parts: Option<bool> = None;
        loop {
            let (input, mut pinned_revision) = self.require_hands_free_capture(operation).await?;
            let parts = match input.take_next_utterance() {
                Ok(NextUtterance::AlreadyDiscarded) => {
                    let more = self
                        .call(move |session, resources| {
                            Ok(resources.store.transition(&mut session.stored, |chat| {
                                chat.advance_discarded_utterance(operation, &session.id)
                            })?)
                        })
                        .await?;
                    if more {
                        continue;
                    }
                    return Ok(UtteranceOutcome::AlreadyDiscarded);
                }
                Ok(NextUtterance::Ready(parts)) => parts,
                Err(error) => {
                    let error = RuntimeError::from(error);
                    if is_recoverable_recognition_error(error) {
                        return self.skip_failed_utterance_group(operation, input).await;
                    }
                    return Err(error);
                }
            };

            let text = match self
                .recognize_parts(
                    &namespace,
                    operation,
                    &input,
                    parts,
                    &mut supports_parts,
                    &mut pinned_revision,
                )
                .await
            {
                Ok(text) => text,
                Err(error) if is_recoverable_recognition_error(error) => {
                    return self.skip_failed_utterance_group(operation, input).await;
                }
                Err(error) => return Err(error),
            };

            let microphone = Arc::clone(&input);
            let outcome = self
                .call(move |session, resources| {
                    let busy = microphone.has_speech()?;
                    match session.admit_outbox_if(
                        |stored, id| {
                            Ok(resources.store.transition(stored, |chat| {
                                chat.accept_utterance(operation, message, &text, busy, id)
                            })?)
                        },
                        |accepted| *accepted == UtteranceAcceptance::Enqueued,
                    ) {
                        Ok(UtteranceAcceptance::MoreQueued) => Ok(None),
                        Ok(UtteranceAcceptance::AwaitingContinuation) => {
                            Ok(Some(UtteranceOutcome::AwaitingContinuation))
                        }
                        Ok(UtteranceAcceptance::Enqueued) => Ok(Some(UtteranceOutcome::Enqueued)),
                        Err(RuntimeError::Domain(RoamieError::InvalidAttachment)) => {
                            let chat = session.stored.chat()?;
                            chat.can_clear_failed_operation(operation, &session.id)?;
                            let count = chat.queued_utterances();
                            microphone.discard_failed_group(count)?;
                            resources.store.transition(&mut session.stored, |chat| {
                                chat.clear_failed_operation(operation, &session.id)
                            })?;
                            Ok(Some(UtteranceOutcome::Skipped))
                        }
                        Err(error) => Err(error),
                    }
                })
                .await?;
            if let Some(finished) = outcome {
                return Ok(finished);
            }
        }
    }

    async fn require_hands_free_capture(
        &self,
        operation: VoiceOperationId,
    ) -> RuntimeResult<(Arc<MicrophoneInput>, Option<u64>)> {
        self.call(move |session, _| {
            let chat = session.stored.chat()?;
            let voice = chat.voice_snapshot();
            if voice.mode != Some(VoiceInteractionMode::HandsFree)
                || voice.recognition
                    != (SpeechRecognitionState::Finalizing {
                        operation_id: operation,
                    })
            {
                return Err(RoamieError::StaleOperation.into());
            }
            let VoiceCaptureState::Listening {
                operation_id: capture_id,
                ..
            } = voice.capture
            else {
                return Err(RoamieError::StaleOperation.into());
            };
            let Some((bound_id, input)) = &session.capture else {
                return Err(RoamieError::StaleOperation.into());
            };
            if *bound_id != capture_id {
                return Err(RoamieError::StaleOperation.into());
            }
            Ok((Arc::clone(input), chat.pinned_revision()))
        })
        .await
    }

    async fn skip_failed_utterance_group(
        &self,
        operation: VoiceOperationId,
        input: Arc<MicrophoneInput>,
    ) -> RuntimeResult<UtteranceOutcome> {
        self.call(move |session, resources| {
            let chat = session.stored.chat()?;
            chat.can_clear_failed_operation(operation, &session.id)?;
            let count = chat.queued_utterances();
            // Validate and discard microphone group before committing domain state.
            input.discard_failed_group(count)?;
            resources.store.transition(&mut session.stored, |chat| {
                chat.clear_failed_operation(operation, &session.id)
            })?;
            Ok(UtteranceOutcome::Skipped)
        })
        .await
    }

    async fn recognize_parts(
        &self,
        namespace: &str,
        operation: VoiceOperationId,
        input: &MicrophoneInput,
        parts: Vec<Zeroizing<Vec<u8>>>,
        supports_parts: &mut Option<bool>,
        pinned_revision: &mut Option<u64>,
    ) -> RuntimeResult<String> {
        let mut cached_supports_parts = *supports_parts;
        let mut active_revision = *pinned_revision;
        let result = self
            .control(|client| async move {
                let advertised = if let Some(value) = cached_supports_parts {
                    value
                } else {
                    let service = require_service(&client, namespace).await?;
                    let value = service
                        .actions
                        .iter()
                        .any(|action| action == RECOGNIZE_PART);
                    cached_supports_parts = Some(value);
                    value
                };
                let speech = SpeechClient::new(&client, namespace)?;
                let revision = if advertised {
                    if let Some(revision) = active_revision {
                        Some(revision)
                    } else {
                        let settings = speech.status().await?;
                        if settings.recognition_state != SpeechState::Configured {
                            return Err(RoamieError::SpeechUnavailable.into());
                        }
                        self.call(move |session, resources| {
                            Ok(resources.store.transition(&mut session.stored, |chat| {
                                chat.set_pinned_revision(operation, settings.revision, &session.id)
                            })?)
                        })
                        .await?;
                        active_revision = Some(settings.revision);
                        Some(settings.revision)
                    }
                } else {
                    if parts.len() > 1 {
                        return Err(RoamieError::SpeechUnavailable.into());
                    }
                    None
                };
                let mut text = String::new();
                for part in parts {
                    self.require_recognition(operation).await?;
                    // Mute clears the input immediately, even before the runtime
                    // processes its queued interruption.
                    input.require_open()?;
                    let result = if let Some(revision) = revision {
                        speech.recognize_part(&part, revision).await?
                    } else {
                        speech.recognize(&part).await?
                    };
                    // Keep genuine repetitions. The provider does not return word times.
                    append_part_text(&mut text, &result);
                }
                Ok((text, cached_supports_parts, active_revision))
            })
            .await?;
        *supports_parts = result.1;
        *pinned_revision = result.2;
        Ok(result.0)
    }
}
