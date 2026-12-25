// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Verify FFI `SpeechReading` cancellation, error retirement, and playback ownership.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use gateway::{GatewayServer, ServerConfig};
use kernel::gateway::{ControlContext, ControlNamespace};
use o_machine_roamie_ffi::{
    FailureCode,
    capture::{CaptureMode, SpeechSignal},
    types::{
        NetworkState, UtteranceOutcome, VoiceAction, VoiceCaptureState, VoiceEffect,
        VoiceInputFormat, VoiceInteractionMode,
    },
};
use proto::{
    ControlActionSpec, ControlServiceSpec, InterfaceContract, Value,
    control::{EventAppendRequest, EventAppendRole},
    event::Part,
};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use super::{
    harness::{Loopback, TestResult},
    host::{Device, assert_failure, connected, enroll, operator, pending_read},
};

const SAMPLE_WAVE_B64: &str = "UklGRiYAAABXQVZFZm10IBAAAAABAAEAwF0AAIC7AAACABAAZGF0YQIAAAAQAA==";

struct ScriptedResponse {
    result: kernel::Result<Value>,
    barrier: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
}

#[derive(Default)]
struct ScriptedSpeech {
    replies: Mutex<VecDeque<ScriptedResponse>>,
}

impl ScriptedSpeech {
    fn push(&self, result: kernel::Result<Value>) {
        self.replies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(ScriptedResponse {
                result,
                barrier: None,
            });
    }

    fn hold(&self, result: kernel::Result<Value>) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (arrived_tx, arrived_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        self.replies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(ScriptedResponse {
                result,
                barrier: Some((arrived_tx, release_rx)),
            });
        (arrived_rx, release_tx)
    }
}

#[async_trait]
impl ControlNamespace for ScriptedSpeech {
    async fn handle(
        &self,
        _action: &str,
        _payload: Value,
        _ctx: ControlContext,
    ) -> kernel::Result<Value> {
        let next = self
            .replies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
            .ok_or_else(|| kernel::KernelError::InvalidArgument("unexpected speech call".into()))?;
        if let Some((arrived, release)) = next.barrier {
            let _ = arrived.send(());
            let _ = release.await;
        }
        next.result
    }
}

fn speech_spec() -> ControlServiceSpec {
    let mut spec = ControlServiceSpec::new("speech").with_actions(vec![
        ControlActionSpec::new("status", "status"),
        ControlActionSpec::new("recognize", "recognize"),
        ControlActionSpec::new("recognize_part", "recognize_part"),
        ControlActionSpec::new("synthesize", "synthesize"),
        ControlActionSpec::new("preview", "preview"),
        ControlActionSpec::new("synthesize_next", "synthesize_next"),
    ]);
    spec.interface = InterfaceContract::parse("speech@1.1").ok();
    spec
}

fn status_payload() -> Value {
    json!({
        "configured": true,
        "revision": 3,
        "voice": "Cherry",
        "voices": ["Cherry"],
        "provider": "mock",
        "recognition_model": "asr",
        "synthesis_model": "tts",
        "recognition_provider": "mock",
        "synthesis_provider": "mock",
        "recognition_state": "configured",
        "synthesis_state": "configured",
        "synthesis_speed": 1.0,
        "voice_labels": {}
    })
}

fn block_payload(more: bool) -> Value {
    json!({
        "wave_base64": SAMPLE_WAVE_B64,
        "revision": 3,
        "voice": "Cherry",
        "more": more
    })
}

async fn start_playback(
    session: &o_machine_roamie_ffi::SessionHandle,
    event_id: &str,
    audio: &mut mpsc::UnboundedReceiver<o_machine_roamie_ffi::types::AudioRequest>,
) -> TestResult<String> {
    session
        .voice(VoiceAction::Play {
            event_id: event_id.to_owned(),
        })
        .await?;
    let request = audio.recv().await.ok_or("missing PlayReply")?;
    let VoiceEffect::PlayReply { operation_id, .. } = request.effect else {
        return Err("expected PlayReply".into());
    };
    Ok(operation_id)
}

