// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for MCP `2026-07-28` / `2025-11-25` lifecycle negotiation,
//! deferred 401/403 runtime and discovery auth handling, per-tool PRM scope preservation,
//! 403 `insufficient_scope` step-up union, public PKCE restart/refresh/`client_id` rotation,
//! and Google `accounts.google.com` offline refresh URL augmentation.

mod http_negotiation;
mod http_redirects;

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::extract::{Form, OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kernel::KernelConfig;
use kernel::store::{BotStatus, Timeline};
use om_ext_mcp::{
    McpAuthBeginRequest, McpAuthCompleteRequest, McpControlClient as _, McpOAuthPatch,
    McpOAuthSpec, McpPinPolicy, McpSecretUpdate, McpServerPatchRequest, McpServerSpec,
    McpServerState, McpTransportPatch, McpTransportSpec, PatchValue,
};
use proto::ExtensionConfigSnapshot;
use proto::capability::{AgentExposure, CapabilityCall};
use proto::event::EventKind;
use sdk::{CancelToken, ExtensionHandler as _};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::Notify;

use super::{
    ExtensionHarness, ScriptedOracle, TestResult, wait_bot_settled, wait_for_capability, wait_until,
};

fn http_server_spec(name: &str, url: String, oauth: Option<McpOAuthSpec>) -> McpServerSpec {
    McpServerSpec {
        name: name.to_owned(),
        enabled: true,
        transport: McpTransportSpec::Http {
            url,
            headers: BTreeMap::new(),
            oauth,
            allow_private_oauth_addresses: false,
        },
        exposure: AgentExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: false,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Off,
        request_timeout_secs: None,
        tool_effects: BTreeMap::new(),
    }
}

fn json_rpc_ok(id: &Value, result: &Value) -> Response {
    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )],
        Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        })),
    )
        .into_response()
}

fn discover_result_2026(name: &str, instructions: &str) -> Value {
    json!({
        "resultType": "complete",
        "supportedVersions": ["2026-07-28"],
        "capabilities": { "tools": {} },
        "instructions": instructions,
        "ttlMs": 0,
        "cacheScope": "private",
        "_meta": {
            "io.modelcontextprotocol/serverInfo": {
                "name": name,
                "version": "1.0.0"
            }
        }
    })
}

fn parse_auth_url_params(
    authorize_url: &str,
) -> Result<HashMap<String, String>, Box<dyn std::error::Error>> {
    let parsed = url::Url::parse(authorize_url)?;
    Ok(parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect())
}

fn verify_pkce_s256(verifier: &str, expected_challenge: &str) -> bool {
    let computed = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    computed == expected_challenge
}

fn build_callback_url(redirect_uri: &str, code: &str, state: &str, issuer: &str) -> String {
    format!(
        "{redirect_uri}?code={code}&state={state}&iss={}",
        url::form_urlencoded::byte_serialize(issuer.as_bytes()).collect::<String>()
    )
}

async fn run_bot_and_collect_results(
    h: &ExtensionHarness,
    name: &str,
) -> Result<HashMap<String, (bool, Vec<String>)>, Box<dyn std::error::Error>> {
    let spawn_payload = h
        .admin
        .control_ok(
            "bot.spawn",
            json!({
                "name": name,
                "role": "tester",
                "parts": [{ "type": "text", "text": "run" }]
            }),
        )
        .await?;
    let bot_id = proto::BotId::new(
        spawn_payload["bot"]["id"]
            .as_str()
            .ok_or("missing bot id")?,
    )?;
    assert_eq!(wait_bot_settled(&h.bundle, &bot_id).await?, BotStatus::Idle);
    let events = h
        .bundle
        .events
        .list_since(Timeline::Bot(bot_id.as_str()), 0, 100)
        .await?;
    let mut results = HashMap::new();
    for ev in events {
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } = ev.kind
        {
            let texts: Vec<String> = parts
                .iter()
                .filter_map(|p| p.as_text().map(str::to_owned))
                .collect();
            results.insert(call_id, (is_error, texts));
        }
    }
    Ok(results)
}

