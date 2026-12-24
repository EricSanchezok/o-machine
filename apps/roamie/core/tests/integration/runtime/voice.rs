// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native work is one-shot and always bound to the owner that requested it.

use super::{enroll, host, operator, wait_until};
use crate::{
    bots_and_voice::OrdinaryReply,
    harness::{DeviceVault, TestResult, run_gateway, with_gateway},
    local_storage::{layout, register},
};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        identifiers::LocalMessageId,
        lifecycle::ApplicationState,
        voice::{
            SpeechAvailability, VoiceEffect, VoiceInputFormat, VoiceInteractionMode, VoiceSnapshot,
        },
    },
    runtime::{AudioRequest, HostState, RoamieRuntime, RuntimeConfig, VoiceAction},
    storage::{CredentialKind, LocalStore, SecretBytes},
};
use sdk::CreatePairingRequest;
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;

fn voice_host() -> HostState {
    let mut host = host();
    host.device.voice.microphone_permitted = true;
    host.device.voice.recognition = SpeechAvailability::OnDevice;
    host.device.voice.playback = SpeechAvailability::OnDevice;
    host
}

async fn begin(
    session: &o_machine_roamie_core::runtime::SessionHandle,
    effects: &mut mpsc::UnboundedReceiver<AudioRequest>,
) -> TestResult {
    session
        .voice(VoiceAction::Start {
            mode: VoiceInteractionMode::HandsFree,
            format: VoiceInputFormat::Dictation,
        })
        .await?;
    let capture = effects.recv().await.ok_or("missing capture")?;
    assert_eq!(&capture.session_id, session.id());
    let VoiceEffect::StartCapture { operation_id, .. } = capture.effect else {
        return Err("not capturing".into());
    };
    session
        .voice(VoiceAction::SpeechDetected(operation_id))
        .await?;
    session
        .voice(VoiceAction::SpeechEnded(operation_id))
        .await?;
    let finish = effects.recv().await.ok_or("missing finish")?;
    let VoiceEffect::TranscribeUtterance {
        operation_id: recognition,
        ..
    } = finish.effect
    else {
        return Err("missing recognition".into());
    };
    assert_ne!(recognition, operation_id);
    session
        .submit_transcript(recognition, LocalMessageId::new(1)?, "question".to_owned())
        .await?;
    Ok(())
}

#[tokio::test]
async fn foreground_reply_is_spoken_once_and_background_invalidates_the_microphone() -> TestResult {
    run_gateway(Some(Arc::new(OrdinaryReply)), |client, id| async move {
        let root = tempfile::tempdir()?;
        let dirs = layout(root.path())?;
        let vault = Arc::new(DeviceVault::default());
        let mut store = LocalStore::open(&dirs)?;
        let pairing = register(&mut store, &id)?;
        store.set_credential(
            &pairing,
            CredentialKind::BearerToken,
            Some(&SecretBytes::new(b"roamie-loopback-fixture".to_vec())?),
            vault.as_ref(),
        )?;
        let (audio, mut effects) = mpsc::unbounded_channel();
        let runtime = RoamieRuntime::open(
            dirs,
            vault,
            voice_host(),
            RuntimeConfig::default(),
            move |request| {
                let _ = audio.send(request);
            },
        )
        .await?;
        runtime.set_endpoints(&pairing, client.endpoints()).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        begin(&session, &mut effects).await?;
        let playback = effects.recv().await.ok_or("missing playback")?;
        let VoiceEffect::PlayReply {
            operation_id,
            event_id,
        } = playback.effect
        else {
            return Err("expected spoken reply".into());
        };
        let committed = wait_until(&runtime, |s| {
            s.chat.history.last_synchronized_event_id == Some(event_id)
        })
        .await?;
        assert_eq!(committed.chat.messages.len(), 2);
        session
            .voice(VoiceAction::PlaybackFinished(operation_id))
            .await?;
        let o_machine_roamie_core::contract::voice::VoiceCaptureState::Listening {
            operation_id: next,
            ..
        } = session.voice_snapshot().await?.capture
        else {
            return Err("recorder was released".into());
        };
        assert!(effects.try_recv().is_err());
        let mut background = voice_host();
        background.application = ApplicationState::Background;
        runtime.update_host(background).await?;
        assert_eq!(
            effects.recv().await.ok_or("missing interruption")?.effect,
            VoiceEffect::StopAudio
        );
        assert_eq!(
            session.voice(VoiceAction::SpeechDetected(next)).await,
            Err(RoamieError::StaleOperation.into())
        );
        runtime.update_host(voice_host()).await?;
        let restored = wait_until(&runtime, |_| true).await?;
        assert_eq!(restored.voice, VoiceSnapshot::default());
        assert!(effects.try_recv().is_err());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn unanswered_hands_free_wait_expires_without_speech_or_reopening_capture() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let (audio, mut effects) = mpsc::unbounded_channel();
        let config = RuntimeConfig {
            reply_wait_timeout: Duration::from_millis(80),
            ..RuntimeConfig::default()
        };
        let runtime = RoamieRuntime::open(
            layout(root.path())?,
            Arc::new(DeviceVault::default()),
            voice_host(),
            config,
            move |request| {
                let _ = audio.send(request);
            },
        )
        .await?;
        let pairing = enroll(
            &runtime,
            &operator(&client, &id)?,
            CreatePairingRequest::data_only(None),
        )
        .await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        begin(&session, &mut effects).await?;
        wait_until(&runtime, |s| {
            s.voice == VoiceSnapshot::default() && s.chat.outbox.is_empty()
        })
        .await?;
        assert_eq!(
            effects
                .recv()
                .await
                .ok_or("timeout did not release microphone")?
                .effect,
            VoiceEffect::StopAudio
        );
        assert!(effects.try_recv().is_err());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
