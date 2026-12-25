// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::State;
use axum::routing::get;
use bytes::Bytes;
use futures_util::{StreamExt as _, stream};
use om_ext_browser::blob_bridge::{BlobBridge, FetchedBlob, UploadedBlob};
use om_ext_browser::contract::{
    BrowserError, CredentialSetRequest, DownloadRequest, OpenRequest, Result, SnapshotMode,
    SnapshotRequest,
};
use proto::{Actor, BlobId, BotId};
use sdk::CancelToken;
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::Notify;
use tokio::time::timeout;

use super::{Requests, TestResult, URL, routes, start_backend};

struct Attachment;

#[async_trait]
impl BlobBridge for Attachment {
    async fn fetch_blob(&self, _: &str, _: u64, _: &CancelToken) -> Result<FetchedBlob> {
        Ok(FetchedBlob {
            bytes: Bytes::from_static(b"fixture"),
            mime: "text/plain".to_owned(),
            name: None,
        })
    }

    async fn upload_blob(
        &self,
        _: Bytes,
        _: String,
        _: Option<String>,
        _: &CancelToken,
    ) -> Result<UploadedBlob> {
        Err(BrowserError::Backend("unexpected upload".to_owned()))
    }
}

#[tokio::test]
async fn history_dialog_upload_and_credential_failures_stop_input() -> TestResult {
    let directory = tempdir()?;
    let requests = Requests::default();
    let (manager, server) = start_backend(directory.path(), routes(requests.clone())).await?;
    let bot = Actor::Bot {
        id: BotId::new("b_inputs")?,
        name: "inputs".to_owned(),
        role: None,
        hop: 1,
    };
    let cancel = CancelToken::new();
    let session = manager.sessions();
    session
        .open(
            &bot,
            OpenRequest {
                url: Some(URL.to_owned()),
                isolated: true,
                ..Default::default()
            },
            &cancel,
        )
        .await?;
    session.credential_set(CredentialSetRequest {
        id: "sample".to_owned(),
        domains: vec!["example.test".to_owned()],
        username: "fixture".to_owned(),
        password: "private input".to_owned(),
        totp_secret: None,
    })?;
    for (endpoint, step) in [
        ("back", json!({"op":"back"})),
        ("forward", json!({"op":"forward"})),
        ("dialog", json!({"op":"dialog","accept":true})),
        (
            "upload",
            json!({"op":"upload_blob","selector":"#file","blob_id":BlobId::from_content(b"fixture")}),
        ),
    ] {
        let request =
            serde_json::from_value(json!({"steps":[step, {"op":"click","selector":"#never"}]}))?;
        let error = session
            .act(&bot, request, Some(&Attachment), &cancel)
            .await
            .err()
            .ok_or("unexpected success")?;
        assert_eq!(error.code(), "action_unconfirmed", "{endpoint} {error}");
        assert!(error.to_string().contains("may have taken effect"));
        assert!(!error.to_string().contains("private page text"));
        assert_eq!(
            std::mem::take(&mut *requests.lock().await),
            [json!(format!("/tabs/page/{endpoint}"))]
        );
    }
    let fill = serde_json::from_value(json!({"steps":[
        {"op":"fill_secret","credential":"sample","selector":"#navigated","field":"password"}
    ]}))?;
    let error = session
        .act(&bot, fill, None, &cancel)
        .await
        .err()
        .ok_or("accepted unconfirmed credential entry")?;
    assert_eq!(error.code(), "forbidden", "{error}");
    assert!(!error.to_string().contains("private"));
    assert_eq!(requests.lock().await.len(), 1);
    manager.shutdown().await;
    server.abort();
    Ok(())
}

async fn stalled_body(State(started): State<Arc<Notify>>) -> Body {
    let first = stream::once(async move {
        started.notify_one();
        Ok::<_, std::io::Error>(Bytes::from_static(b"incomplete"))
    });
    Body::from_stream(first.chain(stream::pending()))
}

#[tokio::test]
async fn cancellation_interrupts_the_body_after_response_headers() -> TestResult {
    let directory = tempdir()?;
    let started = Arc::new(Notify::new());
    let app = routes(Requests::default())
        .route(
            "/tabs/page/screenshot",
            get(stalled_body).with_state(started.clone()),
        )
        .route(
            "/tabs/page/download",
            get(stalled_body).with_state(started.clone()),
        )
        .route("/tabs/page/text", get(|| async { "invalid page response" }));
    let (manager, server) = start_backend(directory.path(), app).await?;
    let bot = Actor::Bot {
        id: BotId::new("b_response")?,
        name: "reader".to_owned(),
        role: None,
        hop: 1,
    };
    let session = manager.sessions();
    session
        .open(
            &bot,
            OpenRequest {
                url: Some(URL.to_owned()),
                ..Default::default()
            },
            &CancelToken::new(),
        )
        .await?;
    for mode in [Some(SnapshotMode::Screenshot), None] {
        let cancel = CancelToken::new();
        let read = async {
            if let Some(mode) = mode {
                session
                    .snapshot(
                        &bot,
                        SnapshotRequest {
                            mode,
                            ..Default::default()
                        },
                        Some(&Attachment),
                        &cancel,
                    )
                    .await
                    .map(|_| ())
            } else {
                session
                    .download(
                        &bot,
                        DownloadRequest {
                            tab: None,
                            url: URL.to_owned(),
                            name: None,
                        },
                        &Attachment,
                        &cancel,
                    )
                    .await
                    .map(|_| ())
            }
        };
        tokio::pin!(read);
        tokio::select! {
            result = &mut read => return Err(format!("unexpected early return: {result:?}").into()),
            ready = timeout(Duration::from_secs(3), started.notified()) => ready?,
        }
        // Give the client time to consume the first chunk and block on the rest.
        assert!(timeout(Duration::from_millis(75), &mut read).await.is_err());
        cancel.cancel();
        assert!(matches!(
            timeout(Duration::from_secs(1), read).await?,
            Err(BrowserError::Cancelled)
        ));
    }
    let error = session
        .snapshot(
            &bot,
            SnapshotRequest {
                mode: SnapshotMode::Text,
                ..Default::default()
            },
            None,
            &CancelToken::new(),
        )
        .await
        .err()
        .ok_or("unexpected snapshot")?;
    assert_eq!(error.code(), "backend_failed");
    assert!(!error.to_string().contains("127.0.0.1"));
    assert!(!error.to_string().contains("invalid page response"));
    manager.shutdown().await;
    server.abort();
    Ok(())
}
