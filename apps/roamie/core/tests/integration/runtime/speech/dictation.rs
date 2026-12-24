// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Replay actual recorder frames through the runtime, gateway and delivery queue.

use std::{sync::Arc, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gateway::{GatewayServer, ServerConfig};
use o_machine_roamie_core::{
    RoamieError,
    capture::{CaptureMode, FRAME_BYTES, MicrophoneInput, SpeechSignal},
    contract::{
        chat::{ChatMessageRole, ChatPart},
        identifiers::{LocalMessageId, VoiceOperationId},
        voice::{
            SpeechRecognitionState, VoiceCaptureState, VoiceEffect, VoiceInputFormat,
            VoiceInteractionMode,
        },
    },
    runtime::{AudioRequest, RoamieRuntime, SessionHandle, VoiceAction},
};
use om_ext_speech::{RECOGNIZE_PART, wave};
use proto::{ControlActionSpec, TokenPolicy};
use serde_json::json;
use tokio::sync::mpsc;

use super::super::wait_until;
use super::scripted::{ScriptedSpeech, open_loopback_full, speech_spec, status_payload};
use crate::harness::{Loopback, TestResult};

const SAMPLE: &[u8] = include_bytes!("../../../fixtures/nihao.wav");
const SILENCE: [u8; FRAME_BYTES] = [0; FRAME_BYTES];

struct Call {
    session: SessionHandle,
    microphone: Arc<MicrophoneInput>,
    recorder: VoiceOperationId,
    speech: Arc<ScriptedSpeech>,
    effects: mpsc::UnboundedReceiver<AudioRequest>,
}

async fn call(
    supports_parts: bool,
    scenario: impl AsyncFnOnce(&RoamieRuntime, &mut Call) -> TestResult,
) -> TestResult {
    let Loopback {
        listener,
        kernel,
        client,
        session: id,
        ..
    } = Loopback::new(None).await?;
    let speech = Arc::new(ScriptedSpeech::default());
    let mut spec = speech_spec("speech", false);
    if supports_parts {
        spec.actions
            .push(ControlActionSpec::new(RECOGNIZE_PART, RECOGNIZE_PART));
    }
    kernel
        .gateway()
        .register_control_service(spec, speech.clone())?;
    kernel.gateway().set_memory_token(
        "roamie-loopback-full",
        TokenPolicy::full(id.channel.source_id.clone()),
    )?;
    let gateway = GatewayServer::new(kernel.clone(), ServerConfig::default());
    let run = async {
        let root = tempfile::tempdir()?;
        let (runtime, pairing, mut effects) =
            open_loopback_full(root.path(), &id, client.endpoints()).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        session
            .voice(VoiceAction::Start {
                mode: VoiceInteractionMode::HandsFree,
                format: VoiceInputFormat::Dictation,
            })
            .await?;
        let VoiceEffect::StartCapture {
            operation_id: recorder,
            ..
        } = effects.recv().await.ok_or("missing capture")?.effect
        else {
            return Err("expected microphone".into());
        };
        let mut call = Call {
            session,
            speech,
            recorder,
            effects,
            microphone: Arc::new(MicrophoneInput::new(CaptureMode::HandsFree)),
        };
        let result = scenario(&runtime, &mut call).await;
        runtime.shutdown().await?;
        result
    };
    tokio::select! {
        result = gateway.serve_listener(listener) => { result?; Err("gateway stopped".into()) }
        result = tokio::time::timeout(Duration::from_secs(40), run) => result?,
    }
}

impl Call {
    async fn speak(&self, frames: usize) -> TestResult<Vec<u8>> {
        let word = &SAMPLE[wave::HEADER_BYTES..][..15 * FRAME_BYTES];
        let mut pcm = Vec::new();
        let mut starts = 0;
        for frame in word
            .as_chunks::<FRAME_BYTES>()
            .0
            .iter()
            .cycle()
            .take(frames)
        {
            pcm.extend_from_slice(frame);
            match self.microphone.accept_frame(frame, true)?.signal {
                SpeechSignal::Start => {
                    starts += 1;
                    self.session
                        .voice(VoiceAction::SpeechDetected(self.recorder))
                        .await?;
                }
                SpeechSignal::None => {}
                _ => return Err("continuous speech was cut off".into()),
            }
        }
        assert_eq!(starts, 1);
        Ok(pcm)
    }

    async fn pause(&self, pcm: &mut Vec<u8>) -> TestResult {
        for _ in 0..150 {
            pcm.extend_from_slice(&SILENCE);
            if self.microphone.accept_frame(&SILENCE, true)?.signal == SpeechSignal::End {
                self.session
                    .voice(VoiceAction::SpeechEnded(self.recorder))
                    .await?;
                return Ok(());
            }
        }
        Err("no endpoint".into())
    }

    async fn recognition(&mut self) -> TestResult<VoiceOperationId> {
        let VoiceEffect::TranscribeUtterance { operation_id, .. } = self
            .effects
            .recv()
            .await
            .ok_or("missing recognition")?
            .effect
        else {
            return Err("recorder restarted instead of transcribing".into());
        };
        assert_ne!(operation_id, self.recorder);
        Ok(operation_id)
    }

    async fn transcribe(&mut self, id: u128) -> TestResult<bool> {
        let operation = self.recognition().await?;
        Ok(self
            .session
            .transcribe_utterance(
                "speech".into(),
                operation,
                LocalMessageId::new(id)?,
                self.microphone.clone(),
            )
            .await?)
    }

    async fn nothing_sent(&self) -> TestResult {
        let chat = self.session.snapshot().await?.chat;
        assert!(chat.outbox.is_empty() && chat.messages.is_empty());
        Ok(())
    }
}

async fn one_message(runtime: &RoamieRuntime, expected: &str) -> TestResult {
    let snapshot = wait_until(runtime, |s| !s.chat.messages.is_empty()).await?;
    let users: Vec<_> = snapshot
        .chat
        .messages
        .iter()
        .filter(|m| m.role == ChatMessageRole::User)
        .collect();
    assert_eq!(users.len(), 1);
    assert!(matches!(&users[0].parts[..], [ChatPart::Text { text }] if text == expected));
    Ok(())
}

#[tokio::test]
async fn a_minute_of_continuous_speech_is_partitioned_only_after_the_endpoint() -> TestResult {
    call(true, async |runtime, call| {
        let mut pcm = call.speak(3_150).await?;
        assert!(call.effects.try_recv().is_err());
        assert!(call.speech.take_requests().is_empty());
        assert!(!call.microphone.prepare_playback());
        call.nothing_sent().await?;
        call.pause(&mut pcm).await?;
        call.speech.push(Ok(status_payload()));
        for phrase in ["明天上午", "改到下午三点", "三点，meeting 42"] {
            call.speech.push(Ok(json!({"text":phrase})));
        }
        assert!(call.transcribe(5).await?);
        let requests = call.speech.take_requests();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[0].0, "status");
        let mut captured = Vec::new();
        for (action, payload) in &requests[1..] {
            assert_eq!(action, RECOGNIZE_PART);
            assert_eq!(payload["revision"], 3);
            let bytes = STANDARD.decode(payload["wave_base64"].as_str().ok_or("missing WAV")?)?;
            assert!(wave::check_capture(&bytes).is_ok());
            captured.extend_from_slice(&bytes[wave::HEADER_BYTES..]);
        }
        assert_eq!(captured.len(), pcm.len());
        assert!(captured == pcm, "a cut changed one or more samples");
        one_message(runtime, "明天上午改到下午三点三点，meeting 42").await?;
        assert!(call.effects.try_recv().is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn continuation_before_enqueue_joins_the_first_transcript_in_either_order() -> TestResult {
    for complete_before_response in [true, false] {
        call(true, async |runtime, call| {
            let mut pcm = call.speak(30).await?;
            call.pause(&mut pcm).await?;
            let operation = call.recognition().await?;
            let (arrived, release) = call.speech.hold(Ok(json!({"text":"先看项目"})));
            let session = call.session.clone();
            let microphone = call.microphone.clone();
            let message = LocalMessageId::new(1)?;
            let first = tokio::spawn(async move {
                session
                    .transcribe_utterance("speech".into(), operation, message, microphone)
                    .await
            });
            arrived.await?;
            let mut more = call.speak(35).await?;
            call.speech.push(Ok(json!({"text":"只看今天的"})));
            if complete_before_response {
                call.pause(&mut more).await?;
                assert!(call.effects.try_recv().is_err());
            }
            call.nothing_sent().await?;
            release.send(()).map_err(|()| "worker cancelled")?;
            assert!(first.await??);
            if !complete_before_response {
                call.nothing_sent().await?;
                call.pause(&mut more).await?;
                assert!(call.transcribe(2).await?);
            }
            one_message(runtime, "先看项目\n只看今天的").await?;
            assert_eq!(call.speech.take_requests().len(), 2);
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn refused_part_or_legacy_service_never_sends_a_fragment_and_the_next_turn_works()
-> TestResult {
    for supports_parts in [true, false] {
        call(supports_parts, async |runtime, call| {
            let mut pcm = call.speak(1_510).await?;
            call.pause(&mut pcm).await?;
            if supports_parts {
                call.speech.push(Ok(status_payload()));
                call.speech.push(Ok(json!({"text":"不要单独发送"})));
                call.speech.push(Err(kernel::KernelError::InvalidArgument(
                    "revision changed".into(),
                )));
            }
            assert!(!call.transcribe(1).await?);
            call.nothing_sent().await?;
            let voice = call.session.voice_snapshot().await?;
            assert!(
                matches!(voice.capture, VoiceCaptureState::Listening {operation_id, ..}
                if operation_id == call.recorder)
            );
            assert_eq!(voice.recognition, SpeechRecognitionState::Idle);
            assert_eq!(
                call.speech.take_requests().len(),
                if supports_parts { 3 } else { 0 }
            );
            let mut next = call.speak(30).await?;
            call.pause(&mut next).await?;
            call.speech.push(Ok(json!({"text":"重新说"})));
            assert!(call.transcribe(2).await?);
            one_message(runtime, "重新说").await?;
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn hanging_up_during_part_one_prevents_part_two_even_before_the_interrupt_arrives()
-> TestResult {
    for interrupt in [true, false] {
        call(true, async |_, call| {
            let mut pcm = call.speak(1_530).await?;
            call.pause(&mut pcm).await?;
            call.speech.push(Ok(status_payload()));
            let (arrived, release) = call.speech.hold(Ok(json!({"text":"迟到"})));
            let operation = call.recognition().await?;
            let session = call.session.clone();
            let microphone = call.microphone.clone();
            let message = LocalMessageId::new(1)?;
            let task = tokio::spawn(async move {
                session
                    .transcribe_utterance("speech".into(), operation, message, microphone)
                    .await
            });
            arrived.await?;
            call.microphone.discard();
            if interrupt {
                call.session.voice(VoiceAction::Interrupt).await?;
            }
            let _ = release.send(());
            assert_eq!(task.await?, Err(RoamieError::StaleOperation.into()));
            call.nothing_sent().await?;
            assert_eq!(call.speech.take_requests().len(), 2);
            assert!(call.microphone.accept_frame(&SILENCE, true).is_err());
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn failing_the_first_request_discards_both_pending_and_still_spoken_corrections() -> TestResult
{
    for already_ended in [true, false] {
        call(true, async |runtime, call| {
            let mut pcm = call.speak(30).await?;
            call.pause(&mut pcm).await?;
            let operation = call.recognition().await?;
            let (arrived, release) = call.speech.hold(Err(kernel::KernelError::InvalidArgument(
                "recognition unavailable".into(),
            )));
            let session = call.session.clone();
            let microphone = call.microphone.clone();
            let message = LocalMessageId::new(1)?;
            let request = tokio::spawn(async move {
                session
                    .transcribe_utterance("speech".into(), operation, message, microphone)
                    .await
            });
            arrived.await?;
            let mut continuation = call.speak(35).await?;
            if already_ended {
                call.pause(&mut continuation).await?;
            }
            assert_eq!(
                call.session
                    .submit_transcript(operation, message, "incomplete".into())
                    .await,
                Err(RoamieError::InvalidTransition.into())
            );
            release.send(()).map_err(|()| "worker cancelled")?;
            assert!(!request.await??);
            if !already_ended {
                call.pause(&mut continuation).await?;
                assert!(!call.transcribe(2).await?);
            }
            assert_eq!(call.speech.take_requests().len(), 1);
            call.nothing_sent().await?;
            let mut fresh = call.speak(30).await?;
            call.pause(&mut fresh).await?;
            call.speech.push(Ok(json!({"text":"重新说完整的一句"})));
            assert!(call.transcribe(3).await?);
            one_message(runtime, "重新说完整的一句").await?;
            Ok(())
        })
        .await?;
    }
    Ok(())
}
