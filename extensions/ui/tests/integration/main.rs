// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Real SDK requests over loopback with a controllable, content-addressed store.
mod authoring;
mod guide;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    routing::{get, post},
};
use om_ext_ui::{
    client::{AnswerRequest, AnswerSession, Interaction, PreparedAnswer},
    contract::AnswerError,
    host::compose,
};
use proto::BlobId;
use sdk::{ClientConfig, OMachineClient};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle};

type Store = Arc<Mutex<HashMap<String, (String, Bytes)>>>;
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

async fn upload(State(store): State<Store>, headers: HeaderMap, bytes: Bytes) -> Json<Value> {
    let id = BlobId::from_content(&bytes);
    let mime = headers[CONTENT_TYPE]
        .to_str()
        .unwrap_or_default()
        .to_owned();
    let receipt = json!({"id":id,"mime":mime,"size_bytes":bytes.len()});
    store.lock().await.insert(id.to_string(), (mime, bytes));
    Json(receipt)
}

async fn download(
    State(store): State<Store>,
    Path(id): Path<String>,
) -> Result<impl axum::response::IntoResponse, StatusCode> {
    let (mime, bytes) = store
        .lock()
        .await
        .get(&id)
        .cloned()
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(([(CONTENT_TYPE, mime)], bytes))
}

// The loopback server only has a rendition for this known synthetic
// 12 MP input. Missing, substituted and unsupported originals stay unavailable.
async fn thumbnail(
    Path(id): Path<String>,
) -> Result<impl axum::response::IntoResponse, StatusCode> {
    if id
        != BlobId::from_content(include_bytes!(
            "../../../../crates/raster/tests/fixtures/large-alpha.avif"
        ))
        .as_str()
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let image = image::RgbaImage::from_pixel(2, 1, image::Rgba([23, 44, 55, 100]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let bytes = bytes.into_inner();
    let digest = format!("\"{}\"", BlobId::from_content(&bytes));
    Ok((
        [
            ("content-type", "image/png".to_owned()),
            ("x-blob-previews", "v1".to_owned()),
            ("x-blob-preview", "thumbnail".to_owned()),
            ("x-blob-source", id),
            ("etag", digest),
        ],
        bytes,
    ))
}

struct Files {
    client: OMachineClient,
    store: Store,
    server: JoinHandle<()>,
}

impl Files {
    async fn start() -> TestResult<Self> {
        let store = Store::default();
        let app = Router::new()
            .route("/v1/blobs", post(upload))
            .route("/v1/blobs/{id}", get(download))
            .route("/v1/blobs/{id}/previews/thumbnail", get(thumbnail))
            .with_state(store.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let client = OMachineClient::new(ClientConfig::new(endpoint, "test"))?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            client,
            store,
            server,
        })
    }

    async fn prepare(&self, args: Value) -> TestResult<Arc<PreparedAnswer>> {
        let reference = compose(&self.client, args).await?;
        Ok(AnswerSession::default()
            .load(&self.client, reference.blob_id)
            .await?)
    }

    async fn put(&self, mime: &str, source: impl Into<Bytes>) -> BlobId {
        let bytes = source.into();
        let id = BlobId::from_content(&bytes);
        self.store
            .lock()
            .await
            .insert(id.to_string(), (mime.to_owned(), bytes));
        id
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test]
async fn a_file_based_answer_survives_disconnect_and_rejects_a_replayed_change() -> TestResult {
    let files = Files::start().await?;
    let layout = files.put("text/plain", r#"<Slider label="Copies" id="n" min="1" max="9" value="2"/><Metric label="Price" value="{amount}"/>"#).await;
    let program = files
        .put(
            "text/plain",
            "return {amount:resources.prices.price * state.n}",
        )
        .await;
    let prices = files.put("application/json", r#"{"price":12}"#).await;
    let reference = compose(
        &files.client,
        json!({
            "layout": layout,"program":program,
            "resources":[{"name":"prices","kind":"data","blob_id":prices}]
        }),
    )
    .await?;
    let doc = files
        .client
        .blobs()
        .download_presentation(&reference)
        .await?;
    assert_eq!(doc.assets, [prices, program]);
    let session = AnswerSession::default();
    let prepared = session
        .load(&files.client, reference.blob_id.clone())
        .await?;
    let request = |change: bool| AnswerRequest {
        document_id: reference.blob_id.clone(),
        thread: "main".into(),
        event_id: "25".into(),
        revision: change.then(|| "0".to_owned()),
        interaction: change.then(|| Interaction::Change {
            id: "n".into(),
            value: json!(3),
        }),
    };
    files.server.abort();
    assert!(Arc::ptr_eq(
        &prepared,
        &session
            .load(&files.client, reference.blob_id.clone())
            .await?
    ));
    let initial = session
        .transition::<AnswerError>(prepared.clone(), request(false), async { Ok(None) })
        .await?;
    assert_eq!(initial.view.elements[1]["value"], "24");
    assert!(initial.saved.is_none());
    // Hold the first transition through persistence. Only this occurrence
    // waits for the writer. A second presentation of the same blob is free.
    let mut other = request(false);
    other.event_id = "26".into();
    let waiting =
        session.transition::<AnswerError>(prepared.clone(), request(true), async { Ok(None) });
    tokio::pin!(waiting);
    tokio::select! {
        result = session.transition::<AnswerError>(prepared.clone(), other, async { Ok(None) }) => {
            assert_eq!(result?.view.revision, "0");
        },
        _ = &mut waiting => return Err("concurrent write to the same occurrence".into()),
        () = tokio::time::sleep(std::time::Duration::from_secs(2)) => return Err("session-wide write lock".into()),
    }
    drop(initial);
    let updated = waiting.await?;
    assert_eq!(updated.view.elements[1]["value"], "36");
    assert_eq!(updated.view.revision, "1");
    let saved = updated.saved.clone();
    drop(updated);
    assert!(matches!(
        session
            .transition::<AnswerError>(prepared.clone(), request(true), async { Ok(saved.clone()) })
            .await,
        Err(AnswerError::Stale)
    ));
    let restored = session
        .transition::<AnswerError>(prepared, request(false), async { Ok(saved) })
        .await?;
    assert_eq!(restored.view.elements[1]["value"], "36");
    assert!(
        AnswerSession::default()
            .cached(&reference.blob_id)
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn syntax_is_checked_without_execution_and_downloads_enforce_content_identity() -> TestResult
{
    let files = Files::start().await?;
    let args = |code: &str| json!({"layout":"<Text>Hello</Text>","program":code});
    assert!(compose(&files.client, args("return {:}")).await.is_err());
    assert!(files.store.lock().await.is_empty());
    let reference = compose(&files.client, args("throw new Error('client only');")).await?;
    let doc = files
        .client
        .blobs()
        .download_presentation(&reference)
        .await?;
    let session = AnswerSession::default();
    let prepared = session
        .load(&files.client, reference.blob_id.clone())
        .await?;
    assert!(matches!(
        prepared.interact(None, None),
        Err(AnswerError::Computation)
    ));
    files.store.lock().await.insert(
        doc.assets[0].to_string(),
        ("text/javascript".into(), Bytes::from_static(b"return {};")),
    );
    assert!(
        AnswerSession::default()
            .load(&files.client, reference.blob_id.clone())
            .await
            .is_err()
    );
    files
        .store
        .lock()
        .await
        .remove(&reference.blob_id.to_string());
    assert!(
        AnswerSession::default()
            .load(&files.client, reference.blob_id)
            .await
            .is_err()
    );
    Ok(())
}