// ---------------------------------------------------------------------------
// 1. 2026-07-28-only HTTP server + deferred 401 per-tool PRM + contentless results
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Mock2026State {
    base_url: Arc<RwLock<String>>,
    initialize_calls: Arc<AtomicUsize>,
    discover_calls: Arc<AtomicUsize>,
    server_prm_hits: Arc<AtomicUsize>,
    tool_prm_hits: Arc<AtomicUsize>,
    issued_codes: Arc<RwLock<HashMap<String, String>>>,
    valid_token: Arc<RwLock<Option<String>>>,
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn protocol_2026_only_discover_deferred_401_per_tool_prm_and_contentless_results()
-> TestResult {
    let dir = tempdir()?;
    let state = Mock2026State::default();
    let ct = CancelToken::new();

    let app = Router::new()
        .route("/mcp/v1", post(handle_2026_mcp))
        .route(
            "/.well-known/oauth-protected-resource/mcp/v1",
            get(handle_2026_server_prm),
        )
        .route(
            "/.well-known/oauth-protected-resource/list_events",
            get(handle_2026_tool_prm),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(handle_2026_as_meta),
        )
        .route("/register", post(handle_2026_dcr))
        .route("/token", post(handle_2026_token))
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let base_url = format!("http://{addr}");
    *state
        .base_url
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = base_url.clone();
    let shutdown_ct = ct.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { shutdown_ct.cancelled().await })
            .await;
    });

    let oracle = Arc::new(ScriptedOracle::new(vec![
        // Bot 1: unauthenticated call triggers deferred 401 with per-tool PRM
        vec![CapabilityCall::new(
            "c_unauth",
            "ext_mcp_gcal__list_events",
            json!({}),
        )],
        vec![],
        // Bot 2: authenticated calls covering normal text + contentless TaskAckResult + _meta-only CustomResult
        vec![
            CapabilityCall::new("c_ok", "ext_mcp_gcal__list_events", json!({})),
            CapabilityCall::new("c_ack", "ext_mcp_gcal__ack_tool", json!({})),
            CapabilityCall::new("c_meta", "ext_mcp_gcal__meta_tool", json!({})),
        ],
        vec![],
    ]));
    let h = ExtensionHarness::start(dir.path(), oracle, KernelConfig::default()).await?;

    // 1. Add 2026-07-28-only server (rejects legacy initialize with -32601).
    let spec = http_server_spec("gcal", format!("{base_url}/mcp/v1"), None);
    let put = h.admin.mcp_put(&spec, &McpSecretUpdate::default()).await?;
    assert_eq!(put.server.state, McpServerState::Ready);
    assert_eq!(put.server.tools_count, 3);
    assert_eq!(state.discover_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        state.initialize_calls.load(Ordering::SeqCst),
        0,
        "2026-07-28 server must never receive legacy initialize"
    );
    let detail = h.admin.mcp_get("gcal").await?;
    assert_eq!(detail.server_info.as_deref(), Some("google-mock 1.0.0"));
    wait_for_capability(&h.kernel, "ext_mcp_gcal__list_events", true).await?;

    // 2. Unauthenticated tools/call hits deferred 401 -> clean Agent-Native [unauthorized],
    //    server transitions Ready -> NeedsAuth and unmounts dead tools.
    let res1 = run_bot_and_collect_results(&h, "bot_deferred_401").await?;
    let (is_err, texts) = res1.get("c_unauth").ok_or("missing c_unauth result")?;
    assert!(*is_err, "unauthenticated call must return error");
    let err_text = texts.first().map(String::as_str).unwrap_or_default();
    assert!(
        err_text.starts_with("[unauthorized]"),
        "expected [unauthorized] capability error, got: {err_text}"
    );
    assert!(
        err_text.contains("do not retry"),
        "expected non-looping guidance, got: {err_text}"
    );
    for forbidden in ["401", "ServiceError", "TransportSend", "om mcp auth"] {
        assert!(
            !err_text.contains(forbidden),
            "model-facing error must not leak '{forbidden}': {err_text}"
        );
    }

    wait_until(
        Duration::from_secs(5),
        "gcal transition to NeedsAuth after deferred 401",
        || async {
            h.admin
                .mcp_get("gcal")
                .await
                .is_ok_and(|d| d.summary.state == McpServerState::NeedsAuth)
        },
    )
    .await?;
    wait_for_capability(&h.kernel, "ext_mcp_gcal__list_events", false).await?;

    let status = h.admin.mcp_status().await?;
    assert_eq!(status.counts.needs_auth, 1);
    assert!(
        status
            .attention
            .iter()
            .any(|a| a.server == "gcal" && a.suggested_action == "om mcp auth gcal"),
        "expected gcal attention item in mcp.status: {:?}",
        status.attention
    );

    // 3. `mcp.auth.begin` prefers server-level PRM scopes over narrow per-tool PRM scopes.
    let redirect_uri = "http://127.0.0.1:43211/callback";
    let begin = h
        .admin
        .mcp_auth_begin(&McpAuthBeginRequest {
            name: "gcal".to_owned(),
            redirect_uri: redirect_uri.to_owned(),
            scopes: Vec::new(),
        })
        .await?;
    assert!(
        begin.scopes.contains(&"calendar:read".to_owned())
            && begin.scopes.contains(&"calendar:write".to_owned())
            && begin.scopes.contains(&"calendar:admin".to_owned()),
        "expected full server-level PRM scopes, got: {:?}",
        begin.scopes
    );
    assert!(
        !begin.scopes.contains(&"calendar:narrow".to_owned()),
        "must not narrow scopes to per-tool PRM: {:?}",
        begin.scopes
    );
    assert!(state.server_prm_hits.load(Ordering::SeqCst) >= 1);
    assert_eq!(state.tool_prm_hits.load(Ordering::SeqCst), 0);

    let params = parse_auth_url_params(&begin.authorize_url)?;
    let state_param = params.get("state").ok_or("missing state")?.clone();
    let challenge = params
        .get("code_challenge")
        .ok_or("missing code_challenge")?
        .clone();
    state
        .issued_codes
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert("code_2026".to_owned(), challenge);

    let completed = h
        .admin
        .mcp_auth_complete(&McpAuthCompleteRequest {
            name: "gcal".to_owned(),
            auth_id: begin.auth_id,
            callback_url: build_callback_url(redirect_uri, "code_2026", &state_param, &base_url),
        })
        .await?;
    assert_eq!(completed.server.state, McpServerState::Ready);
    assert!(completed.server.has_oauth_tokens);
    wait_for_capability(&h.kernel, "ext_mcp_gcal__list_events", true).await?;

    // 4. Authenticated tools/call + contentless 2026-07-28 TaskAckResult and _meta-only CustomResult succeed.
    let res2 = run_bot_and_collect_results(&h, "bot_authed_2026").await?;
    let (ok_err, ok_texts) = res2.get("c_ok").ok_or("missing c_ok")?;
    assert!(!*ok_err, "authenticated list_events failed: {ok_texts:?}");
    assert_eq!(ok_texts.first().map(String::as_str), Some("events:ok"));

    let (ack_err, ack_texts) = res2.get("c_ack").ok_or("missing c_ack")?;
    assert!(!*ack_err, "TaskAckResult tool call failed: {ack_texts:?}");

    let (meta_err, meta_texts) = res2.get("c_meta").ok_or("missing c_meta")?;
    assert!(!*meta_err, "_meta-only tool call failed: {meta_texts:?}");

    h.shutdown().await;
    ct.cancel();
    Ok(())
}

#[allow(clippy::too_many_lines)]
async fn handle_2026_mcp(
    State(st): State<Mock2026State>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let method = body["method"].as_str().unwrap_or_default();
    let id = &body["id"];
    match method {
        "initialize" => {
            st.initialize_calls.fetch_add(1, Ordering::SeqCst);
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": "Method not supported" }
                })),
            )
                .into_response()
        }
        "server/discover" => {
            st.discover_calls.fetch_add(1, Ordering::SeqCst);
            let proto = headers
                .get("mcp-protocol-version")
                .and_then(|v| v.to_str().ok());
            if proto != Some("2026-07-28") {
                return (StatusCode::BAD_REQUEST, "missing 2026-07-28 header").into_response();
            }
            json_rpc_ok(
                id,
                &discover_result_2026("google-mock", "Use list_events carefully."),
            )
        }
        "tools/list" => json_rpc_ok(
            id,
            &json!({
                "resultType": "complete",
                "tools": [
                    {
                        "name": "list_events",
                        "description": "Lists calendar events",
                        "inputSchema": { "type": "object", "properties": {} }
                    },
                    {
                        "name": "ack_tool",
                        "description": "Returns contentless TaskAckResult",
                        "inputSchema": { "type": "object", "properties": {} }
                    },
                    {
                        "name": "meta_tool",
                        "description": "Returns contentless _meta-only CustomResult",
                        "inputSchema": { "type": "object", "properties": {} }
                    }
                ]
            }),
        ),
        "tools/call" => {
            let expected = st
                .valid_token
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let authed = expected.as_deref().is_some_and(|tok| {
                headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    == Some(&format!("Bearer {tok}"))
            });
            if !authed {
                let base = st
                    .base_url
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                let challenge = format!(
                    "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/list_events\""
                );
                return Response::builder()
                    .status(StatusCode::UNAUTHORIZED)
                    .header("www-authenticate", challenge)
                    .body(axum::body::Body::empty())
                    .unwrap_or_else(|_| StatusCode::UNAUTHORIZED.into_response());
            }
            match body["params"]["name"].as_str().unwrap_or_default() {
                "list_events" => json_rpc_ok(
                    id,
                    &json!({
                        "resultType": "complete",
                        "content": [{ "type": "text", "text": "events:ok" }]
                    }),
                ),
                "ack_tool" => json_rpc_ok(id, &json!({ "resultType": "complete" })),
                "meta_tool" => json_rpc_ok(id, &json!({ "_meta": { "trace_id": "t-1" } })),
                other => (
                    StatusCode::OK,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32602, "message": format!("unknown tool {other}") }
                    })),
                )
                    .into_response(),
            }
        }
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

async fn handle_2026_server_prm(State(st): State<Mock2026State>) -> Json<Value> {
    st.server_prm_hits.fetch_add(1, Ordering::SeqCst);
    let base = st
        .base_url
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Json(json!({
        "resource": format!("{base}/mcp/v1"),
        "authorization_servers": [base],
        "scopes_supported": ["calendar:read", "calendar:write", "calendar:admin"]
    }))
}

