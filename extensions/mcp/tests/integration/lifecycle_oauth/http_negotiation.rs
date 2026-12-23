// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use kernel::KernelConfig;
use om_ext_mcp::{McpControlClient as _, McpSecretUpdate, McpServerState, McpServerSummary};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::net::TcpListener;

use super::{ExtensionHarness, ScriptedOracle, TestResult, http_server_spec, json_rpc_ok};

#[derive(Clone, Copy, Debug)]
enum Gateway {
    Legacy(StatusCode),
    Busy,
    Slow,
    Unauthorized,
    ModernRejection,
    InitFailure(StatusCode),
    CatalogFailure,
}

#[derive(Clone)]
struct Endpoint {
    gateway: Gateway,
    methods: Arc<Mutex<Vec<String>>>,
    static_auth: bool,
}

async fn respond(
    State(endpoint): State<Endpoint>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let method = body["method"].as_str().unwrap_or_default();
    endpoint
        .methods
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(method.to_owned());
    if endpoint.static_auth
        && headers
            .get(header::AUTHORIZATION)
            .is_none_or(|value| value != "Bearer fixture")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if matches!(endpoint.gateway, Gateway::Slow)
        && matches!(method, "server/discover" | "initialize")
    {
        tokio::time::sleep(Duration::from_millis(650)).await;
    }
    let id = &body["id"];
    match method {
        "server/discover" => match endpoint.gateway {
            Gateway::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer realm=\"test\"")],
            ).into_response(),
            Gateway::Busy => (StatusCode::INTERNAL_SERVER_ERROR, [(header::RETRY_AFTER, "120")]).into_response(),
            Gateway::ModernRejection => (StatusCode::BAD_REQUEST, Json(json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32022, "message": "Unsupported version", "data": {"supported": ["2099-12-31"]}}
            }))).into_response(),
            Gateway::Legacy(StatusCode::INTERNAL_SERVER_ERROR) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"message": "Unknown request", "status": 500})),
            ).into_response(),
            Gateway::Legacy(status) => (status, "Gateway exception").into_response(),
            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        "initialize" => {
            if let Gateway::InitFailure(status) = endpoint.gateway {
                return (status, [(header::WWW_AUTHENTICATE, "Bearer realm=\"test\"")]).into_response();
            }
            if body["params"]["protocolVersion"] != "2025-11-25" {
                return StatusCode::BAD_REQUEST.into_response();
            }
            json_rpc_ok(id, &json!({
                "protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                "serverInfo": {"name": "gateway", "version": "1.0"}
            }))
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            if matches!(endpoint.gateway, Gateway::CatalogFailure) {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            if headers.get("mcp-protocol-version").is_none_or(|version| version != "2025-06-18") {
                return StatusCode::BAD_REQUEST.into_response();
            }
            json_rpc_ok(id, &json!({"tools": [{"name": "lookup", "inputSchema": {"type": "object"}}]}))
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn negotiate(
    gateway: Gateway,
    static_auth: bool,
) -> Result<(McpServerSummary, Vec<String>), Box<dyn std::error::Error>> {
    let methods = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/mcp", post(respond))
        .with_state(Endpoint {
            gateway,
            methods: methods.clone(),
            static_auth,
        });
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/mcp", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let dir = tempdir()?;
    let harness = ExtensionHarness::start_with_handshake_timeout(
        dir.path(),
        Arc::new(ScriptedOracle::new(vec![])),
        KernelConfig::default(),
        matches!(gateway, Gateway::Slow).then_some(Duration::from_secs(1)),
    )
    .await?;
    let mut secrets = McpSecretUpdate::default();
    if static_auth {
        secrets.secret_headers = Some(BTreeMap::from([(
            "Authorization".to_owned(),
            "Bearer fixture".to_owned(),
        )]));
    }
    let spec = http_server_spec("gateway", url, None);
    let put = harness.admin.mcp_put(&spec, &secrets).await;
    harness.shutdown().await;
    server.abort();
    let _ = server.await;
    let observed = methods
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Ok((put?.server, observed))
}

#[tokio::test]
async fn discovery_rejection_negotiates_legacy_once_with_the_same_credentials() -> TestResult {
    for (status, static_auth) in [
        (StatusCode::INTERNAL_SERVER_ERROR, true),
        (StatusCode::NOT_IMPLEMENTED, false),
    ] {
        let (summary, methods) = negotiate(Gateway::Legacy(status), static_auth).await?;
        assert_eq!(
            summary.state,
            McpServerState::Ready,
            "{methods:?} {:?}",
            summary.last_error
        );
        assert_eq!(summary.tools_count, 1);
        assert_eq!(summary.consecutive_failures, 0);
        assert_eq!(
            methods,
            [
                "server/discover",
                "initialize",
                "notifications/initialized",
                "tools/list"
            ]
        );
    }
    Ok(())
}

#[tokio::test]
async fn negotiation_preserves_backpressure_and_modern_errors() -> TestResult {
    let (auth, methods) = negotiate(Gateway::Unauthorized, true).await?;
    assert_eq!(methods, ["server/discover"]);
    assert_eq!(auth.state, McpServerState::NeedsAuth);

    for gateway in [
        Gateway::Busy,
        Gateway::Legacy(StatusCode::TOO_MANY_REQUESTS),
        Gateway::Legacy(StatusCode::SERVICE_UNAVAILABLE),
        Gateway::ModernRejection,
    ] {
        let (summary, methods) = negotiate(gateway, false).await?;
        assert_eq!(methods, ["server/discover"], "{gateway:?}");
        assert_eq!(summary.state, McpServerState::Degraded);
        assert_eq!(summary.consecutive_failures, 1);
    }
    Ok(())
}

#[tokio::test]
async fn failed_legacy_handshake_or_catalog_is_never_replayed() -> TestResult {
    let (auth, methods) = negotiate(Gateway::InitFailure(StatusCode::UNAUTHORIZED), true).await?;
    assert_eq!(methods, ["server/discover", "initialize"]);
    assert_eq!(auth.state, McpServerState::NeedsAuth);

    let (failed, methods) = negotiate(
        Gateway::InitFailure(StatusCode::INTERNAL_SERVER_ERROR),
        false,
    )
    .await?;
    assert_eq!(methods, ["server/discover", "initialize"]);
    assert_eq!(failed.state, McpServerState::Degraded);
    assert_eq!(failed.consecutive_failures, 1);
    let reason = failed.last_error.unwrap_or_default();
    assert!(
        reason.contains("server/discover") && reason.contains("initialize"),
        "{reason}"
    );

    let (catalog, methods) = negotiate(Gateway::CatalogFailure, true).await?;
    assert_eq!(
        methods,
        [
            "server/discover",
            "initialize",
            "notifications/initialized",
            "tools/list"
        ]
    );
    assert_eq!(catalog.state, McpServerState::Degraded);
    assert_eq!(catalog.tools_count, 0);
    Ok(())
}

#[tokio::test]
async fn both_protocols_share_one_handshake_timeout() -> TestResult {
    let (summary, methods) = negotiate(Gateway::Slow, false).await?;
    assert_eq!(methods, ["server/discover", "initialize"]);
    assert_eq!(summary.state, McpServerState::Degraded);
    assert!(
        summary
            .last_error
            .is_some_and(|error| error.contains("timed out"))
    );
    Ok(())
}
