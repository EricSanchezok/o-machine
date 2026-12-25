// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Replay actual recorder frames through the runtime, gateway and delivery queue.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use axum::{Json, Router, routing::post};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gateway::{GatewayServer, ServerConfig};
use kernel::gateway::{ControlContext, ControlNamespace};
use o_machine_roamie_core::{
    RoamieError,
    capture::{CaptureMode, FRAME_BYTES, HANDS_FREE_LIMIT_MS, MicrophoneInput, SpeechSignal},
    contract::{
        chat::{ChatMessageRole, ChatPart},
        identifiers::{LocalMessageId, VoiceOperationId},
        voice::{
            SpeechRecognitionState, VoiceCaptureState, VoiceEffect, VoiceInputFormat,
            VoiceInteractionMode,
        },
    },
    runtime::{AudioRequest, RoamieRuntime, SessionHandle, UtteranceOutcome, VoiceAction},
};
use om_ext_speech::{RECOGNIZE_PART, SpeechService, wave};
use proto::{
    ControlActionSpec, ExtensionConfigSnapshot, SourceId, TokenPolicy, Value, actor::Actor,
    event::Source,
};
use serde_json::json;
use tokio::{net::TcpListener, sync::mpsc};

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
        let microphone = session
            .open_capture(recorder, CaptureMode::HandsFree)
            .await?;
        let mut call = Call {
            session,
            microphone,
            recorder,
            speech,
            effects,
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

    async fn transcribe(&mut self, id: u128) -> TestResult<UtteranceOutcome> {
        let operation = self.recognition().await?;
        Ok(self
            .session
            .transcribe_utterance("speech".into(), operation, LocalMessageId::new(id)?)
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
        assert_eq!(call.transcribe(5).await?, UtteranceOutcome::Enqueued);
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
async fn join_spacing_preserves_western_punctuation_and_unicode_letters() -> TestResult {
    call(true, async |runtime, call| {
        let mut pcm = call.speak(3_150).await?;
        call.pause(&mut pcm).await?;
        call.speech.push(Ok(status_payload()));
        for phrase in ["Hello,", "café", "latte."] {
            call.speech.push(Ok(json!({"text": phrase})));
        }
        assert_eq!(call.transcribe(10).await?, UtteranceOutcome::Enqueued);
        one_message(runtime, "Hello, café latte.").await?;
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
            call.speech.push(Ok(status_payload()));
            let (arrived, release) = call.speech.hold(Ok(json!({"text":"先看项目"})));
            let session = call.session.clone();
            let message = LocalMessageId::new(1)?;
            let first = tokio::spawn(async move {
                session
                    .transcribe_utterance("speech".into(), operation, message)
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
            let first_outcome = first.await??;
            if complete_before_response {
                assert_eq!(first_outcome, UtteranceOutcome::Enqueued);
            } else {
                assert_eq!(first_outcome, UtteranceOutcome::AwaitingContinuation);
                call.nothing_sent().await?;
                call.pause(&mut more).await?;
                assert_eq!(call.transcribe(2).await?, UtteranceOutcome::Enqueued);
            }
            one_message(runtime, "先看项目\n只看今天的").await?;
            let requests = call.speech.take_requests();
            // Status is fetched ONCE for the entire multi-utterance group and
            // both utterances pin the exact same revision via recognize_part.
            assert_eq!(requests.len(), 3);
            assert_eq!(requests[0].0, "status");
            assert_eq!(requests[1].0, RECOGNIZE_PART);
            assert_eq!(requests[1].1["revision"], 3);
            assert_eq!(requests[2].0, RECOGNIZE_PART);
            assert_eq!(requests[2].1["revision"], 3);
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
            assert_eq!(call.transcribe(1).await?, UtteranceOutcome::Skipped);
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
            if supports_parts {
                call.speech.push(Ok(status_payload()));
            }
            call.speech.push(Ok(json!({"text":"重新说"})));
            assert_eq!(call.transcribe(2).await?, UtteranceOutcome::Enqueued);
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
            let message = LocalMessageId::new(1)?;
            let task = tokio::spawn(async move {
                session
                    .transcribe_utterance("speech".into(), operation, message)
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
async fn failing_group_discards_continuations_without_cascading_onto_fresh_utterances() -> TestResult
{
    for with_fresh_utterance in [false, true] {
        call(true, async |runtime, call| {
            let mut pcm = call.speak(30).await?;
            call.pause(&mut pcm).await?;
            let operation = call.recognition().await?;
            call.speech.push(Ok(status_payload()));
            let (arrived, release) = call.speech.hold(Err(kernel::KernelError::InvalidArgument(
                "recognition unavailable".into(),
            )));
            let session = call.session.clone();
            let message = LocalMessageId::new(1)?;
            let request = tokio::spawn(async move {
                session
                    .transcribe_utterance("speech".into(), operation, message)
                    .await
            });
            arrived.await?;
            let mut continuation = call.speak(35).await?;
            assert_eq!(
                call.session
                    .submit_transcript(operation, message, "incomplete".into())
                    .await,
                Err(RoamieError::InvalidTransition.into())
            );
            release.send(()).map_err(|()| "worker cancelled")?;
            assert_eq!(request.await??, UtteranceOutcome::Skipped);

            // Continuation U2 finishes after U1 failed.
            call.pause(&mut continuation).await?;
            let op2 = call.recognition().await?;
            if with_fresh_utterance {
                // Fresh unrelated U3 completes BEFORE op2 runs!
                // op2 must drop U2 silently and transcribe U3 intact (no cascade, no second notice).
                let mut fresh = call.speak(30).await?;
                call.pause(&mut fresh).await?;
                call.speech.push(Ok(status_payload()));
                call.speech.push(Ok(json!({"text":"重新说完整的一句"})));
                assert_eq!(
                    call.session
                        .transcribe_utterance("speech".into(), op2, LocalMessageId::new(2)?)
                        .await?,
                    UtteranceOutcome::Enqueued
                );
                one_message(runtime, "重新说完整的一句").await?;
            } else {
                // Without U3, op2 drops U2 as AlreadyDiscarded (NOT a second Skipped notice).
                assert_eq!(
                    call.session
                        .transcribe_utterance("speech".into(), op2, LocalMessageId::new(2)?)
                        .await?,
                    UtteranceOutcome::AlreadyDiscarded
                );
                call.nothing_sent().await?;
                let mut fresh = call.speak(30).await?;
                call.pause(&mut fresh).await?;
                call.speech.push(Ok(status_payload()));
                call.speech.push(Ok(json!({"text":"重新说完整的一句"})));
                assert_eq!(call.transcribe(3).await?, UtteranceOutcome::Enqueued);
                one_message(runtime, "重新说完整的一句").await?;
            }
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn limit_reached_during_recognition_returns_audio_too_long_not_stale() -> TestResult {
    call(true, async |_, call| {
        let mut pcm = call.speak(1_530).await?;
        call.pause(&mut pcm).await?;
        call.speech.push(Ok(status_payload()));
        let (arrived, release) = call.speech.hold(Ok(json!({"text": "part one"})));
        let operation = call.recognition().await?;
        let session = call.session.clone();
        let message = LocalMessageId::new(1)?;
        let task = tokio::spawn(async move {
            session
                .transcribe_utterance("speech".into(), operation, message)
                .await
        });
        arrived.await?;
        // Push the active utterance to the 180s hands-free safety cap while part 1 is in flight.
        let word = &SAMPLE[wave::HEADER_BYTES..][..15 * FRAME_BYTES];
        let limit_frames = (HANDS_FREE_LIMIT_MS / 20) as usize;
        let mut hit_limit = false;
        for frame in word
            .as_chunks::<FRAME_BYTES>()
            .0
            .iter()
            .cycle()
            .take(limit_frames)
        {
            if call.microphone.accept_frame(frame, true)?.signal == SpeechSignal::LimitReached {
                hit_limit = true;
                break;
            }
        }
        assert!(hit_limit);
        let _ = release.send(());
        assert_eq!(task.await?, Err(RoamieError::AudioTooLong.into()));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn oversized_merged_transcript_skips_group_and_keeps_call_open() -> TestResult {
    call(true, async |runtime, call| {
        let huge = "a".repeat(om_ext_speech::MAX_TRANSCRIPT_BYTES);
        // Accumulate 3 utterances × 3 parts × 8192 bytes (> MAX_TRANSCRIPT_BYTES * 8 = 65,536).
        // Utterance 1 (~24 KiB) -> AwaitingContinuation while U2 is active.
        let mut u1 = call.speak(3_150).await?;
        call.pause(&mut u1).await?;
        let op1 = call.recognition().await?;
        let mut u2 = call.speak(3_150).await?;
        call.speech.push(Ok(status_payload()));
        for _ in 0..3 {
            call.speech.push(Ok(json!({"text": huge})));
        }
        assert_eq!(
            call.session
                .transcribe_utterance("speech".into(), op1, LocalMessageId::new(1)?)
                .await?,
            UtteranceOutcome::AwaitingContinuation
        );

        // Utterance 2 (~49 KiB total) -> AwaitingContinuation while U3 is active.
        call.pause(&mut u2).await?;
        let op2 = call.recognition().await?;
        let mut u3 = call.speak(3_150).await?;
        for _ in 0..3 {
            call.speech.push(Ok(json!({"text": huge})));
        }
        assert_eq!(
            call.session
                .transcribe_utterance("speech".into(), op2, LocalMessageId::new(2)?)
                .await?,
            UtteranceOutcome::AwaitingContinuation
        );

        // Utterance 3 (~73 KiB total > 65,536) -> cleanly skipped without ending the call.
        call.pause(&mut u3).await?;
        let op3 = call.recognition().await?;
        for _ in 0..3 {
            call.speech.push(Ok(json!({"text": huge})));
        }
        assert_eq!(
            call.session
                .transcribe_utterance("speech".into(), op3, LocalMessageId::new(3)?)
                .await?,
            UtteranceOutcome::Skipped
        );
        call.nothing_sent().await?;
        let voice = call.session.voice_snapshot().await?;
        assert!(matches!(
            voice.capture,
            VoiceCaptureState::Listening { operation_id, .. } if operation_id == call.recorder
        ));
        assert_eq!(voice.recognition, SpeechRecognitionState::Idle);

        // A fresh short utterance immediately succeeds on the same open call.
        let mut u4 = call.speak(30).await?;
        call.pause(&mut u4).await?;
        call.speech.push(Ok(status_payload()));
        call.speech.push(Ok(json!({"text": "fresh turn"})));
        assert_eq!(call.transcribe(4).await?, UtteranceOutcome::Enqueued);
        one_message(runtime, "fresh turn").await?;
        Ok(())
    })
    .await
}

struct LiveSpeechAdapter {
    service: SpeechService,
    base_config: ExtensionConfigSnapshot,
    revision: Arc<AtomicU64>,
}

#[async_trait]
impl ControlNamespace for LiveSpeechAdapter {
    async fn handle(
        &self,
        action: &str,
        payload: Value,
        _ctx: ControlContext,
    ) -> kernel::Result<Value> {
        let mut config = self.base_config.clone();
        config.revision = self.revision.load(Ordering::SeqCst);
        let actor = Actor::Control {
            source_id: SourceId::new("mobile:private-label")
                .map_err(|e| kernel::KernelError::InvalidArgument(e.to_string()))?,
        };
        self.service
            .handle_control("speech", action, payload, Some(&actor), &config)
            .await
            .map_err(|err| {
                kernel::KernelError::InvalidArgument(format!("{}: {}", err.code, err.message))
            })
    }
}

async fn feed_speech(
    session: &SessionHandle,
    microphone: &MicrophoneInput,
    recorder: VoiceOperationId,
    frames: usize,
) -> TestResult {
    let word = &SAMPLE[wave::HEADER_BYTES..][..15 * FRAME_BYTES];
    for frame in word
        .as_chunks::<FRAME_BYTES>()
        .0
        .iter()
        .cycle()
        .take(frames)
    {
        if microphone.accept_frame(frame, true)?.signal == SpeechSignal::Start {
            session.voice(VoiceAction::SpeechDetected(recorder)).await?;
        }
    }
    Ok(())
}

async fn finish_speech(
    session: &SessionHandle,
    microphone: &MicrophoneInput,
    recorder: VoiceOperationId,
    effects: &mut mpsc::UnboundedReceiver<AudioRequest>,
) -> TestResult<VoiceOperationId> {
    for _ in 0..150 {
        if microphone.accept_frame(&SILENCE, true)?.signal == SpeechSignal::End {
            session.voice(VoiceAction::SpeechEnded(recorder)).await?;
            let VoiceEffect::TranscribeUtterance { operation_id, .. } =
                effects.recv().await.ok_or("missing recognition")?.effect
            else {
                return Err("expected TranscribeUtterance".into());
            };
            return Ok(operation_id);
        }
    }
    Err("no endpoint".into())
}

async fn start_live_speech_host(
    revision: Arc<AtomicU64>,
) -> TestResult<(
    proto::ControlServiceSpec,
    Arc<LiveSpeechAdapter>,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<std::io::Result<()>>,
)> {
    let provider_hits = Arc::new(AtomicUsize::new(0));
    let provider_hits_route = provider_hits.clone();
    let provider_router = Router::new().route(
        "/v1/audio/transcriptions",
        post(move || {
            let hit = provider_hits_route.fetch_add(1, Ordering::SeqCst) + 1;
            async move { Json(json!({"text": format!("segment {hit}")})) }
        }),
    );
    let provider_listener = TcpListener::bind("127.0.0.1:0").await?;
    let provider_base = format!("http://{}/v1", provider_listener.local_addr()?);
    let provider_server =
        tokio::spawn(async move { axum::serve(provider_listener, provider_router).await });

    let service = SpeechService::new(Source::new(SourceId::new("ext:speech")?, "extension"))
        .map_err(|e| e.message)?;
    let spec = service
        .registration()
        .control_services
        .into_iter()
        .next()
        .ok_or("missing speech service spec")?;
    let mut base_config = ExtensionConfigSnapshot::default();
    base_config
        .values
        .insert("recognition_provider".into(), json!("openai-compatible"));
    base_config
        .values
        .insert("recognition_model".into(), json!("whisper-test"));
    base_config
        .values
        .insert("recognition_base_url".into(), json!(provider_base));
    let adapter = Arc::new(LiveSpeechAdapter {
        service,
        base_config,
        revision,
    });
    Ok((spec, adapter, provider_hits, provider_server))
}

#[tokio::test]
async fn multi_utterance_group_pins_revision_against_real_speech_service_host() -> TestResult {
    let revision = Arc::new(AtomicU64::new(5));
    let (spec, adapter, provider_hits, provider_server) =
        start_live_speech_host(revision.clone()).await?;
    let Loopback {
        listener,
        kernel,
        client,
        session: id,
        ..
    } = Loopback::new(None).await?;
    kernel.gateway().register_control_service(spec, adapter)?;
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
            return Err("expected StartCapture".into());
        };
        let microphone = session
            .open_capture(recorder, CaptureMode::HandsFree)
            .await?;

        // Speak U1 (<= 30s) and end it, then immediately begin U2 so U1 buffers prefix & pins rev 5.
        feed_speech(&session, &microphone, recorder, 30).await?;
        let op1 = finish_speech(&session, &microphone, recorder, &mut effects).await?;
        feed_speech(&session, &microphone, recorder, 30).await?;
        assert_eq!(
            session
                .transcribe_utterance("speech".into(), op1, LocalMessageId::new(1)?)
                .await?,
            UtteranceOutcome::AwaitingContinuation
        );
        assert_eq!(provider_hits.load(Ordering::SeqCst), 1);

        // Bump SpeechService config revision to 6 BEFORE U2 finishes.
        // U2 must reuse pinned revision 5, fail before provider I/O, and skip the group.
        revision.store(6, Ordering::SeqCst);
        let op2 = finish_speech(&session, &microphone, recorder, &mut effects).await?;
        assert_eq!(
            session
                .transcribe_utterance("speech".into(), op2, LocalMessageId::new(2)?)
                .await?,
            UtteranceOutcome::Skipped
        );
        assert_eq!(provider_hits.load(Ordering::SeqCst), 1);
        assert!(session.snapshot().await?.chat.outbox.is_empty());

        // Next fresh turn pins revision 6 and succeeds.
        feed_speech(&session, &microphone, recorder, 30).await?;
        let op3 = finish_speech(&session, &microphone, recorder, &mut effects).await?;
        assert_eq!(
            session
                .transcribe_utterance("speech".into(), op3, LocalMessageId::new(3)?)
                .await?,
            UtteranceOutcome::Enqueued
        );
        assert_eq!(provider_hits.load(Ordering::SeqCst), 2);
        one_message(&runtime, "segment 2").await?;

        runtime.shutdown().await?;
        Ok(())
    };
    let result = tokio::select! {
        result = gateway.serve_listener(listener) => { result?; Err("gateway stopped".into()) }
        result = tokio::time::timeout(Duration::from_secs(30), run) => result?,
    };
    provider_server.abort();
    result
}
