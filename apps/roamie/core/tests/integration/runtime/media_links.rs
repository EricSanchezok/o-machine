// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Exercise renderer-scoped tickets with a signed identity, real HTTP and controlled server time.

use super::{
    faults::{Reply, with_clock, with_responses},
    wait_until,
};
use crate::harness::TestResult;
use gateway::protocol::{PATH_BLOBS, PATH_CONTROL};
use o_machine_roamie_core::{
    RoamieError,
    runtime::{MediaLink, RuntimeError},
};
use proto::{
    BlobId,
    control::{BlobDisposition, BlobPresignReceipt},
};
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn renderer_uses_the_verified_machine_clock_in_both_directions() -> TestResult {
    let local = kernel::SystemClock::new();
    for offset in [-60_000, 90_000] {
        let clock = Arc::new(kernel::ManualClock::new(local.now_ms() + offset));
        with_clock(clock.clone(), async move |connected| {
            let id = connected.upload_blob(vec![42]).await?;
            let mut link = connected
                .session
                .media_link(id, BlobDisposition::Inline, None)
                .await?;
            let expires = clock.now_ms() + 60_000;
            assert_eq!(link.expires_at_ms(), expires);

            // Reading the fresh URL must not trigger a second presign against device time.
            connected.next_reply(
                PATH_CONTROL,
                Reply::Reject(axum::http::StatusCode::FORBIDDEN),
            )?;
            let url = link.current_url().await?;
            let response = reqwest::Client::builder()
                .no_proxy()
                .build()?
                .get(url)
                .send()
                .await
                .map_err(|_| "ticket request failed")?;
            assert!(response.status().is_success());
            assert!(matches!(
                link.refresh().await,
                Err(RuntimeError::PermissionDenied)
            ));
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_slow_device_cannot_extend_a_ticket_past_the_bearer_grace_period() -> TestResult {
    let clock = Arc::new(kernel::ManualClock::new(
        kernel::SystemClock::new().now_ms() + 90_000,
    ));
    with_clock(clock.clone(), async move |connected| {
        let id = connected.upload_blob(vec![123]).await?;
        let token = connected
            .admin
            .tokens()
            .list()
            .await?
            .into_iter()
            .find(|entry| entry.policy.source_id == connected.session.id().channel.source_id)
            .ok_or("missing paired credential")?;
        connected
            .admin
            .tokens()
            .rotate(&proto::permissions::RotateTokenRequest {
                id: Some(token.id),
                grace_secs: Some(1),
                ..Default::default()
            })
            .await?;
        clock.advance_ms(900);
        // A new transport must take a new sample. Only 100 ms of bearer validity remain.
        connected.runtime.on_network_path_changed().await?;
        wait_until(&connected.runtime, |_| true).await?;
        let session = connected
            .runtime
            .current_session()
            .ok_or("missing reconnected session")?;
        assert!(matches!(
            session.media_link(id, BlobDisposition::Inline, None).await,
            Err(RuntimeError::TimedOut)
        ));
        session.model_choices().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn renderer_receives_working_renewed_tickets_and_cannot_cross_a_switch() -> TestResult {
    with_responses(async |connected| {
        let content = b"private media";
        let id = connected.upload_blob(content.to_vec()).await?;
        let session = &connected.session;
        let mut link = session
            .media_link(id.clone(), BlobDisposition::Inline, Some(1))
            .await?;
        let initial_expiry = link.expires_at_ms();
        let initial = link.current_url().await?.to_owned();
        assert!(initial.starts_with(&format!(
            "{}{PATH_BLOBS}/{id}?ticket=",
            connected.admin.active_endpoint()
        )));
        assert!(!format!("{link:?}").contains("ticket="));
        assert!(!serde_json::to_string(&session.snapshot().await?)?.contains("ticket="));
        let renewed = link.renewed_url().await?;
        if initial == renewed {
            return Err("the renderer received an unchanged ticket".into());
        }
        let renderer = reqwest::Client::builder().no_proxy().build()?;
        // A renderer has only the URL. Never forward its error (which can include that URL).
        let response = renderer
            .get(renewed)
            .send()
            .await
            .map_err(|_| "ticket request failed")?;
        assert!(response.status().is_success());
        assert_eq!(
            &response.bytes().await.map_err(|_| "ticket read failed")?[..],
            content
        );
        assert!(link.expires_at_ms() > initial_expiry);
        let mut waiting = session
            .media_link(id, BlobDisposition::Attachment, None)
            .await?;
        let mut next = Box::pin(waiting.renewed_url());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut next)
                .await
                .is_err()
        );
        session.end().await?;
        assert!(matches!(
            next.await,
            Err(RuntimeError::Domain(RoamieError::StaleSession))
        ));
        assert!(matches!(
            link.current_url().await,
            Err(RuntimeError::Domain(RoamieError::StaleSession))
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn invalid_paths_and_denied_renewal_leave_chat_available() -> TestResult {
    with_responses(async |connected| {
        let session = &connected.session;
        for segment in ["../control", "blob?ticket=other", "bad%2fpath", "#fragment"] {
            let id = BlobId::new(segment)?;
            assert_eq!(
                session.media(id.clone()).await,
                Err(RoamieError::InvalidAttachment.into())
            );
            assert!(matches!(
                session.media_link(id, BlobDisposition::Inline, None).await,
                Err(RuntimeError::Domain(RoamieError::InvalidAttachment))
            ));
        }
        let id = connected.upload_blob(vec![1]).await?;
        let mut link = session
            .media_link(id, BlobDisposition::Inline, None)
            .await?;
        connected.next_reply(
            PATH_CONTROL,
            Reply::Reject(axum::http::StatusCode::FORBIDDEN),
        )?;
        assert!(matches!(
            link.refresh().await,
            Err(RuntimeError::PermissionDenied)
        ));
        connected.next_reply(
            PATH_CONTROL,
            Reply::Reject(axum::http::StatusCode::FORBIDDEN),
        )?;
        assert!(matches!(
            link.current_url().await,
            Err(RuntimeError::PermissionDenied)
        ));
        session.model_choices().await?;
        Ok(())
    })
    .await
}

#[test]
fn iroh_endpoints_are_rejected_for_direct_media_links() -> TestResult {
    let blob =
        BlobId::new("sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")?;
    let ticket = "valid_ticket.123-abc";
    let url_path = format!("/v1/blobs/{blob}?ticket={ticket}");
    let receipt = BlobPresignReceipt {
        id: blob.clone(),
        url_path: url_path.clone(),
        ticket: ticket.to_owned(),
        expires_at_ms: 1_800_000_000_000,
        disposition: BlobDisposition::Inline,
    };
    for rejected in [
        "iroh://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "iroh://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef?relay=https%3A%2F%2Frelay.example.com",
        "IROH://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "http://192.0.2.10:8080",
        "wss://machine.example.com",
    ] {
        assert_eq!(
            MediaLink::resolve_ticket_url(rejected, &receipt, &blob, BlobDisposition::Inline),
            Err(RuntimeError::Protocol)
        );
    }
    for (accepted, origin) in [
        ("https://machine.example.com", "https://machine.example.com"),
        (
            "https://machine.example.com/",
            "https://machine.example.com",
        ),
        ("http://127.0.0.1:8080", "http://127.0.0.1:8080"),
    ] {
        let resolved =
            MediaLink::resolve_ticket_url(accepted, &receipt, &blob, BlobDisposition::Inline)?;
        assert_eq!(resolved, format!("{origin}{url_path}"));
        assert!(!resolved.starts_with("iroh://"));
    }
    Ok(())
}