async fn handle_2026_tool_prm(State(st): State<Mock2026State>) -> Json<Value> {
    st.tool_prm_hits.fetch_add(1, Ordering::SeqCst);
    let base = st
        .base_url
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Json(json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base],
        "scopes_supported": ["calendar:narrow"]
    }))
}

async fn handle_2026_as_meta(State(st): State<Mock2026State>) -> Json<Value> {
    let base = st
        .base_url
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "registration_endpoint": format!("{base}/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true
    }))
}

async fn handle_2026_dcr(Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    let redirect = body["redirect_uris"][0]
        .as_str()
        .unwrap_or("http://127.0.0.1/callback");
    (
        StatusCode::CREATED,
        Json(json!({
            "client_id": "dcr_2026_client",
            "redirect_uris": [redirect],
            "token_endpoint_auth_method": "none"
        })),
    )
}

async fn handle_2026_token(
    State(st): State<Mock2026State>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(code) = form.get("code") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(verifier) = form.get("code_verifier") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let expected = st
        .issued_codes
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(code);
    let Some(expected_challenge) = expected else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !verify_pkce_s256(verifier, &expected_challenge) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let tok = "tok_2026_valid".to_owned();
    *st.valid_token
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tok.clone());
    Json(json!({
        "access_token": tok,
        "token_type": "Bearer",
        "expires_in": 3600,
        "refresh_token": "rt_2026_1",
        "scope": "calendar:read calendar:write calendar:admin"
    }))
    .into_response()
}

// ---------------------------------------------------------------------------
// 2. Legacy 2025-11-25-only HTTP server (Exa -32000 + id:null fallback & session reinit)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct MockLegacy2025State {
    reject_discovery_http: bool,
    discover_calls: Arc<AtomicUsize>,
    initialize_calls: Arc<AtomicUsize>,
    seen_init_versions: Arc<RwLock<Vec<String>>>,
    expire_once: Arc<AtomicBool>,
}

#[tokio::test]
async fn legacy_2025_only_server_falls_back_from_discover_and_reinits_expired_session() -> TestResult
{
    check_expired_legacy_session(MockLegacy2025State::default()).await
}

#[tokio::test]
async fn legacy_session_recovers_from_expiry_after_http_discovery_failure() -> TestResult {
    check_expired_legacy_session(MockLegacy2025State {
        reject_discovery_http: true,
        ..MockLegacy2025State::default()
    })
    .await
}

async fn check_expired_legacy_session(state: MockLegacy2025State) -> TestResult {
    let dir = tempdir()?;
    let ct = CancelToken::new();

    let app = Router::new()
        .route("/mcp", post(handle_legacy_2025_mcp))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let url = format!("http://{addr}/mcp");
    let shutdown_ct = ct.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { shutdown_ct.cancelled().await })
            .await;
    });

    let oracle = Arc::new(ScriptedOracle::new(vec![
        vec![CapabilityCall::new(
            "c_first",
            "ext_mcp_exa__search_exa",
            json!({}),
        )],
        vec![],
        vec![CapabilityCall::new(
            "c_reinit",
            "ext_mcp_exa__search_exa",
            json!({}),
        )],
        vec![],
    ]));
    let h = ExtensionHarness::start(dir.path(), oracle, KernelConfig::default()).await?;

    let spec = http_server_spec("exa", url, None);
    let put = h.admin.mcp_put(&spec, &McpSecretUpdate::default()).await?;
    assert_eq!(put.server.state, McpServerState::Ready);
    assert_eq!(put.server.tools_count, 1);
    assert_eq!(state.discover_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.initialize_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *state
            .seen_init_versions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec!["2025-11-25".to_owned()]
    );
    wait_for_capability(&h.kernel, "ext_mcp_exa__search_exa", true).await?;

    // Call 1 succeeds on initial legacy session `sess-1`.
    let res1 = run_bot_and_collect_results(&h, "bot_exa_1").await?;
    let (err1, texts1) = res1.get("c_first").ok_or("missing c_first")?;
    assert!(!*err1, "legacy call 1 failed: {texts1:?}");
    assert_eq!(texts1.first().map(String::as_str), Some("exa:sess-1"));

    // Expire `sess-1` (HTTP 404) -> `reinit_on_expired_session(true)` transparently re-initializes `sess-2`.
    state.expire_once.store(true, Ordering::SeqCst);
    let res2 = run_bot_and_collect_results(&h, "bot_exa_2").await?;
    let (err2, texts2) = res2.get("c_reinit").ok_or("missing c_reinit")?;
    assert!(!*err2, "reinit call 2 failed: {texts2:?}");
    assert_eq!(texts2.first().map(String::as_str), Some("exa:sess-2"));
    assert_eq!(state.initialize_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        *state
            .seen_init_versions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec!["2025-11-25".to_owned(), "2025-11-25".to_owned()]
    );

    h.shutdown().await;
    ct.cancel();
    Ok(())
}

async fn handle_legacy_2025_mcp(
    State(st): State<MockLegacy2025State>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let method = body["method"].as_str().unwrap_or_default();
    let id = &body["id"];
    match method {
        "server/discover" => {
            st.discover_calls.fetch_add(1, Ordering::SeqCst);
            if st.reject_discovery_http {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            (
                StatusCode::BAD_REQUEST,
                [(
                    axum::http::header::CONTENT_TYPE,
                    "application/json; charset=utf-8",
                )],
                Json(json!({
                    "jsonrpc": "2.0",
                    "error": {
                        "code": -32000,
                        "message": "Bad Request: Unsupported protocol version: 2026-07-28"
                    },
                    "id": null
                })),
            )
                .into_response()
        }
        "initialize" => {
            let session_number = st.initialize_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let ver = body["params"]["protocolVersion"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            st.seen_init_versions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(ver.clone());
            if ver != "2025-11-25" {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32602, "message": format!("unexpected protocolVersion {ver}") }
                    })),
                )
                    .into_response();
            }
            (
                [("mcp-session-id", format!("sess-{session_number}"))],
                json_rpc_ok(
                    id,
                    &json!({
                        "protocolVersion": "2025-11-25",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "exa-legacy", "version": "0.9.0" }
                    }),
                ),
            )
                .into_response()
        }
        "tools/list" => json_rpc_ok(
            id,
            &json!({
                "tools": [{
                    "name": "search_exa",
                    "description": "Legacy Exa web search",
                    "inputSchema": { "type": "object", "properties": {} }
                }]
            }),
        ),
        "tools/call" => {
            if st.expire_once.swap(false, Ordering::SeqCst) {
                return StatusCode::NOT_FOUND.into_response();
            }
            let sid = headers
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("none");
            json_rpc_ok(
                id,
                &json!({
                    "content": [{ "type": "text", "text": format!("exa:{sid}") }]
                }),
            )
        }
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

