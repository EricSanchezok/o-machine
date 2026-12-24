// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A denied operation and a rejected identity have different scopes.

use super::{
    faults::{Connected, Reply, with_responses},
    wait_until,
};
use crate::{harness::TestResult, local_storage::input};
use axum::http::StatusCode;
use gateway::protocol::{PATH_BLOBS, PATH_CONTROL, PATH_HEALTHZ};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        connection::{AuthenticationState, ConnectionState},
        identifiers::LocalMessageId,
    },
    runtime::RuntimeError,
};
use std::time::{Duration, Instant};

async fn assert_stopped(
    connected: &Connected,
    error: RoamieError,
    authentication: AuthenticationState,
) -> TestResult {
    let status = connected.runtime.status();
    assert_eq!(status.last_error, Some(error.into()));
    let env = status.environment.ok_or("missing terminal status")?;
    assert_eq!(env.authentication, authentication);
    assert!(connected.runtime.launch_pairing().await?.is_none());
    assert_eq!(env.data, ConnectionState::Disconnected);
    assert_eq!(env.signal, ConnectionState::Disconnected);
    connected.runtime.on_network_path_changed().await?;
    connected.runtime.on_unlocked().await?;
    assert_eq!(connected.runtime.status().version, status.version);
    assert!(
        connected
            .session
            .enqueue(input(LocalMessageId::new(1)?), vec![])
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn control_rejection_ends_authentication_before_returning() -> TestResult {
    with_responses(async |connected| {
        connected.session.pin_progress(None, None).await?;
        assert!(connected.runtime.status().progress.is_some());
        connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::UNAUTHORIZED))?;
        let error = RoamieError::AuthenticationExpired;
        assert!(matches!(connected.session.model_choices().await, Err(e) if e == error.into()));
        assert!(connected.runtime.status().progress.is_none());
        assert_stopped(&connected, error, AuthenticationState::Expired).await
    })
    .await
}

#[tokio::test]
async fn uncached_media_from_another_machine_ends_the_session() -> TestResult {
    with_responses(async |connected| {
        let id = proto::BlobId::from_content(b"uncached");
        connected.next_reply(&format!("{PATH_BLOBS}/{id}"), Reply::WrongMachine)?;
        let error = RoamieError::MachineIdentityMismatch;
        assert_eq!(connected.session.media(id).await, Err(error.into()));
        assert_stopped(&connected, error, AuthenticationState::IdentityMismatch).await
    })
    .await
}

#[tokio::test]
async fn roster_authentication_failure_retires_both_planes() -> TestResult {
    with_responses(async |connected| {
        connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::UNAUTHORIZED))?;
        connected.signal_change()?;
        connected
            .runtime
            .subscribe()
            .wait_for(|s| s.signal_error.is_some() || s.last_error.is_some())
            .await?;
        assert_stopped(
            &connected,
            RoamieError::AuthenticationExpired,
            AuthenticationState::Expired,
        )
        .await
    })
    .await
}

