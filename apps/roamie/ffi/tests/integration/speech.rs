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
    types::{NetworkState, VoiceAction, VoiceEffect},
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
        ControlActionSpec::new("synthesize", "synthesize"),
        ControlActionSpec::new("preview", "preview"),
        ControlActionSpec::new("synthesize_next", "synthesize_next"),
    ]);
    spec.interface = InterfaceContract::parse("speech@1.1").ok();
    spec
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