// ---------------------------------------------------------------------------
// 3. Immediate 401/403 on server/discover & deferred 401 on tools/list -> NeedsAuth (never CircuitOpen)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn immediate_401_403_and_deferred_list_tools_401_transition_to_needs_auth_not_circuit_open()
-> TestResult {
    let dir = tempdir()?;
    let ct = CancelToken::new();

    let app = Router::new()
        .route("/mcp-immediate-401", post(handle_immediate_401))
        .route("/mcp-immediate-403", post(handle_immediate_403))
        .route("/mcp-list-401", post(handle_list_tools_401));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let base = format!("http://{addr}");
    let shutdown_ct = ct.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { shutdown_ct.cancelled().await })
            .await;
    });

    let oracle = Arc::new(ScriptedOracle::new(Vec::new()));
    let h = ExtensionHarness::start(dir.path(), oracle, KernelConfig::default()).await?;

    // Set circuit_breaker_threshold = 1 so any transient misclassification would immediately trip CircuitOpen.
    let mut cfg_snap = ExtensionConfigSnapshot::default();
    cfg_snap.revision = 1;
    cfg_snap.values = BTreeMap::from([("circuit_breaker_threshold".to_owned(), json!(1))]);
    h.manager.on_config_changed(Arc::new(cfg_snap)).await;

    for (name, path) in [
        ("notion_401", "/mcp-immediate-401"),
        ("scope_403", "/mcp-immediate-403"),
        ("list_401", "/mcp-list-401"),
    ] {
        let spec = http_server_spec(name, format!("{base}{path}"), None);
        let put = h.admin.mcp_put(&spec, &McpSecretUpdate::default()).await?;
        assert_eq!(
            put.server.state,
            McpServerState::NeedsAuth,
            "server '{name}' must enter NeedsAuth (never CircuitOpen), last_error={:?}",
            put.server.last_error
        );
        assert_eq!(put.server.tools_count, 0);
    }

    let status = h.admin.mcp_status().await?;
    assert_eq!(status.counts.needs_auth, 3);
    assert_eq!(status.counts.circuit_open, 0);
    assert_eq!(status.attention.len(), 3);

    h.shutdown().await;
    ct.cancel();
    Ok(())
}

async fn handle_immediate_401() -> Response {
    Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        .header(
            "www-authenticate",
            "Bearer realm=\"OAuth\", scope=\"default\"",
        )
        .body(axum::body::Body::empty())
        .unwrap_or_else(|_| StatusCode::UNAUTHORIZED.into_response())
}

async fn handle_immediate_403() -> Response {
    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header(
            "www-authenticate",
            "Bearer error=\"insufficient_scope\", scope=\"mcp:admin\"",
        )
        .body(axum::body::Body::empty())
        .unwrap_or_else(|_| StatusCode::FORBIDDEN.into_response())
}

