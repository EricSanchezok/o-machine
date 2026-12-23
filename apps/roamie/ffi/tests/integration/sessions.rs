// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    harness::{TestResult, with_gateway},
    host::{Device, enroll, host},
};
use o_machine_roamie_ffi::{
    FailureCode, RecoveryAction,
    types::{
        MessageDraft, NetworkState, Priority, RemovalStatus, RowContent, SendMessageInput,
        VoiceAction, VoiceCaptureState, VoiceEffect, VoiceInputFormat, VoiceInteractionMode,
    },
};
use std::sync::atomic::Ordering;

#[tokio::test]
async fn unpairing_with_a_push_route_runs_revocation_on_the_native_executor() -> TestResult {
    use std::{thread, time::Duration};
    use tokio::{net::TcpListener, time::timeout};

    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let address = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", address.local_addr()?);
        let slot = format!("roamie-v1-{}-push", pairing.instance_id());
        device.vault.install_push_route(
            &pairing.instance_id(),
            &pairing.profile().channel.source_id,
            &origin,
        )?;
        // A UniFFI host poller supplies neither a timer driver nor an I/O reactor.
        let host = runtime.clone();
        let removal = thread::spawn(move || {
            let poller = tokio::runtime::Builder::new_current_thread().build()?;
            Ok::<_, std::io::Error>(poller.block_on(host.remove_pairing(pairing)))
        });
        let (stream, _) = timeout(Duration::from_secs(3), address.accept()).await??;
        drop(stream);
        let result = tokio::task::spawn_blocking(move || removal.join())
            .await?
            .map_err(|_| "foreign executor panicked")???;
        assert!(matches!(result, RemovalStatus::Complete));
        assert!(!device.vault.unlocked()?.contains_key(&slot));
        assert!(runtime.pairings().await?.is_empty());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn subscription_cancels_a_pending_read_and_shutdown_wakes_other_observers() -> TestResult {
    let device = Device::new()?;
    let (runtime, _) = device.open(NetworkState::Offline).await?;
    let first = runtime.subscribe();
    let second = runtime.subscribe();
    first.latest().await?;
    second.latest().await?;
    let mut next = std::pin::pin!(first.changed());
    std::future::poll_fn(|cx| {
        assert!(next.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    assert_eq!(
        first
            .latest()
            .await
            .err()
            .ok_or("concurrent read")?
            .failure()
            .code,
        FailureCode::AtCapacity
    );
    first.cancel();
    // A cancelled waiter may still own the cursor until its host task is polled again.
    first.cancel();
    let cancelled = first
        .latest()
        .await
        .err()
        .ok_or("cancelled cursor reopened")?;
    assert_eq!(cancelled.failure().code, FailureCode::OperationCancelled);
    assert_eq!(
        next.await.err().ok_or("waiter survived")?.failure().code,
        FailureCode::OperationCancelled
    );
    let (a, b) = tokio::join!(runtime.shutdown(), runtime.shutdown());
    a?;
    b?;
    assert_eq!(
        second
            .changed()
            .await
            .err()
            .ok_or("subscription survived")?
            .failure()
            .code,
        FailureCode::Closed
    );
    Ok(())
}

#[tokio::test]
async fn offline_restart_restores_pending_delivery_and_rejects_the_old_pairing() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        runtime.update_host(host(NetworkState::Offline)).await?;
        device.vault.locked.store(true, Ordering::Relaxed);
        let locked = runtime
            .activate(pairing.clone())
            .await
            .err()
            .ok_or("locked selection opened")?
            .failure();
        assert_eq!(locked.code, FailureCode::VaultLocked);
        assert_eq!(locked.recovery, RecoveryAction::UnlockDevice);
        assert!(runtime.launch_pairing().await?.is_none());
        assert_eq!(runtime.status().last_error, Some(locked));
        device.vault.locked.store(false, Ordering::Relaxed);
        runtime.on_unlocked().await?;
        let session = runtime.current_session().ok_or("lost selection")?;

        let changes = runtime.subscribe();
        changes.latest().await?;
        let message_id = u128::MAX.to_string();
        let mut input = SendMessageInput {
            local_message_id: "01".into(),
            priority: Priority::Urgent,
            draft: MessageDraft {
                text: "离线 👋".into(),
                ..Default::default()
            },
            reply_to: None,
        };
        let invalid = session
            .enqueue(input.clone(), vec![])
            .await
            .err()
            .ok_or("accepted leading zero")?;
        assert_eq!(invalid.failure().code, FailureCode::InvalidIdentifier);
        input.local_message_id = message_id.clone();
        let receipt = session.enqueue(input, vec![]).await?;
        assert_eq!(receipt.local_message_id, message_id);
        assert!(receipt.session_id == session.id());
        let version = changes
            .changed()
            .await?
            .version
            .ok_or("missing session version")?;
        assert!(version.session_id == receipt.session_id);
        let pending = runtime
            .remove_pairing(pairing.clone())
            .await
            .err()
            .ok_or("deleted pending delivery")?;
        assert_eq!(pending.failure().pending_deliveries, Some(1));
        runtime.shutdown().await?;

        let (reopened, _) = device.open(NetworkState::Offline).await?;
        let stale = reopened
            .activate(pairing)
            .await
            .err()
            .ok_or("foreign pairing accepted")?;
        assert_eq!(stale.failure().code, FailureCode::StaleOperation);
        let restored = reopened.pairings().await?.pop().ok_or("missing device")?;
        assert_eq!(
            reopened
                .launch_pairing()
                .await?
                .ok_or("missing selection")?
                .instance_id(),
            restored.instance_id()
        );
        let active = reopened.activate(restored.clone()).await?;
        let chat = active.snapshot().await?.chat;
        assert!(matches!(
            &chat.rows[0].content,
            RowContent::Pending { local_message_id } if local_message_id == &message_id
        ));
        assert_eq!(chat.outbox[0].content.text, "离线 👋");
        assert_eq!(chat.outbox[0].priority, Priority::Urgent);
        active.discard_unsent(message_id).await?;
        verify_offline_composition(&reopened, &active).await?;
        assert!(matches!(
            reopened.remove_pairing(restored).await?,
            RemovalStatus::Complete
        ));
        assert!(device.vault.unlocked()?.is_empty());
        assert!(reopened.launch_pairing().await?.is_none());
        reopened.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn voice_operations_cannot_cross_reactivation_of_the_same_pairing() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, mut audio) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        runtime.update_host(host(NetworkState::Offline)).await?;
        let session = runtime.activate(pairing.clone()).await?;
        session
            .voice(VoiceAction::Start {
                mode: VoiceInteractionMode::PushToTalk,
                format: VoiceInputFormat::Dictation,
            })
            .await?;
        let capture = audio.recv().await.ok_or("missing capture")?;
        assert!(capture.session_id == session.id());
        let VoiceEffect::StartCapture { operation_id, .. } = capture.effect else {
            return Err("wrong audio effect".into());
        };
        assert!(matches!(
            session.voice_snapshot().await?.capture,
            VoiceCaptureState::Listening { operation_id: current, speech_detected: false }
                if current == operation_id
        ));
        session
            .voice(VoiceAction::SpeechDetected {
                operation_id: operation_id.clone(),
            })
            .await?;
        assert!(matches!(
            session.voice_snapshot().await?.capture,
            VoiceCaptureState::Listening { operation_id: current, speech_detected: true }
                if current == operation_id
        ));
        assert!(audio.try_recv().is_err());
        let next = runtime.activate(pairing).await?;
        assert!(next.id() != session.id());
        assert!(matches!(
            audio.recv().await.ok_or("missing interruption")?.effect,
            VoiceEffect::StopAudio
        ));
        let stale_snapshot = session
            .voice_snapshot()
            .await
            .err()
            .ok_or("read a stale voice session")?;
        assert_eq!(stale_snapshot.failure().code, FailureCode::StaleSession);
        assert!(matches!(
            next.voice_snapshot().await?.capture,
            VoiceCaptureState::Idle
        ));
        let stale = session
            .submit_transcript(operation_id, "1".into(), "late".into())
            .await
            .err()
            .ok_or("accepted stale transcript")?;
        assert_eq!(stale.failure().code, FailureCode::StaleSession);
        assert!(next.snapshot().await?.chat.outbox.is_empty());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn unavailable_audio_queue_retires_capture_without_reentering_the_worker() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, receiver) = device.open(NetworkState::Online).await?;
        drop(receiver);
        let pairing = enroll(&runtime, &client, &id).await?;
        runtime.update_host(host(NetworkState::Offline)).await?;
        let session = runtime.activate(pairing).await?;
        let updates = runtime.subscribe();
        session
            .voice(VoiceAction::Start {
                mode: VoiceInteractionMode::PushToTalk,
                format: VoiceInputFormat::Dictation,
            })
            .await?;
        let mut view = updates.latest().await?;
        while !view
            .voice
            .is_some_and(|voice| matches!(voice.capture, VoiceCaptureState::Idle))
        {
            view = updates.changed().await?;
        }
        assert!(session.snapshot().await?.chat.outbox.is_empty());
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn abandoning_the_initial_shutdown_wait_does_not_abandon_the_worker() -> TestResult {
    let device = Device::new()?;
    let (runtime, _) = device.open(NetworkState::Offline).await?;
    let changes = runtime.subscribe();
    {
        let mut close = std::pin::pin!(runtime.shutdown());
        std::future::poll_fn(|cx| {
            let _ = close.as_mut().poll(cx);
            std::task::Poll::Ready(())
        })
        .await;
    }
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), changes.changed()).await?;
    assert_eq!(
        result
            .err()
            .ok_or("expected closed observer")?
            .failure()
            .code,
        FailureCode::Closed
    );
    runtime.shutdown().await?;
    Ok(())
}