#[tokio::test]
async fn permission_denied_on_optional_reads_keeps_chat_available() -> TestResult {
    with_responses(async |connected| {
        for _ in 0..2 {
            connected.next_reply(PATH_CONTROL, Reply::Reject(StatusCode::FORBIDDEN))?;
        }
        assert!(matches!(
            connected.session.context_occupancy().await,
            Err(RuntimeError::PermissionDenied)
        ));
        connected.signal_change()?;
        connected
            .runtime
            .subscribe()
            .wait_for(|s| s.signal_error == Some(RuntimeError::PermissionDenied))
            .await?;
        connected
            .session
            .enqueue(input(LocalMessageId::new(1)?), vec![])
            .await?;
        wait_until(&connected.runtime, |s| {
            s.chat.messages.len() == 1 && s.chat.outbox.is_empty()
        })
        .await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn first_bot_signal_after_silence_starts_a_fresh_window() -> TestResult {
    with_responses(async |connected| {
        let mut changes = connected.runtime.subscribe();
        let base = changes.latest().bot_revision;
        tokio::time::sleep(Duration::from_millis(150)).await;
        let start = Instant::now();
        // Keep producing changes through the refresh. A trailing debounce
        // that restarts on every change would never satisfy the subscription.
        let mut burst = tokio::time::interval(Duration::from_millis(5));
        loop {
            tokio::select! {
                _ = burst.tick() => connected.signal_change()?,
                status = changes.changed() => if status?.bot_revision > base { break; },
            }
        }
        assert!(
            start.elapsed() >= Duration::from_millis(100),
            "refreshed before the first change had a full window"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn late_rejection_cannot_retire_a_new_generation() -> TestResult {
    with_responses(async |connected| {
        let held = connected.hold_reply(PATH_CONTROL, Reply::Reject(StatusCode::UNAUTHORIZED))?;
        let replacement = async {
            held.arrived.await?;
            connected.runtime.on_network_path_changed().await?;
            let _ = held.release.send(());
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        let (result, switched) = tokio::join!(connected.session.model_choices(), replacement);
        switched?;
        assert!(matches!(result, Err(error) if error == RoamieError::StaleSession.into()));
        let fresh = wait_until(&connected.runtime, |_| true).await?;
        assert_ne!(&fresh.version.session_id, connected.session.id());
        assert_eq!(
            fresh.environment.authentication,
            AuthenticationState::Authenticated
        );
        assert_eq!(connected.runtime.status().last_error, None);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn signal_handshake_rejection_also_retires_data() -> TestResult {
    with_responses(async |connected| {
        connected.next_reply(
            gateway::protocol::PATH_SIGNAL,
            Reply::Reject(StatusCode::UNAUTHORIZED),
        )?;
        connected.runtime.on_network_path_changed().await?;
        let session = connected
            .runtime
            .current_session()
            .ok_or("missing replacement")?;
        let status = connected
            .runtime
            .subscribe()
            .wait_for(|s| s.last_error.is_some() || s.signal_error.is_some())
            .await?;
        let environment = status.environment.ok_or("missing environment")?;
        assert_eq!(environment.authentication, AuthenticationState::Expired);
        assert_eq!(environment.data, ConnectionState::Disconnected);
        assert_eq!(
            session
                .enqueue(input(LocalMessageId::new(5)?), vec![])
                .await,
            Err(RoamieError::AuthenticationExpired.into())
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_success_without_an_identity_remains_terminal() -> TestResult {
    with_responses(async |connected| {
        let id = connected.upload_blob(vec![1, 2, 3]).await?;
        connected.next_reply(
            &format!("{PATH_BLOBS}/{id}"),
            Reply::WithoutIdentity(StatusCode::OK),
        )?;
        let error = RoamieError::MachineIdentityMismatch;
        assert_eq!(connected.session.media(id).await, Err(error.into()));
        assert_stopped(&connected, error, AuthenticationState::IdentityMismatch).await
    })
    .await
}

#[tokio::test]
async fn a_proxy_outage_requires_a_fresh_probe_before_reusing_the_pairing() -> TestResult {
    with_responses(async |connected| {
        let id = connected.upload_blob(vec![1, 2, 3]).await?;
        let session = &connected.session;
        let path = format!("{PATH_BLOBS}/{id}");
        for status in [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::FOUND,
            StatusCode::TEMPORARY_REDIRECT,
            StatusCode::PROXY_AUTHENTICATION_REQUIRED,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
        ] {
            connected.next_reply(&path, Reply::WithoutIdentity(status))?;
            assert_eq!(
                session.media(id.clone()).await,
                Err(RuntimeError::Interrupted),
                "{status}"
            );
            assert!(connected.runtime.launch_pairing().await?.is_some());
        }
        connected.next_reply(
            PATH_HEALTHZ,
            Reply::WithoutIdentity(StatusCode::BAD_GATEWAY),
        )?;
        assert_eq!(
            session.media(id.clone()).await,
            Err(RuntimeError::Interrupted)
        );
        assert_eq!(session.media(id).await?, [1, 2, 3]);
        assert!(connected.runtime.launch_pairing().await?.is_some());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_unverified_control_error_never_confirms_or_repeats_a_write() -> TestResult {
    with_responses(async |connected| {
        connected.next_reply(
            PATH_CONTROL,
            Reply::WithoutIdentity(StatusCode::SERVICE_UNAVAILABLE),
        )?;
        let result = connected
            .admin
            .control("sample.increment", serde_json::json!({}))
            .await;
        let Err(gateway::GatewayError::OutcomeUnknown(detail)) = result else {
            return Err("the proxy cannot report whether the mutation committed".into());
        };
        assert!(!detail.contains("upstream unavailable"));
        Ok(())
    })
    .await
}

fn open_answer(document_id: proto::BlobId) -> om_ext_ui::client::AnswerRequest {
    om_ext_ui::client::AnswerRequest {
        document_id,
        thread: "main".into(),
        event_id: "1".into(),
        interaction: None,
        revision: None,
    }
}

#[tokio::test]
async fn answer_download_rejections_have_the_same_authentication_scope_as_control() -> TestResult {
    with_responses(async |connected| {
        let id = proto::BlobId::from_content(b"answer");
        let path = format!("{PATH_BLOBS}/{id}");
        connected.next_reply(&path, Reply::Reject(StatusCode::FORBIDDEN))?;
        assert!(matches!(connected.session.interactive_answer(open_answer(id.clone())).await, Err(RuntimeError::PermissionDenied)));
        assert!(connected.runtime.launch_pairing().await?.is_some());
        connected.next_reply(&path, Reply::Reject(StatusCode::UNAUTHORIZED))?;
        let error = RoamieError::AuthenticationExpired;
        assert!(matches!(connected.session.interactive_answer(open_answer(id)).await, Err(e) if e == error.into()));
        assert_stopped(&connected,error,AuthenticationState::Expired).await
    }).await
}

#[tokio::test]
async fn an_answer_asset_from_another_machine_ends_the_session() -> TestResult {
    use om_ext_ui::contract::{Answer, Resource, ResourceKind};
    with_responses(async |connected| {
        let id = connected.upload_blob(b"42".to_vec()).await?;
        let answer = Answer::compile("<Text>{n}</Text>",vec![Resource{name:"n".into(),kind:ResourceKind::Data}])?;
        let document = answer.document(vec![id.clone()])?;
        let reference = connected.admin.blobs().upload_presentation(&document).await?;
        connected.next_reply(&format!("{PATH_BLOBS}/{id}"),Reply::WrongMachine)?;
        let error = RoamieError::MachineIdentityMismatch;
        assert!(matches!(connected.session.interactive_answer(open_answer(reference.blob_id)).await, Err(e) if e == error.into()));
        assert_stopped(&connected,error,AuthenticationState::IdentityMismatch).await
    }).await
}

#[tokio::test]
async fn a_visible_answer_waits_for_download_capacity_without_losing_its_request() -> TestResult {
    with_responses(async |connected| {
        let document =
            om_ext_ui::contract::Answer::compile("<Text>Ready</Text>", vec![])?.document(vec![])?;
        let reference = connected
            .admin
            .blobs()
            .upload_presentation(&document)
            .await?;
        let mut downloads = vec![];
        for value in 0..4 {
            let id = connected.upload_blob(vec![value]).await?;
            let held = connected.hold_reply(&format!("{PATH_BLOBS}/{id}"), Reply::Forward)?;
            let session = connected.session.clone();
            let task = tokio::spawn(async move { session.stream_media(&id, |_| Ok(())).await });
            held.arrived.await?;
            downloads.push((held.release, task));
        }
        let open = connected
            .session
            .interactive_answer(open_answer(reference.blob_id));
        tokio::pin!(open);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut open)
                .await
                .is_err()
        );
        for (release, task) in downloads {
            let _ = release.send(());
            task.await??;
        }
        let view = open.await?;
        assert_eq!(view.elements[0]["text"], "Ready");
        Ok(())
    })
    .await
}