async fn handle_list_tools_401(Json(body): Json<Value>) -> Response {
    let method = body["method"].as_str().unwrap_or_default();
    let id = &body["id"];
    match method {
        "server/discover" => json_rpc_ok(id, &discover_result_2026("list-401-mock", "Read tools")),
        "tools/list" => Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header("www-authenticate", "Bearer scope=\"mcp:tools\"")
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| StatusCode::UNAUTHORIZED.into_response()),
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

// ---------------------------------------------------------------------------
// 4. Deferred 403 insufficient_scope: retain working tools + union granted_scopes
// ---------------------------------------------------------------------------

type IssuedScopedCodeMap = Arc<RwLock<HashMap<String, (String, Vec<String>)>>>;

#[derive(Clone, Default)]
struct MockStepUpState {
    base_url: Arc<RwLock<String>>,
    issued_codes: IssuedScopedCodeMap,
    token_scopes: Arc<RwLock<HashMap<String, Vec<String>>>>,
    token_seq: Arc<AtomicUsize>,
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn deferred_403_insufficient_scope_retains_working_tools_and_unions_granted_scopes()
-> TestResult {
    let dir = tempdir()?;
    let state = MockStepUpState::default();
    let ct = CancelToken::new();

    let app = Router::new()
        .route("/mcp", post(handle_stepup_mcp))
        .route(
            "/.well-known/oauth-protected-resource",
            get(handle_stepup_prm),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(handle_stepup_as_meta),
        )
        .route("/register", post(handle_2026_dcr))
        .route("/token", post(handle_stepup_token))
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let base_url = format!("http://{addr}");
    *state
        .base_url
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = base_url.clone();
    let shutdown_ct = ct.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { shutdown_ct.cancelled().await })
            .await;
    });

    let oracle = Arc::new(ScriptedOracle::new(vec![
        // Bot 1: write_doc triggers 403 insufficient_scope
        vec![CapabilityCall::new(
            "c_write_denied",
            "ext_mcp_docs__write_doc",
            json!({}),
        )],
        vec![],
        // Bot 2: read_doc MUST still be mounted and working right after 403!
        vec![CapabilityCall::new(
            "c_read_still_ok",
            "ext_mcp_docs__read_doc",
            json!({}),
        )],
        vec![],
        // Bot 3: after step-up auth, BOTH read_doc and write_doc succeed!
        vec![
            CapabilityCall::new("c_read_after", "ext_mcp_docs__read_doc", json!({})),
            CapabilityCall::new("c_write_after", "ext_mcp_docs__write_doc", json!({})),
        ],
        vec![],
        // Bot 4: admin_doc returns HTTP 403 with `Bearer scope="mcp:admin"` (no `error=insufficient_scope`)
        vec![CapabilityCall::new(
            "c_admin_denied",
            "ext_mcp_docs__admin_doc",
            json!({}),
        )],
        vec![],
    ]));
    let h = ExtensionHarness::start(dir.path(), oracle, KernelConfig::default()).await?;

    let spec = http_server_spec("docs", format!("{base_url}/mcp"), None);
    let put = h.admin.mcp_put(&spec, &McpSecretUpdate::default()).await?;
    assert_eq!(put.server.state, McpServerState::NeedsAuth);

    // 1. Initial auth grants only `mcp:read`.
    let redirect_uri = "http://127.0.0.1:43212/callback";
    let begin1 = h
        .admin
        .mcp_auth_begin(&McpAuthBeginRequest {
            name: "docs".to_owned(),
            redirect_uri: redirect_uri.to_owned(),
            scopes: Vec::new(),
        })
        .await?;
    assert_eq!(begin1.scopes, vec!["mcp:read".to_owned()]);
    let p1 = parse_auth_url_params(&begin1.authorize_url)?;
    state
        .issued_codes
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            "code_read".to_owned(),
            (
                p1.get("code_challenge").ok_or("missing challenge")?.clone(),
                begin1.scopes.clone(),
            ),
        );
    let comp1 = h
        .admin
        .mcp_auth_complete(&McpAuthCompleteRequest {
            name: "docs".to_owned(),
            auth_id: begin1.auth_id,
            callback_url: build_callback_url(
                redirect_uri,
                "code_read",
                p1.get("state").ok_or("missing state")?,
                &base_url,
            ),
        })
        .await?;
    assert_eq!(comp1.server.state, McpServerState::Ready);
    assert_eq!(comp1.server.tools_count, 3);
    wait_for_capability(&h.kernel, "ext_mcp_docs__read_doc", true).await?;
    wait_for_capability(&h.kernel, "ext_mcp_docs__write_doc", true).await?;
    wait_for_capability(&h.kernel, "ext_mcp_docs__admin_doc", true).await?;

    // 2. Calling `write_doc` triggers deferred 403 `insufficient_scope`.
    let r1 = run_bot_and_collect_results(&h, "bot_write_403").await?;
    let (write_err, write_texts) = r1.get("c_write_denied").ok_or("missing c_write_denied")?;
    assert!(*write_err);
    let err_msg = write_texts.first().map(String::as_str).unwrap_or_default();
    assert!(
        err_msg.starts_with("[unauthorized]") && err_msg.contains("Additional permissions"),
        "expected clean [unauthorized] additional-permissions error, got: {err_msg}"
    );
    for forbidden in ["403", "ServiceError", "TransportSend", "om mcp auth"] {
        assert!(
            !err_msg.contains(forbidden),
            "model-facing 403 error must not leak '{forbidden}': {err_msg}"
        );
    }

    // 3. Server stays Ready with working read-only tools STILL mounted, while last_error records hint.
    wait_until(
        Duration::from_secs(5),
        "docs last_error updated after 403 insufficient_scope",
        || async {
            h.admin.mcp_get("docs").await.is_ok_and(|d| {
                d.summary
                    .last_error
                    .as_deref()
                    .is_some_and(|e| e.contains("Additional OAuth scope required"))
            })
        },
    )
    .await?;
    let mid = h.admin.mcp_get("docs").await?;
    assert_eq!(mid.summary.state, McpServerState::Ready);
    assert_eq!(mid.summary.tools_count, 3);

    let r2 = run_bot_and_collect_results(&h, "bot_read_kept").await?;
    let (read_err, read_texts) = r2.get("c_read_still_ok").ok_or("missing c_read_still_ok")?;
    assert!(
        !*read_err,
        "read_doc must remain usable after 403 on write_doc: {read_texts:?}"
    );
    assert_eq!(read_texts.first().map(String::as_str), Some("doc:readable"));

    // 4. Step-up `mcp.auth.begin` MUST union previously granted `mcp:read` + newly required `mcp:write`!
    let begin2 = h
        .admin
        .mcp_auth_begin(&McpAuthBeginRequest {
            name: "docs".to_owned(),
            redirect_uri: redirect_uri.to_owned(),
            scopes: Vec::new(),
        })
        .await?;
    assert!(
        begin2.scopes.contains(&"mcp:read".to_owned())
            && begin2.scopes.contains(&"mcp:write".to_owned()),
        "step-up auth must preserve existing mcp:read AND add mcp:write, got: {:?}",
        begin2.scopes
    );
    let p2 = parse_auth_url_params(&begin2.authorize_url)?;
    state
        .issued_codes
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            "code_stepup".to_owned(),
            (
                p2.get("code_challenge")
                    .ok_or("missing challenge2")?
                    .clone(),
                begin2.scopes.clone(),
            ),
        );
    let comp2 = h
        .admin
        .mcp_auth_complete(&McpAuthCompleteRequest {
            name: "docs".to_owned(),
            auth_id: begin2.auth_id,
            callback_url: build_callback_url(
                redirect_uri,
                "code_stepup",
                p2.get("state").ok_or("missing state2")?,
                &base_url,
            ),
        })
        .await?;
    assert_eq!(comp2.server.state, McpServerState::Ready);
    assert_eq!(comp2.server.last_error, None);

    let r3 = run_bot_and_collect_results(&h, "bot_after_stepup").await?;
    let (r_err, r_texts) = r3.get("c_read_after").ok_or("missing c_read_after")?;
    let (w_err, w_texts) = r3.get("c_write_after").ok_or("missing c_write_after")?;
    assert!(!*r_err, "read_doc after step-up failed: {r_texts:?}");
    assert!(!*w_err, "write_doc after step-up failed: {w_texts:?}");
    assert_eq!(r_texts.first().map(String::as_str), Some("doc:readable"));
    assert_eq!(w_texts.first().map(String::as_str), Some("doc:written"));

    // 5. HTTP 403 with `WWW-Authenticate: Bearer scope="mcp:admin"` (omitting `error="insufficient_scope"`)
    //    MUST still be treated as step-up and union `mcp:read`, `mcp:write`, AND `mcp:admin`.
    let r4 = run_bot_and_collect_results(&h, "bot_admin_403_no_error_param").await?;
    let (a_err, _) = r4.get("c_admin_denied").ok_or("missing c_admin_denied")?;
    assert!(*a_err);
    wait_until(
        Duration::from_secs(5),
        "docs last_error updated after error-less 403 challenge",
        || async {
            h.admin.mcp_get("docs").await.is_ok_and(|d| {
                d.summary
                    .last_error
                    .as_deref()
                    .is_some_and(|e| e.contains("Additional OAuth scope required"))
            })
        },
    )
    .await?;
    let begin3 = h
        .admin
        .mcp_auth_begin(&McpAuthBeginRequest {
            name: "docs".to_owned(),
            redirect_uri: redirect_uri.to_owned(),
            scopes: Vec::new(),
        })
        .await?;
    assert!(
        begin3.scopes.contains(&"mcp:read".to_owned())
            && begin3.scopes.contains(&"mcp:write".to_owned())
            && begin3.scopes.contains(&"mcp:admin".to_owned()),
        "error-less 403 step-up must preserve mcp:read + mcp:write and add mcp:admin, got: {:?}",
        begin3.scopes
    );

    h.shutdown().await;
    ct.cancel();
    Ok(())
}

#[allow(clippy::too_many_lines)]
async fn handle_stepup_mcp(
    State(st): State<MockStepUpState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "));
    let scopes = bearer.and_then(|tok| {
        st.token_scopes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(tok)
            .cloned()
    });
    let Some(scopes) = scopes else {
        let base = st
            .base_url
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        return Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(
                "www-authenticate",
                format!(
                    "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\", scope=\"mcp:read\""
                ),
            )
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| StatusCode::UNAUTHORIZED.into_response());
    };

    let method = body["method"].as_str().unwrap_or_default();
    let id = &body["id"];
    match method {
        "server/discover" => json_rpc_ok(id, &discover_result_2026("docs-stepup", "Docs server")),
        "tools/list" => json_rpc_ok(
            id,
            &json!({
                "resultType": "complete",
                "tools": [
                    {
                        "name": "read_doc",
                        "description": "Reads a doc",
                        "inputSchema": { "type": "object", "properties": {} }
                    },
                    {
                        "name": "write_doc",
                        "description": "Writes a doc",
                        "inputSchema": { "type": "object", "properties": {} }
                    },
                    {
                        "name": "admin_doc",
                        "description": "Administers docs (403 without error= param)",
                        "inputSchema": { "type": "object", "properties": {} }
                    }
                ]
            }),
        ),
        "tools/call" => match body["params"]["name"].as_str().unwrap_or_default() {
            "read_doc" => {
                if !scopes.iter().any(|s| s == "mcp:read") {
                    return Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .header(
                            "www-authenticate",
                            "Bearer error=\"insufficient_scope\", scope=\"mcp:read\"",
                        )
                        .body(axum::body::Body::empty())
                        .unwrap_or_else(|_| StatusCode::FORBIDDEN.into_response());
                }
                json_rpc_ok(
                    id,
                    &json!({
                        "resultType": "complete",
                        "content": [{ "type": "text", "text": "doc:readable" }]
                    }),
                )
            }
            "write_doc" => {
                if !scopes.iter().any(|s| s == "mcp:write") {
                    return Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .header(
                            "www-authenticate",
                            "Bearer error=\"insufficient_scope\", scope=\"mcp:write\"",
                        )
                        .body(axum::body::Body::empty())
                        .unwrap_or_else(|_| StatusCode::FORBIDDEN.into_response());
                }
                json_rpc_ok(
                    id,
                    &json!({
                        "resultType": "complete",
                        "content": [{ "type": "text", "text": "doc:written" }]
                    }),
                )
            }
            "admin_doc" => {
                if !scopes.iter().any(|s| s == "mcp:admin") {
                    return Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .header("www-authenticate", "Bearer scope=\"mcp:admin\"")
                        .body(axum::body::Body::empty())
                        .unwrap_or_else(|_| StatusCode::FORBIDDEN.into_response());
                }
                json_rpc_ok(
                    id,
                    &json!({
                        "resultType": "complete",
                        "content": [{ "type": "text", "text": "doc:admin" }]
                    }),
                )
            }
            other => (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32602, "message": format!("unknown tool {other}") }
                })),
            )
                .into_response(),
        },
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