async fn verify_offline_composition(
    runtime: &o_machine_roamie_ffi::RoamieRuntimeHandle,
    active: &o_machine_roamie_ffi::SessionHandle,
) -> TestResult {
    let instance = active.pairing_instance_id().await?;
    let editor = runtime.open_composition(instance.clone(), None).await?;
    let key = runtime
        .save_composition(
            instance.clone(),
            None,
            editor.revision,
            "新的草稿".into(),
            None,
        )
        .await?;
    for references in ["[{}]".to_owned(), format!("[]{}", " ".repeat(16 * 1024))] {
        let error = active
            .enqueue_composition(key.clone(), vec![], references)
            .await
            .err()
            .ok_or("accepted invalid history references")?;
        assert_eq!(error.failure().code, FailureCode::InvalidAttachment);
    }
    let files = (1..=9)
        .map(|index| o_machine_roamie_ffi::types::StagedAttachment {
            local_message_id: key.clone(),
            attachment_id: index.to_string(),
            mime: "text/plain".into(),
            name: None,
            content: vec![42],
        })
        .collect();
    let error = active
        .enqueue_composition(key.clone(), files, "[]".into())
        .await
        .err()
        .ok_or("accepted nine local files")?;
    assert_eq!(error.failure().code, FailureCode::InvalidAttachment);
    active
        .enqueue_composition(key.clone(), vec![], "[]".into())
        .await?;
    assert!(
        runtime
            .open_composition(instance, None)
            .await?
            .content
            .text
            .is_empty()
    );
    assert!(
        active
            .enqueue_composition(key.clone(), vec![], "[]".into())
            .await
            .is_err()
    );
    active.discard_unsent(key).await?;
    Ok(())
}