#[tokio::test]
async fn speech_reading_cancel_error_abort_and_stale_playback_never_return_eof() -> TestResult {
    let Loopback {
        listener,
        kernel,
        client,
        session: id,
        ..
    } = Loopback::new(None).await?;
    let speech = Arc::new(ScriptedSpeech::default());
    kernel
        .gateway()
        .register_control_service(speech_spec(), speech.clone())?;
    let admin = operator(&client, &id)?;
    let gateway = GatewayServer::new(kernel.clone(), ServerConfig::default());

    let scenario = async {
        let device = Device::new()?;
        let (runtime, mut audio) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let receipt = admin
            .timeline()
            .append(&EventAppendRequest {
                timeline: format!("channel:{}", pairing.profile().channel.source_id),
                role: EventAppendRole::Assistant,
                parts: vec![Part::text("Hello there.")],
                source_id: None,
                source_kind: None,
                interrupted: false,
                idempotency_key: None,
                reply_to: None,
                meta: serde_json::Map::new(),
            })
            .await?;
        let event_id = receipt.event_id.to_string();
        let session = connected(&runtime, pairing).await?;

        // 1. Explicit cancel wakes an in-flight pull and permanently retires the handle.
        let op = start_playback(&session, &event_id, &mut audio).await?;
        let (arrived, release) = speech.hold(Ok(block_payload(false)));
        let reading = session.prepare_reading("speech".into(), op).await?;
        assert!(!reading.hands_free());
        let in_flight = pending_read(|| reading.clone().next_wave()).await;
        arrived.await?;
        reading.cancel();
        assert_failure(in_flight.await, FailureCode::OperationCancelled);
        assert_failure(
            reading.clone().next_wave().await,
            FailureCode::OperationCancelled,
        );
        let _ = release.send(());
        session.voice(VoiceAction::Interrupt).await?;
        let _ = audio.recv().await;

        // 2. A failing pull returns its real FailureCode and retires the cursor.
        let op = start_playback(&session, &event_id, &mut audio).await?;
        speech.push(Ok(block_payload(true)));
        speech.push(Err(kernel::KernelError::InvalidArgument(
            "provider failed".into(),
        )));
        let reading = session.prepare_reading("speech".into(), op).await?;
        assert!(reading.clone().next_wave().await?.is_some());
        assert_failure(reading.clone().next_wave().await, FailureCode::Refused);
        assert_failure(
            reading.clone().next_wave().await,
            FailureCode::OperationCancelled,
        );
        session.voice(VoiceAction::Interrupt).await?;
        let _ = audio.recv().await;

        // 3. Dropping an in-flight pull future (host task cancellation) retires the reading.
        let op = start_playback(&session, &event_id, &mut audio).await?;
        speech.push(Ok(block_payload(true)));
        let (arrived, release) = speech.hold(Ok(block_payload(false)));
        let reading = session.prepare_reading("speech".into(), op).await?;
        assert!(reading.clone().next_wave().await?.is_some());
        {
            let mut in_flight = Box::pin(reading.clone().next_wave());
            tokio::select! {
                _ = &mut in_flight => return Err("held pull finished early".into()),
                result = arrived => result?,
            }
        }
        let _ = release.send(());
        assert_failure(
            reading.clone().next_wave().await,
            FailureCode::OperationCancelled,
        );
        session.voice(VoiceAction::Interrupt).await?;
        let _ = audio.recv().await;

        // 4. After normal completion, interrupting playback causes next_wave to return StaleOperation.
        let op = start_playback(&session, &event_id, &mut audio).await?;
        speech.push(Ok(block_payload(false)));
        let reading = session.prepare_reading("speech".into(), op).await?;
        assert!(reading.clone().next_wave().await?.is_some());
        assert!(reading.clone().next_wave().await?.is_none());
        session.voice(VoiceAction::Interrupt).await?;
        let _ = audio.recv().await;
        assert_failure(
            reading.clone().next_wave().await,
            FailureCode::StaleOperation,
        );

        runtime.shutdown().await?;
        Ok(())
    };

    tokio::select! {
        result = gateway.serve_listener(listener) => { result?; Err("gateway stopped".into()) }
        result = tokio::time::timeout(Duration::from_secs(10), scenario) => result?,
    }
}

async fn speak_hands_free_utterance(
    session: &o_machine_roamie_ffi::SessionHandle,
    capture: &o_machine_roamie_ffi::capture::SpeechCapture,
    capture_id: &str,
    audio: &mut mpsc::UnboundedReceiver<o_machine_roamie_ffi::types::AudioRequest>,
) -> TestResult<String> {
    const NI_HAO: &[u8] = include_bytes!("../../../core/tests/fixtures/nihao.wav");
    let word = &NI_HAO[44..];
    let silence = [0_u8; 640];
    for frame in word
        .as_chunks::<640>()
        .0
        .iter()
        .chain(std::iter::repeat_n(&silence, 120))
    {
        match capture.accept_frame(frame.to_vec(), true)?.signal {
            SpeechSignal::Start => {
                session
                    .voice(VoiceAction::SpeechDetected {
                        operation_id: capture_id.to_owned(),
                    })
                    .await?;
            }
            SpeechSignal::End => {
                session
                    .voice(VoiceAction::SpeechEnded {
                        operation_id: capture_id.to_owned(),
                    })
                    .await?;
                break;
            }
            SpeechSignal::None => {}
            SpeechSignal::LimitReached => return Err("unexpected limit".into()),
        }
    }
    let VoiceEffect::TranscribeUtterance {
        operation_id,
        capture_id: seen_capture,
    } = audio
        .recv()
        .await
        .ok_or("missing TranscribeUtterance")?
        .effect
    else {
        return Err("expected TranscribeUtterance".into());
    };
    assert_eq!(seen_capture, capture_id);
    Ok(operation_id)
}