async fn handle_stepup_prm(State(st): State<MockStepUpState>) -> Json<Value> {
    let base = st
        .base_url
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Json(json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base],
        "scopes_supported": ["mcp:read"]
    }))
}

async fn handle_stepup_as_meta(State(st): State<MockStepUpState>) -> Json<Value> {
    let base = st
        .base_url
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "registration_endpoint": format!("{base}/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true
    }))
}

async fn handle_stepup_token(
    State(st): State<MockStepUpState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(code) = form.get("code") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(verifier) = form.get("code_verifier") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let entry = st
        .issued_codes
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(code);
    let Some((expected_challenge, scopes)) = entry else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !verify_pkce_s256(verifier, &expected_challenge) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let n = st.token_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let tok = format!("tok_stepup_{n}");
    st.token_scopes
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(tok.clone(), scopes.clone());
    Json(json!({
        "access_token": tok,
        "token_type": "Bearer",
        "expires_in": 3600,
        "refresh_token": format!("rt_stepup_{n}"),
        "scope": scopes.join(" ")
    }))
    .into_response()
}

// ---------------------------------------------------------------------------
// 5. Public PKCE (`client_secret = None`): Google offline URL, restart + refresh, `client_id` rotation
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct MockPublicPkceState {
    legacy_only: Arc<AtomicBool>,
    authenticated_initializations: Arc<AtomicUsize>,
    authenticated_discoveries: Arc<AtomicUsize>,
    base_url: Arc<RwLock<String>>,
    issued_codes: Arc<RwLock<HashMap<String, (String, String)>>>,
    valid_tokens: Arc<RwLock<Vec<String>>>,
    refresh_calls: Arc<AtomicUsize>,
    saw_basic_auth_header: Arc<AtomicBool>,
    tokens_seen_after_rotation: Arc<RwLock<Vec<String>>>,
    rotation_active: Arc<AtomicBool>,
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn public_pkce_google_offline_url_restart_refresh_and_client_id_rotation() -> TestResult {
    let dir = tempdir()?;
    let state = MockPublicPkceState::default();
    let ct = CancelToken::new();

    let app = Router::new()
        .route("/mcp", post(handle_pkce_mcp))
        .route("/mcp-preset", post(handle_pkce_mcp))
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(handle_pkce_prm),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp-preset",
            get(handle_pkce_preset_prm),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(handle_pkce_as_meta),
        )
        .route(
            "/.well-known/oauth-authorization-server/preset",
            get(handle_pkce_preset_as_meta),
        )
        .route("/token", post(handle_pkce_token))
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let base_url = format!("http://{addr}");
    *state
        .base_url
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = base_url.clone();
    let shutdown_ct = ct.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { shutdown_ct.cancelled().await })
            .await;
    });

    let oracle = Arc::new(ScriptedOracle::new(vec![
        vec![CapabilityCall::new(
            "c_after_restart",
            "ext_mcp_gpkce__ping",
            json!({}),
        )],
        vec![],
    ]));
    let mut h = ExtensionHarness::start(dir.path(), oracle, KernelConfig::default()).await?;

    // 1. Add public PKCE server (`client_secret = None`, pre-registered `client_id = pub_cid_1`).
    let spec = http_server_spec(
        "gpkce",
        format!("{base_url}/mcp"),
        Some(McpOAuthSpec {
            client_id: Some("pub_cid_1".to_owned()),
            client_metadata_url: None,
            scopes: Vec::new(),
            allow_missing_issuer: false,
        }),
    );
    let put = h.admin.mcp_put(&spec, &McpSecretUpdate::default()).await?;
    assert_eq!(put.server.state, McpServerState::NeedsAuth);

    // 2. Verify Google `accounts.google.com` authorize URL gets `access_type=offline&prompt=consent`.
    let redirect_uri = "http://127.0.0.1:43213/callback";
    let begin = h
        .admin
        .mcp_auth_begin(&McpAuthBeginRequest {
            name: "gpkce".to_owned(),
            redirect_uri: redirect_uri.to_owned(),
            scopes: Vec::new(),
        })
        .await?;
    let parsed_auth = url::Url::parse(&begin.authorize_url)?;
    assert_eq!(parsed_auth.host_str(), Some("accounts.google.com"));
    let params = parse_auth_url_params(&begin.authorize_url)?;
    assert_eq!(
        params.get("access_type").map(String::as_str),
        Some("offline")
    );
    assert_eq!(params.get("prompt").map(String::as_str), Some("consent"));
    assert_eq!(
        params.get("client_id").map(String::as_str),
        Some("pub_cid_1")
    );
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );

    // Also verify existing query parameters on `accounts.google.com` are preserved without duplication.
    let preset_spec = http_server_spec(
        "gpkce_preset",
        format!("{base_url}/mcp-preset"),
        Some(McpOAuthSpec {
            client_id: Some("pub_cid_preset".to_owned()),
            client_metadata_url: None,
            scopes: Vec::new(),
            allow_missing_issuer: false,
        }),
    );
    let _ = h
        .admin
        .mcp_put(&preset_spec, &McpSecretUpdate::default())
        .await?;
    let begin_preset = h
        .admin
        .mcp_auth_begin(&McpAuthBeginRequest {
            name: "gpkce_preset".to_owned(),
            redirect_uri: redirect_uri.to_owned(),
            scopes: Vec::new(),
        })
        .await?;
    let preset_params = parse_auth_url_params(&begin_preset.authorize_url)?;
    assert_eq!(
        preset_params.get("access_type").map(String::as_str),
        Some("online"),
        "existing access_type must be preserved"
    );
    assert_eq!(
        preset_params.get("custom").map(String::as_str),
        Some("1"),
        "existing custom query param must be preserved"
    );
    assert_eq!(
        preset_params.get("prompt").map(String::as_str),
        Some("consent")
    );
    let _ = h.admin.mcp_delete("gpkce_preset").await?;

    // 3. Complete public PKCE auth (short-lived access token `expires_in=1` + `refresh_token=rt_google_keep`).
    state
        .issued_codes
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            "code_pkce_1".to_owned(),
            (
                params
                    .get("code_challenge")
                    .ok_or("missing challenge")?
                    .clone(),
                "pub_cid_1".to_owned(),
            ),
        );
    let comp = h
        .admin
        .mcp_auth_complete(&McpAuthCompleteRequest {
            name: "gpkce".to_owned(),
            auth_id: begin.auth_id,
            callback_url: build_callback_url(
                redirect_uri,
                "code_pkce_1",
                params.get("state").ok_or("missing state")?,
                &base_url,
            ),
        })
        .await?;
    assert_eq!(comp.server.state, McpServerState::Ready);
    assert!(comp.server.has_oauth_tokens);

    // 4. Wait past the 1s expiry, restart extension (`recover()`), and verify public PKCE refresh
    //    succeeds with NO `Authorization: Basic` header while preserving `refresh_token` omitted by server!
    tokio::time::sleep(Duration::from_millis(1_150)).await;
    let recovered = h.restart_extension().await?;
    assert_eq!(recovered, 1);
    wait_until(
        Duration::from_secs(5),
        "gpkce recovered to Ready after restart",
        || async {
            h.admin
                .mcp_get("gpkce")
                .await
                .is_ok_and(|d| d.summary.state == McpServerState::Ready)
        },
    )
    .await?;
    wait_for_capability(&h.kernel, "ext_mcp_gpkce__ping", true).await?;

    let bot_res = run_bot_and_collect_results(&h, "bot_pkce_refresh").await?;
    let (ping_err, ping_texts) = bot_res
        .get("c_after_restart")
        .ok_or("missing c_after_restart")?;
    assert!(
        !*ping_err,
        "public PKCE post-restart refreshed tool call failed: {ping_texts:?}"
    );
    assert_eq!(
        ping_texts.first().map(String::as_str),
        Some("pong:tok_refreshed_2")
    );
    assert!(
        state.refresh_calls.load(Ordering::SeqCst) >= 1,
        "expected refresh_token grant call after expiry"
    );
    assert!(
        !state.saw_basic_auth_header.load(Ordering::SeqCst),
        "public PKCE client must never send Authorization: Basic to /token"
    );

    // Verify stored vault record preserved `rt_google_keep` even though /token omitted `refresh_token` on refresh!
    let mcp_secret_ns = proto::ExtensionId::new("mcp")?;
    let stored_raw = h
        .admin
        .secrets()
        .get(Some(mcp_secret_ns.secret_namespace()), "oauth:gpkce")
        .await?
        .ok_or("expected stored oauth:gpkce credentials")?;
    let stored_json: Value = serde_json::from_str(&stored_raw)?;
    assert_eq!(
        stored_json["token_response"]["refresh_token"].as_str(),
        Some("rt_google_keep"),
        "existing refresh_token must be preserved when omitted by token refresh response"
    );

    // A gateway can change its supported protocol without invalidating OAuth credentials.
    state.legacy_only.store(true, Ordering::SeqCst);
    let legacy = h.admin.mcp_reconnect("gpkce").await?;
    assert_eq!(legacy.state, McpServerState::Ready);
    assert_eq!(legacy.tools_count, 1);
    assert_eq!(
        state.authenticated_initializations.load(Ordering::SeqCst),
        1
    );
    state.legacy_only.store(false, Ordering::SeqCst);
    let discoveries = state.authenticated_discoveries.load(Ordering::SeqCst);
    let upgraded = h.admin.mcp_reconnect("gpkce").await?;
    assert_eq!(upgraded.state, McpServerState::Ready);
    assert_eq!(
        state.authenticated_discoveries.load(Ordering::SeqCst),
        discoveries + 1
    );
    assert_eq!(
        state.authenticated_initializations.load(Ordering::SeqCst),
        1
    );

    // 5. Rotate `client_id` on public PKCE client (`pub_cid_1` -> `pub_cid_2`, still `client_secret = None`).
    //    Stale credentials MUST be invalidated/cleared immediately and never sent!
    state.rotation_active.store(true, Ordering::SeqCst);
    let patch_req = McpServerPatchRequest {
        name: "gpkce".to_owned(),
        transport: Some(McpTransportPatch::Http {
            url: None,
            headers: BTreeMap::new(),
            unset_headers: Vec::new(),
            oauth: PatchValue::Set(McpOAuthPatch {
                client_id: PatchValue::Set("pub_cid_2".to_owned()),
                client_metadata_url: PatchValue::Unchanged,
                scopes: None,
                allow_missing_issuer: None,
            }),
            allow_private_oauth_addresses: None,
        }),
        ..McpServerPatchRequest::default()
    };
    let rotated = h.admin.mcp_patch(&patch_req).await?;
    assert_eq!(rotated.state, McpServerState::NeedsAuth);
    assert!(
        !rotated.has_oauth_tokens,
        "rotating public PKCE client_id must clear stale OAuth credentials"
    );
    assert!(
        state
            .tokens_seen_after_rotation
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty(),
        "stale token from old client_id must never be sent after client_id rotation"
    );

    h.shutdown().await;
    ct.cancel();
    Ok(())
}

