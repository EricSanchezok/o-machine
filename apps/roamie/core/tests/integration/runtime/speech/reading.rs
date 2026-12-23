// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Verify operation fencing across `prepare_reading` and `SpeechReading::next_wave`.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use gateway::{GatewayServer, ServerConfig};
use kernel::gateway::{ControlContext, ControlNamespace};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        identifiers::{ChannelEventId, LocalMessageId, VoiceOperationId},
        lifecycle::ApplicationState,
        machine::{MachineProfile, SessionId},
        voice::{SpeechAvailability, VoiceEffect, VoiceInputFormat, VoiceInteractionMode},
    },
    runtime::{AudioRequest, HostState, RoamieRuntime, RuntimeConfig, RuntimeError, VoiceAction},
    storage::{CredentialKind, LocalStore, Pairing, SecretBytes},
};
use proto::{
    ControlActionSpec, ControlServiceSpec, InterfaceContract, PlaneAccess, TokenPolicy, Value,
    control::{EventAppendRequest, EventAppendRole},
    event::Part,
};
use sdk::CreatePairingRequest;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use super::super::{enroll, host, operator, wait_until};
use crate::{
    bots_and_voice::OrdinaryReply,
    harness::{DeviceVault, Loopback, TestResult},
    local_storage::layout,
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

fn speech_spec(namespace: &str, progressive: bool) -> ControlServiceSpec {
    let mut actions = vec![
        ControlActionSpec::new("status", "status"),
        ControlActionSpec::new("recognize", "recognize"),
        ControlActionSpec::new("synthesize", "synthesize"),
        ControlActionSpec::new("preview", "preview"),
    ];
    if progressive {
        actions.push(ControlActionSpec::new("synthesize_next", "synthesize_next"));
    }
    let mut spec = ControlServiceSpec::new(namespace).with_actions(actions);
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

fn voice_host(allow_background_playback: bool) -> HostState {
    let mut state = host();
    state.device.voice.microphone_permitted = true;
    state.device.voice.allow_background_playback = allow_background_playback;
    state.device.voice.recognition = SpeechAvailability::OnlineOnly;
    state.device.voice.playback = SpeechAvailability::OnlineOnly;
    state
}

async fn start_manual_playback(
    session: &o_machine_roamie_core::runtime::SessionHandle,
    event_id: ChannelEventId,
    effects: &mut mpsc::UnboundedReceiver<AudioRequest>,
) -> TestResult<VoiceOperationId> {
    session.voice(VoiceAction::Play(event_id)).await?;
    let request = effects.recv().await.ok_or("missing PlayReply")?;
    let VoiceEffect::PlayReply { operation_id, .. } = request.effect else {
        return Err("expected PlayReply".into());
    };
    Ok(operation_id)
}

async fn start_hands_free_reply(
    session: &o_machine_roamie_core::runtime::SessionHandle,
    effects: &mut mpsc::UnboundedReceiver<AudioRequest>,
) -> TestResult<VoiceOperationId> {
    session
        .voice(VoiceAction::Start {
            mode: VoiceInteractionMode::HandsFree,
            format: VoiceInputFormat::Dictation,
        })
        .await?;
    let VoiceEffect::StartCapture {
        operation_id: capture_op,
        ..
    } = effects.recv().await.ok_or("missing capture")?.effect
    else {
        return Err("expected StartCapture".into());
    };
    session
        .voice(VoiceAction::SpeechDetected(capture_op))
        .await?;
    session.voice(VoiceAction::SpeechEnded(capture_op)).await?;
    let _ = effects.recv().await;
    session
        .submit_transcript(capture_op, LocalMessageId::new(77)?, "hello".into())
        .await?;
    let VoiceEffect::PlayReply { operation_id, .. } =
        effects.recv().await.ok_or("missing reply playback")?.effect
    else {
        return Err("expected PlayReply".into());
    };
    Ok(operation_id)
}

async fn open_loopback_full(
    root: &std::path::Path,
    id: &SessionId,
    endpoints: Vec<String>,
) -> TestResult<(
    RoamieRuntime,
    Pairing,
    mpsc::UnboundedReceiver<AudioRequest>,
)> {
    let dirs = layout(root)?;
    let vault = Arc::new(DeviceVault::default());
    let mut store = LocalStore::open(&dirs)?;
    let pairing = store.register_pairing(MachineProfile {
        channel: id.channel.clone(),
        display_name: "Personal".to_owned(),
        planes: PlaneAccess {
            data: true,
            control: true,
            extension: false,
        },
    })?;
    store.set_credential(
        &pairing,
        CredentialKind::BearerToken,
        Some(&SecretBytes::new(b"roamie-loopback-full".to_vec())?),
        vault.as_ref(),
    )?;
    let (audio_tx, effects) = mpsc::unbounded_channel();
    let runtime = RoamieRuntime::open(
        dirs,
        vault,
        voice_host(true),
        RuntimeConfig::default(),
        move |request| {
            let _ = audio_tx.send(request);
        },
    )
    .await?;
    runtime.set_endpoints(&pairing, endpoints).await?;
    Ok((runtime, pairing, effects))
}

#[tokio::test]
async fn prepare_reading_rechecks_playback_and_refreshes_hands_free_after_network() -> TestResult {
    let Loopback {
        listener,
        kernel,
        client,
        session: id,
        ..
    } = Loopback::new(Some(Arc::new(OrdinaryReply))).await?;
    let speech = Arc::new(ScriptedSpeech::default());
    kernel
        .gateway()
        .register_control_service(speech_spec("speech", false), speech.clone())?;
    kernel.gateway().set_memory_token(
        "roamie-loopback-full",
        TokenPolicy::full(id.channel.source_id.clone()),
    )?;
    let admin = operator(&client, &id)?;
    let gateway = GatewayServer::new(kernel.clone(), ServerConfig::default());

    let scenario = async {
        let root = tempfile::tempdir()?;
        let (runtime, pairing, mut effects) =
            open_loopback_full(root.path(), &id, client.endpoints()).await?;
        let receipt = admin
            .timeline()
            .append(&EventAppendRequest {
                timeline: format!("channel:{}", pairing.channel().source_id),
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
        let event_id = ChannelEventId::new(receipt.event_id)?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |s| !s.chat.messages.is_empty()).await?;

        // 1. Interrupting playback while prepare_reading is in flight must reject with StaleOperation.
        let op = start_manual_playback(&session, event_id, &mut effects).await?;
        let (arrived, release) = speech.hold(Ok(status_payload()));
        let prepare_session = session.clone();
        let prepare_task =
            tokio::spawn(async move { prepare_session.prepare_reading("speech".into(), op).await });
        arrived.await?;
        session.voice(VoiceAction::Interrupt).await?;
        let _ = effects.recv().await;
        let _ = release.send(());
        assert_eq!(
            prepare_task.await?.err(),
            Some(RoamieError::StaleOperation.into())
        );

        // 2. Inactive transition with allow_background_playback detaches hands-free mid-prepare_reading.
        let reply_op = start_hands_free_reply(&session, &mut effects).await?;
        let (arrived, release) = speech.hold(Ok(status_payload()));
        let prepare_session = session.clone();
        let prepare_task = tokio::spawn(async move {
            prepare_session
                .prepare_reading("speech".into(), reply_op)
                .await
        });
        arrived.await?;
        let mut inactive = voice_host(true);
        inactive.application = ApplicationState::Inactive;
        runtime.update_host(inactive).await?;
        let _ = release.send(());
        let reading = prepare_task.await??;
        assert!(!reading.hands_free);

        runtime.shutdown().await?;
        Ok(())
    };

    tokio::select! {
        result = Box::pin(kernel.run()) => { result?; Err("foreground stopped".into()) }
        result = gateway.serve_listener(listener) => { result?; Err("gateway stopped".into()) }
        result = tokio::time::timeout(Duration::from_secs(10), scenario) => result?,
    }
}

#[tokio::test]
async fn speech_reading_retires_on_error_or_abort_and_rechecks_playback_after_completion()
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
        .register_control_service(speech_spec("speech", true), speech.clone())?;
    let admin = operator(&client, &id)?;
    let gateway = GatewayServer::new(kernel.clone(), ServerConfig::default());

    let scenario = async {
        let root = tempfile::tempdir()?;
        let (audio_tx, mut effects) = mpsc::unbounded_channel();
        let runtime = RoamieRuntime::open(
            layout(root.path())?,
            Arc::new(DeviceVault::default()),
            voice_host(false),
            RuntimeConfig::default(),
            move |request| {
                let _ = audio_tx.send(request);
            },
        )
        .await?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        let receipt = admin
            .timeline()
            .append(&EventAppendRequest {
                timeline: format!("channel:{}", pairing.channel().source_id),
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
        let event_id = ChannelEventId::new(receipt.event_id)?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |s| !s.chat.messages.is_empty()).await?;

        // 1. Completed reading still re-verifies playback ownership on subsequent pulls.
        let op = start_manual_playback(&session, event_id, &mut effects).await?;
        speech.push(Ok(block_payload(true)));
        speech.push(Ok(block_payload(false)));
        let mut reading = session.prepare_reading("speech".into(), op).await?;
        assert!(reading.next_wave().await?.is_some());
        assert!(reading.next_wave().await?.is_some());
        assert!(reading.next_wave().await?.is_none());
        session.voice(VoiceAction::Interrupt).await?;
        let _ = effects.recv().await;
        assert_eq!(
            reading.next_wave().await,
            Err(RoamieError::StaleOperation.into())
        );

        // 2. A failed pull retires the reading; a subsequent pull never masquerades as Ok(None).
        let op = start_manual_playback(&session, event_id, &mut effects).await?;
        speech.push(Ok(block_payload(true)));
        speech.push(Err(kernel::KernelError::InvalidArgument(
            "provider failed".into(),
        )));
        let mut reading = session.prepare_reading("speech".into(), op).await?;
        assert!(reading.next_wave().await?.is_some());
        assert_eq!(reading.next_wave().await, Err(RuntimeError::Refused));
        assert_eq!(
            reading.next_wave().await,
            Err(RoamieError::OperationCancelled.into())
        );
        session.voice(VoiceAction::Interrupt).await?;
        let _ = effects.recv().await;

        // 3. Dropping an in-flight pull retires the reading; a subsequent pull never returns Ok(None).
        let op = start_manual_playback(&session, event_id, &mut effects).await?;
        speech.push(Ok(block_payload(true)));
        let (arrived, release) = speech.hold(Ok(block_payload(false)));
        let mut reading = session.prepare_reading("speech".into(), op).await?;
        assert!(reading.next_wave().await?.is_some());
        {
            let mut in_flight = Box::pin(reading.next_wave());
            tokio::select! {
                _ = &mut in_flight => return Err("held pull finished early".into()),
                result = arrived => result?,
            }
        }
        let _ = release.send(());
        assert_eq!(
            reading.next_wave().await,
            Err(RoamieError::OperationCancelled.into())
        );

        runtime.shutdown().await?;
        Ok(())
    };

    tokio::select! {
        result = gateway.serve_listener(listener) => { result?; Err("gateway stopped".into()) }
        result = tokio::time::timeout(Duration::from_secs(10), scenario) => result?,
    }
}