async fn wait_for_user_event_id(
    runtime: &o_machine_roamie_ffi::RoamieRuntimeHandle,
    session: &o_machine_roamie_ffi::SessionHandle,
    local_id: &str,
) -> TestResult<u64> {
    let subscription = runtime.subscribe();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            subscription.latest().await?;
            let snap = session.snapshot().await?;
            if let Some(msg) = snap
                .chat
                .messages
                .iter()
                .find(|m| m.local_message_id.as_deref() == Some(local_id))
                && let Ok(event_id) = msg.event_id.parse::<u64>()
            {
                return Ok::<_, Box<dyn std::error::Error>>(event_id);
            }
            subscription.changed().await?;
        }
    })
    .await
    .map_err(|_| "user message did not sync")?
}

async fn append_reply_and_verify_playback_recovery(
    admin: &sdk::OMachineClient,
    session: &o_machine_roamie_ffi::SessionHandle,
    audio: &mut mpsc::UnboundedReceiver<o_machine_roamie_ffi::types::AudioRequest>,
    source_id: &str,
    user_event_id: u64,
) -> TestResult {
    let _ = admin
        .timeline()
        .append(&EventAppendRequest {
            timeline: format!("channel:{source_id}"),
            role: EventAppendRole::Assistant,
            parts: vec![Part::text("Reply text.")],
            source_id: None,
            source_kind: None,
            interrupted: false,
            idempotency_key: None,
            reply_to: Some(user_event_id),
            meta: serde_json::Map::new(),
        })
        .await?;
    let VoiceEffect::PlayReply {
        operation_id: play_op,
        ..
    } = audio.recv().await.ok_or("missing PlayReply")?.effect
    else {
        return Err("expected PlayReply".into());
    };
    assert!(
        !session
            .recover_failed_playback(play_op.clone(), FailureCode::AuthenticationExpired)
            .await?
    );
    assert!(
        !session
            .recover_failed_playback(play_op.clone(), FailureCode::EmptyMessage)
            .await?
    );
    assert!(
        session
            .recover_failed_playback(play_op.clone(), FailureCode::TimedOut)
            .await?
    );
    assert_failure(
        session
            .recover_failed_playback(play_op, FailureCode::TimedOut)
            .await,
        FailureCode::StaleOperation,
    );
    Ok(())
}

#[tokio::test]
async fn hands_free_ffi_binds_capture_classifies_playback_recovery_and_reports_outcomes()
-> TestResult {
    let Loopback {
        listener,
        kernel,
        client,
        session: id,
        ..
    } = Loopback::new(None).await?;
    let speech = Arc::new(ScriptedSpeech::default());
    kernel
        .gateway()
        .register_control_service(speech_spec(), speech.clone())?;
    let admin = operator(&client, &id)?;
    let gateway = GatewayServer::new(kernel.clone(), ServerConfig::default());

    let scenario = async {
        let device = Device::new()?;
        let (runtime, mut audio) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let session = connected(&runtime, pairing.clone()).await?;

        session
            .voice(VoiceAction::Start {
                mode: VoiceInteractionMode::HandsFree,
                format: VoiceInputFormat::Dictation,
            })
            .await?;
        let VoiceEffect::StartCapture {
            operation_id: capture_id,
            ..
        } = audio.recv().await.ok_or("missing StartCapture")?.effect
        else {
            return Err("expected StartCapture".into());
        };
        let capture = session
            .open_capture(capture_id.clone(), CaptureMode::HandsFree)
            .await?;

        let op_fail =
            speak_hands_free_utterance(&session, &capture, &capture_id, &mut audio).await?;
        speech.push(Ok(status_payload()));
        speech.push(Err(kernel::KernelError::InvalidArgument(
            "provider failed".into(),
        )));
        assert_eq!(
            session
                .transcribe_utterance("speech".into(), op_fail, "1".into())
                .await?,
            UtteranceOutcome::Skipped
        );
        assert!(matches!(
            session.voice_snapshot().await?.capture,
            VoiceCaptureState::Listening { ref operation_id, .. } if operation_id == &capture_id
        ));

        let op_ok = speak_hands_free_utterance(&session, &capture, &capture_id, &mut audio).await?;
        speech.push(Ok(status_payload()));
        speech.push(Ok(json!({"text": "hello from ffi"})));
        assert_eq!(
            session
                .transcribe_utterance("speech".into(), op_ok, "2".into())
                .await?,
            UtteranceOutcome::Enqueued
        );

        let user_event_id = wait_for_user_event_id(&runtime, &session, "2").await?;
        append_reply_and_verify_playback_recovery(
            &admin,
            &session,
            &mut audio,
            &pairing.profile().channel.source_id,
            user_event_id,
        )
        .await?;

        capture.discard();
        session.voice(VoiceAction::Interrupt).await?;
        runtime.shutdown().await?;
        Ok(())
    };

    tokio::select! {
        result = gateway.serve_listener(listener) => { result?; Err("gateway stopped".into()) }
        result = tokio::time::timeout(Duration::from_secs(15), scenario) => result?,
    }
}