async fn handle_pkce_mcp(
    State(st): State<MockPublicPkceState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "));
    if st.rotation_active.load(Ordering::SeqCst)
        && let Some(tok) = bearer
    {
        st.tokens_seen_after_rotation
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(tok.to_owned());
    }
    let valid = bearer.is_some_and(|tok| {
        st.valid_tokens
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|t| t == tok)
    });
    if !valid {
        let base = st
            .base_url
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let prm_path = format!("/.well-known/oauth-protected-resource{}", uri.path());
        return Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(
                "www-authenticate",
                format!("Bearer resource_metadata=\"{base}{prm_path}\""),
            )
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| StatusCode::UNAUTHORIZED.into_response());
    }

    let method = body["method"].as_str().unwrap_or_default();
    let id = &body["id"];
    match method {
        "server/discover" => {
            st.authenticated_discoveries.fetch_add(1, Ordering::SeqCst);
            if st.legacy_only.load(Ordering::SeqCst) {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            json_rpc_ok(id, &discover_result_2026("pkce-mock", "PKCE server"))
        }
        "initialize" => {
            st.authenticated_initializations
                .fetch_add(1, Ordering::SeqCst);
            json_rpc_ok(
                id,
                &json!({
                    "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                    "serverInfo": {"name": "pkce-mock", "version": "1"}
                }),
            )
        }
        "tools/list" => json_rpc_ok(
            id,
            &json!({
                "resultType": "complete",
                "tools": [{
                    "name": "ping",
                    "description": "Returns bearer token suffix",
                    "inputSchema": { "type": "object", "properties": {} }
                }]
            }),
        ),
        "tools/call" => {
            let tok = bearer.unwrap_or("none");
            json_rpc_ok(
                id,
                &json!({
                    "resultType": "complete",
                    "content": [{ "type": "text", "text": format!("pong:{tok}") }]
                }),
            )
        }
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

async fn handle_pkce_prm(State(st): State<MockPublicPkceState>) -> Json<Value> {
    let base = st
        .base_url
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Json(json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base],
        "scopes_supported": ["drive:read"]
    }))
}

async fn handle_pkce_preset_prm(State(st): State<MockPublicPkceState>) -> Json<Value> {
    let base = st
        .base_url
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Json(json!({
        "resource": format!("{base}/mcp-preset"),
        "authorization_servers": [format!("{base}/preset")],
        "scopes_supported": ["drive:read"]
    }))
}

