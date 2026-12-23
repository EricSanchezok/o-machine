// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Exercise redirects through the extension's configured client, including the
//! authenticated session established after a rejected discovery.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, post};
use axum::{Json, extract::State};
use kernel::KernelConfig;
use om_ext_mcp::{McpControlClient as _, McpSecretUpdate, McpServerState};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::net::TcpListener;

use super::{
    ExtensionHarness, ScriptedOracle, TestResult, discover_result_2026, http_server_spec,
    json_rpc_ok,
};

#[tokio::test]
async fn redirects_preserve_post_and_never_leave_the_configured_origin() -> TestResult {
    let other = TcpListener::bind("127.0.0.1:0").await?;
    let foreign = format!("http://{}/other", other.local_addr()?);
    let blocked_hits = Arc::new(AtomicUsize::new(0));
    let unexpected = any(|State(hits): State<Arc<AtomicUsize>>| async move {
        hits.fetch_add(1, Ordering::SeqCst);
        StatusCode::BAD_REQUEST
    })
    .with_state(blocked_hits.clone());
    let sink = Router::new().route("/other", unexpected.clone());
    let other_task = tokio::spawn(async move { axum::serve(other, sink).await });

    let session_redirects = Arc::new(AtomicUsize::new(0));
    let destination = Redirect::temporary(&foreign);
    let app = Router::new()
        .route("/other", unexpected)
        .route("/cross", post(async move || destination))
        .route("/rewrite", post(async || Redirect::to("/other")))
        .route("/start", post(async || Redirect::temporary("/moved")))
        .route("/moved", post(async || Redirect::permanent("/mcp")))
        .route("/mcp", post(modern))
        .route(
            "/legacy",
            post(legacy).with_state(CatalogRedirect {
                location: foreign,
                hits: session_redirects.clone(),
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let dir = tempdir()?;
    let harness = ExtensionHarness::start(
        dir.path(),
        Arc::new(ScriptedOracle::new(vec![])),
        KernelConfig::default(),
    )
    .await?;
    for route in ["start", "cross", "rewrite", "legacy"] {
        let mut headers = BTreeMap::from([("X-API-Key".to_owned(), "test-value".to_owned())]);
        if route != "legacy" {
            headers.insert("Authorization".to_owned(), "Bearer fixture".to_owned());
        }
        let spec = http_server_spec(route, format!("{origin}/{route}"), None);
        let mut update = McpSecretUpdate::default();
        update.secret_headers = Some(headers);
        let put = harness.admin.mcp_put(&spec, &update).await?;
        assert_eq!(blocked_hits.load(Ordering::SeqCst), 0, "{route}");
        assert_eq!(
            put.server.state == McpServerState::Ready,
            route == "start",
            "{route}: {:?}",
            put.server.last_error
        );
        harness.admin.mcp_delete(route).await?;
    }
    assert_eq!(session_redirects.load(Ordering::SeqCst), 1);
    harness.shutdown().await;
    server.abort();
    other_task.abort();
    Ok(())
}

async fn modern(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if headers.get("x-api-key").is_none_or(|v| v != "test-value") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let id = &body["id"];
    match body["method"].as_str() {
        Some("server/discover") => {
            json_rpc_ok(id, &discover_result_2026("redirect", "test server"))
        }
        Some("tools/list") => json_rpc_ok(id, &json!({"resultType": "complete", "tools": []})),
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

#[derive(Clone)]
struct CatalogRedirect {
    location: String,
    hits: Arc<AtomicUsize>,
}

async fn legacy(
    State(redirect): State<CatalogRedirect>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    match body["method"].as_str() {
        Some("server/discover") => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        Some("initialize") => {
            let mut response = json_rpc_ok(
                &body["id"],
                &json!({
                    "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                    "serverInfo": {"name": "legacy", "version": "1"}
                }),
            );
            response
                .headers_mut()
                .insert("mcp-session-id", HeaderValue::from_static("test-session"));
            response
        }
        Some("tools/list") if headers.contains_key("mcp-session-id") => {
            redirect.hits.fetch_add(1, Ordering::SeqCst);
            Redirect::permanent(&redirect.location).into_response()
        }
        _ => StatusCode::ACCEPTED.into_response(),
    }
}
