// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Exercise the HTTP adapter with deliberately incomplete or uncertain action receipts.
//! All traffic, including the redirect destination, stays on the local test listener.

mod endpoints;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{OriginalUri, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use om_ext_browser::{ActRequest, BrowserConfig, BrowserManager, OpenRequest};
use proto::{Actor, BotId, Value};
use sdk::CancelToken;
use serde_json::json;
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use crate::harness::TestResult;

const URL: &str = "https://example.test/";
type Requests = Arc<Mutex<Vec<Value>>>;
type TestServer = tokio::task::JoinHandle<std::io::Result<()>>;

async fn reply(State(requests): State<Requests>, Json(action): Json<Value>) -> Response {
    requests.lock().await.push(action.clone());
    let reply = match action["selector"].as_str() {
        Some("#redirect") => return Redirect::temporary("/unexpected").into_response(),
        Some("#malformed") => return "incomplete".into_response(),
        Some("#navigated") => {
            return (
                StatusCode::CONFLICT,
                Json(json!({"code":"navigation_changed","error":"private page text"})),
            )
                .into_response();
        }
        Some("#before") => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"code":"submit_pre_state_failed"})),
            )
                .into_response();
        }
        Some("#stale") => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "code":"submit_target_not_found", "error":"private page text"
                })),
            )
                .into_response();
        }
        Some("#uncertain") => json!({"success": true, "result":{"clicked":true,"postState":{
            "status":"succeeded","signal":"url_changed","dispatch":"unconfirmed","actionTimedOut":true
        }}}),
        Some("#negative") => json!({"success":false,"error":"private page text"}),
        Some("#missing") => json!({}),
        Some("#incomplete") => json!({"success":true}),
        Some("#unfocused") => json!({"success":true,"result":{"focused":false}}),
        Some("#warning") => json!({"success":true,"result":{"warning":"private page text"}}),
        Some("#link") => json!({"success":true,"result":{"clicked":true,"postState":{
            "status":"succeeded","signal":"url_changed","dispatch":"acknowledged","actionTimedOut":false
        }}}),
        _ => json!({"success":true, "result":{"focused":true}}),
    };
    Json(reply).into_response()
}

async fn uncertain(State(requests): State<Requests>, OriginalUri(uri): OriginalUri) -> Response {
    requests.lock().await.push(json!(uri.path()));
    if uri.path().ends_with("/dialog") {
        return "incomplete".into_response();
    }
    (StatusCode::BAD_GATEWAY, "private page text").into_response()
}

fn routes(requests: Requests) -> Router {
    Router::new()
        .route(
            "/health",
            get(|| async { Json(json!({"status":"ok","version":"0.15.2"})) }),
        )
        .route(
            "/instances/start",
            post(|| async { Json(json!({"id":"instance"})) }),
        )
        .route(
            "/instances/instance",
            get(|| async { Json(json!({"status":"running"})) }),
        )
        .route(
            "/instances/instance/tabs/open",
            post(|| async { Json(json!({"tabId":"page","url":URL})) }),
        )
        .route(
            "/instances/instance/tabs",
            get(|| async { Json(json!([{"id":"page","instanceId":"instance","url":URL}])) }),
        )
        .route(
            "/tabs/page/visible",
            get(|| async { Json(json!({"visible":true})) }),
        )
        .route(
            "/tabs/page/enabled",
            get(|| async { Json(json!({"enabled":true})) }),
        )
        .route("/tabs/page/action", post(reply))
        .route("/tabs/page/back", post(uncertain))
        .route("/tabs/page/forward", post(uncertain))
        .route("/tabs/page/dialog", post(uncertain))
        .route("/tabs/page/upload", post(uncertain))
        .route("/unexpected", post(reply))
        .route("/tabs/page/url", get(|| async { Json(json!({"url":URL})) }))
        .route(
            "/tabs/page/frame",
            get(|| async { Json(json!({"scoped":false})) }),
        )
        .with_state(requests)
}