async fn handle_pkce_as_meta(State(st): State<MockPublicPkceState>) -> Json<Value> {
    let base = st
        .base_url
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Json(json!({
        "issuer": base,
        "authorization_endpoint": "https://accounts.google.com/o/oauth2/v2/auth",
        "token_endpoint": format!("{base}/token"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true
    }))
}

async fn handle_pkce_preset_as_meta(State(st): State<MockPublicPkceState>) -> Json<Value> {
    let base = st
        .base_url
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Json(json!({
        "issuer": format!("{base}/preset"),
        "authorization_endpoint": "https://accounts.google.com/o/oauth2/v2/auth?access_type=online&custom=1",
        "token_endpoint": format!("{base}/token"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true
    }))
}

async fn handle_pkce_token(
    State(st): State<MockPublicPkceState>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    if headers.contains_key(axum::http::header::AUTHORIZATION) {
        st.saw_basic_auth_header.store(true, Ordering::SeqCst);
    }
    match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            let Some(code) = form.get("code") else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let Some(verifier) = form.get("code_verifier") else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let entry = st
                .issued_codes
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(code);
            let Some((expected_challenge, expected_cid)) = entry else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if form.get("client_id").map(String::as_str) != Some(expected_cid.as_str())
                || !verify_pkce_s256(verifier, &expected_challenge)
            {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let tok = "tok_short_1".to_owned();
            st.valid_tokens
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(tok.clone());
            Json(json!({
                "access_token": tok,
                "token_type": "Bearer",
                "expires_in": 1,
                "refresh_token": "rt_google_keep",
                "scope": "drive:read"
            }))
            .into_response()
        }
        Some("refresh_token") => {
            if form.get("client_id").map(String::as_str) != Some("pub_cid_1")
                || form.get("refresh_token").map(String::as_str) != Some("rt_google_keep")
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant" })),
                )
                    .into_response();
            }
            st.refresh_calls.fetch_add(1, Ordering::SeqCst);
            let tok = "tok_refreshed_2".to_owned();
            st.valid_tokens
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(tok.clone());
            // Deliberately omit `refresh_token` (exact Google OAuth token refresh behavior).
            Json(json!({
                "access_token": tok,
                "token_type": "Bearer",
                "expires_in": 3600,
                "scope": "drive:read"
            }))
            .into_response()
        }
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

// ---------------------------------------------------------------------------
// 6. Stale RuntimeAuthEvent queued before SetEnabled(false) must not corrupt Disabled state
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MockStaleEventState {
    pause_next_list: Arc<AtomicBool>,
    list_paused: Arc<Notify>,
    resume_list: Arc<Notify>,
}

#[tokio::test]
async fn stale_runtime_auth_event_ignored_after_disable_teardown() -> TestResult {
    let dir = tempdir()?;
    let state = MockStaleEventState {
        pause_next_list: Arc::new(AtomicBool::new(false)),
        list_paused: Arc::new(Notify::new()),
        resume_list: Arc::new(Notify::new()),
    };
    let ct = CancelToken::new();

    let app = Router::new()
        .route("/mcp", post(handle_stale_event_mcp))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let url = format!("http://{addr}/mcp");
    let shutdown_ct = ct.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { shutdown_ct.cancelled().await })
            .await;
    });

    let oracle = Arc::new(ScriptedOracle::new(vec![
        vec![CapabilityCall::new(
            "c_stale_401",
            "ext_mcp_stale_guard__call_401",
            json!({}),
        )],
        vec![],
    ]));
    let h = ExtensionHarness::start(dir.path(), oracle, KernelConfig::default()).await?;

    let spec = http_server_spec("stale_guard", url, None);
    let put = h.admin.mcp_put(&spec, &McpSecretUpdate::default()).await?;
    assert_eq!(put.server.state, McpServerState::Ready);
    wait_for_capability(&h.kernel, "ext_mcp_stale_guard__call_401", true).await?;

    // 1. Deterministically pause ServerActor inside `refresh_active_catalog` (`tools/list`)
    //    while session generation 1 stays active.
    state.pause_next_list.store(true, Ordering::SeqCst);
    let list_paused = state.list_paused.notified();
    tokio::pin!(list_paused);
    list_paused.as_mut().enable();

    let mut cfg_snap = ExtensionConfigSnapshot::default();
    cfg_snap.revision = 1;
    cfg_snap.values = BTreeMap::from([("default_request_timeout_secs".to_owned(), json!(15))]);
    h.manager.on_config_changed(Arc::new(cfg_snap)).await;
    tokio::time::timeout(Duration::from_secs(5), list_paused)
        .await
        .map_err(|_| "tools/list refresh never paused ServerActor")?;

    // 2. While ServerActor is paused in `refresh_active_catalog`, run a Bot tool call that hits
    //    HTTP 401 -> queues `RuntimeAuthEvent { session_gen: 1 }` in `runtime_auth_rx`.
    let bot_res = run_bot_and_collect_results(&h, "bot_stale_401").await?;
    let (is_err, _) = bot_res.get("c_stale_401").ok_or("missing c_stale_401")?;
    assert!(*is_err);

    // 3. Queue `SetEnabled(false)` into `cmd_rx` BEFORE resuming ServerActor, so `select! { biased; }`
    //    executes `SetEnabled(false)` (disconnecting & bumping `current_session_gen`) first and then
    //    drains the already-queued stale `RuntimeAuthEvent { session_gen: 1 }` on the next iteration.
    let admin_bg = h.admin.clone();
    let disable_task =
        tokio::spawn(async move { admin_bg.mcp_set_enabled("stale_guard", false).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    state.resume_list.notify_one();

    let disabled = tokio::time::timeout(Duration::from_secs(5), disable_task)
        .await
        .map_err(|_| "mcp_set_enabled(false) timed out")???;
    assert_eq!(disabled.state, McpServerState::Disabled);

    // Trigger one more supervisor round-trip (`reconnect` on disabled server is a no-op ack) so
    // any already-queued `runtime_auth_rx` item has definitely been drained and processed.
    let settled = h.admin.mcp_reconnect("stale_guard").await?;
    assert_eq!(
        settled.state,
        McpServerState::Disabled,
        "stale RuntimeAuthEvent must never overwrite Disabled state, last_error={:?}",
        settled.last_error
    );
    assert_eq!(settled.last_error, None);

    h.shutdown().await;
    ct.cancel();
    Ok(())
}

async fn handle_stale_event_mcp(
    State(st): State<MockStaleEventState>,
    Json(body): Json<Value>,
) -> Response {
    let method = body["method"].as_str().unwrap_or_default();
    let id = &body["id"];
    match method {
        "server/discover" => json_rpc_ok(id, &discover_result_2026("stale-mock", "Stale test")),
        "tools/list" => {
            if st.pause_next_list.swap(false, Ordering::SeqCst) {
                let resumed = st.resume_list.notified();
                tokio::pin!(resumed);
                resumed.as_mut().enable();
                st.list_paused.notify_one();
                resumed.await;
            }
            json_rpc_ok(
                id,
                &json!({
                    "resultType": "complete",
                    "tools": [{
                        "name": "call_401",
                        "description": "Always returns HTTP 401",
                        "inputSchema": { "type": "object", "properties": {} }
                    }]
                }),
            )
        }
        "tools/call" => Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header("www-authenticate", "Bearer scope=\"stale\"")
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| StatusCode::UNAUTHORIZED.into_response()),
        _ => StatusCode::ACCEPTED.into_response(),
    }
}