async fn start_backend(
    directory: &Path,
    app: Router,
) -> Result<(Arc<BrowserManager>, TestServer), Box<dyn std::error::Error>> {
    let mut config = BrowserConfig::new(directory.join("data"));
    config.pinchtab_bin = directory.join("idle-test-child");
    std::fs::write(
        &config.pinchtab_bin,
        r#"#!/bin/sh
trap 'echo stopped > "$0.stopped"; exit 0' TERM
echo $$ > "$0.pid.tmp" && mv "$0.pid.tmp" "$0.pid"
sleep 60
"#,
    )?;
    std::fs::set_permissions(&config.pinchtab_bin, std::fs::Permissions::from_mode(0o700))?;
    let config_path = config.data_dir.join("pinchtab/config.json");
    let pid_path = config.pinchtab_bin.with_extension("pid");
    config.startup_timeout = Some(Duration::from_secs(5));
    let server = tokio::spawn(async move {
        // A successful health probe means the child has actually started.
        while !pid_path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let config: Value = serde_json::from_slice(&std::fs::read(config_path)?)?;
        let port = config["server"]["port"]
            .as_str()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let listener = TcpListener::bind(format!("127.0.0.1:{port}")).await?;
        axum::serve(listener, app).await
    });
    let manager = BrowserManager::start(config, None).await?;
    Ok((manager, server))
}

#[tokio::test]
async fn dropping_the_owner_releases_the_session_and_supervised_child() -> TestResult {
    let directory = tempdir()?;
    let (manager, server) = start_backend(directory.path(), routes(Requests::default())).await?;
    let pid = std::fs::read_to_string(directory.path().join("idle-test-child.pid"))?
        .trim()
        .parse::<u32>()?;
    let sessions = Arc::downgrade(manager.sessions());
    // Simulate unwinding before explicit shutdown.
    drop(manager);
    server.abort();
    assert!(
        sessions.upgrade().is_none(),
        "restart callback retained the session"
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = tokio::process::Command::new("kill")
                .arg("-0")
                .arg(pid.to_string())
                .stderr(std::process::Stdio::null())
                .status()
                .await?;
            if !status.success() {
                return std::io::Result::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    assert!(
        directory.path().join("idle-test-child.stopped").exists(),
        "the child must receive a chance to shut down its own browser processes"
    );
    Ok(())
}

#[tokio::test]
async fn rejected_or_ambiguous_input_stops_the_sequence_without_another_dispatch() -> TestResult {
    let directory = tempdir()?;
    let requests = Requests::default();
    let (manager, server) = start_backend(directory.path(), routes(Arc::clone(&requests))).await?;
    let bot = Actor::Bot {
        id: BotId::new("b_http")?,
        name: "delivery".to_owned(),
        role: None,
        hop: 1,
    };
    let cancel = CancelToken::new();
    manager
        .sessions()
        .open(
            &bot,
            OpenRequest {
                url: Some(URL.to_owned()),
                ..Default::default()
            },
            &cancel,
        )
        .await?;

    for (op, selector, expected) in [
        ("click", "#redirect", "action_unconfirmed"),
        ("click", "#malformed", "action_unconfirmed"),
        ("click", "#missing", "action_unconfirmed"),
        ("click", "#incomplete", "action_unconfirmed"),
        ("click", "#uncertain", "action_unconfirmed"),
        ("click", "#stale", "not_found"),
        ("click", "#before", "action_not_sent"),
        ("fill", "#navigated", "navigation_changed"),
        ("type", "#navigated", "navigation_changed"),
        ("insert_text", "#negative", "action_unconfirmed"),
        ("type", "#unfocused", "action_unconfirmed"),
        ("fill", "#warning", "action_unconfirmed"),
    ] {
        let mut step = json!({"op": op, "selector": selector});
        if op != "click" {
            step["text"] = json!("fixture");
        }
        let request: ActRequest = serde_json::from_value(json!({"steps":[
            {"op":"focus","selector":"#start"},
            step,
            {"op":"click","selector":"#never"}
        ]}))?;
        let error = manager
            .sessions()
            .act(&bot, request, None, &cancel)
            .await
            .err()
            .ok_or("expected a failed step")?;
        assert_eq!(error.code(), expected, "{selector} {error}");
        assert!(error.to_string().contains("steps[1]"));
        assert!(!error.to_string().contains("private page text"));
        let sent = std::mem::take(&mut *requests.lock().await);
        assert_eq!(sent.len(), 2, "{selector}: {sent:?}");
        assert_eq!(sent[1]["selector"], selector);
        assert_eq!(sent[1].get("submit").is_some(), op == "click");
        if op == "click" {
            assert_eq!(sent[1]["submit"], true);
            assert!(sent[1].get("waitNav").is_none());
        }
    }
    // The response to a completed click must survive a separate failed observation.
    let request = serde_json::from_value(json!({
        "steps":[{"op":"click","selector":"#link"}],"snap_after":"interactive"
    }))?;
    let result = manager.sessions().act(&bot, request, None, &cancel).await?;
    assert!(result.snapshot.is_none());
    assert_eq!(result.warnings.len(), 1);
    assert!(result.results[0].ok);
    assert_eq!(requests.lock().await.len(), 1);
    manager.shutdown().await;
    server.abort();
    Ok(())
}
