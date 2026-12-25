// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Observe a specific tab while a second tab is active, with evaluation disabled.

use axum::Router;
use axum::response::Html;
use axum::routing::get;
use om_ext_browser::{
    ActResponse, BrowserManager, InspectKind, InspectRequest, OpenRequest, SessionManager,
    SnapshotRequest,
};
use proto::{Actor, BotId, Value};
use sdk::CancelToken;
use serde_json::json;
use tempfile::tempdir;
use tokio::net::TcpListener;

use crate::harness::{TestResult, live_config};

const FORM: &str = r#"<!doctype html><title>Form</title>
<input id="field" oninput="document.getElementById('echo').textContent = this.value">
<span id="echo"></span>
<select id="color" onchange="document.getElementById('choice').textContent=this.value">
  <option value="red">Red</option><option value="blue">Blue</option>
</select><span id="choice"></span>
<input id="flag" type="checkbox">
<button id="reveal" onclick="console.info('Showing controls');fetch('/trace?token=fixture');setTimeout(()=>document.getElementById('late').hidden=false, 200)">Reveal</button>
<div id="late" hidden>Visible later</div>
<a id="open" href="/second?view=new">Continue</a>
<a id="popup" href="/other" target="_blank">Open another</a>
<button hidden id="hidden">Hidden</button>
<button disabled id="disabled">Disabled</button>"#;
const SECOND: &str = r#"<!doctype html><title>Second</title>
<button id="open" onclick="this.textContent = 'Wrong page'">Different action</button>"#;

// Redirect during the wait, once PinchTab has acknowledged the initial click.
// A modal opened inside the click handler can prevent that acknowledgment.
const DIALOG_FORM: &str = r#"<!doctype html><title>Form</title>
<button id="next" onclick="setTimeout(() => location.href = '/question', 650)">Continue</button>"#;
const QUESTION: &str = r#"<!doctype html><title>Question</title><body>Question
<script>
  setTimeout(() => {
    document.body.textContent = confirm("Continue?") ? "Accepted" : "Declined";
  }, 100);
</script></body>"#;

#[tokio::test]
#[ignore = "requires live PinchTab + Chromium (run with --ignored)"]
async fn addressed_history_conditions_and_popups() -> TestResult {
    let app = Router::new()
        .route("/", get(|| async { Html(FORM) }))
        .route("/second", get(|| async { Html(SECOND) }))
        .route("/trace", get(|| async { "ok" }))
        .route("/form", get(|| async { Html(DIALOG_FORM) }))
        .route("/question", get(|| async { Html(QUESTION) }))
        .route(
            "/other",
            get(|| async { Html("<title>Other</title><button>Other tab</button>") }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let directory = tempdir()?;
    let manager = BrowserManager::start(live_config(directory.path()), None).await?;
    let result = check_navigation(manager.sessions(), &url).await;
    manager.shutdown().await;
    server.abort();
    result
}

async fn check_navigation(sessions: &SessionManager, url: &str) -> TestResult {
    let bot = Actor::Bot {
        id: BotId::new("b_tabs")?,
        name: "tabs".to_owned(),
        role: None,
        hop: 1,
    };
    let cancel = CancelToken::new();
    let (first, other) = open_tabs(sessions, &bot, url, &cancel).await?;

    let act = async |steps: Value| -> om_ext_browser::Result<ActResponse> {
        let request = serde_json::from_value(
            json!({"tab": first, "steps": steps, "snap_after": "interactive"}),
        )
        .map_err(|err| om_ext_browser::BrowserError::InvalidArgument(err.to_string()))?;
        sessions.act(&bot, request, None, &cancel).await
    };
    act(json!([
        {"op":"wait", "selector":"#field", "ms":1500},
        {"op":"type", "selector":"#field", "text":"hello"},
        {"op":"insert_text", "text":"世界"},
        {"op":"wait", "text":"hello世界", "ms":1500},
        {"op":"press", "selector":"#field", "key":"End"},
        {"op":"check", "selector":"#flag"},
        {"op":"uncheck", "selector":"#flag"},
        {"op":"select", "selector":"#color", "value":"blue"},
        {"op":"wait", "text":"blue", "ms":1500},
        {"op":"scroll", "delta_y":200},
        {"op":"mouse", "action":"wheel", "delta_y":-100.5},
        {"op":"press", "selector":"#reveal", "key":"Enter"},
        {"op":"wait", "selector":"#late", "ms":2500}
    ]))
    .await?;
    check_observations(sessions, &bot, &first, &cancel).await?;
    for selector in ["#missing", "#hidden"] {
        let failure = act(json!([
            {"op":"wait","selector":selector,"ms":350},
            {"op":"click","selector":"#open"}
        ]))
        .await
        .err()
        .ok_or("an absent element matched")?;
        assert_eq!(failure.code(), "wait_timeout");
    }

    for selector in ["#disabled", "#hidden"] {
        let error = act(json!([{"op":"click", "selector":selector}]))
            .await
            .err()
            .ok_or("hidden or disabled target reported as clicked")?;
        assert_eq!(error.code(), "target_not_interactable");
    }
    let changed = act(json!([
        {"op":"click","selector":"#open"},
        {"op":"wait","url":"second?view=new","ms":1500},
        {"op":"click","selector":"#open"}
    ]))
    .await
    .err()
    .ok_or("input continued on a different page")?;
    assert_eq!(changed.code(), "navigation_changed");
    let (page, _) = sessions
        .snapshot(
            &bot,
            SnapshotRequest {
                tab: Some(first.clone()),
                ..Default::default()
            },
            None,
            &cancel,
        )
        .await?;
    assert!(
        page.content
            .is_some_and(|text| text.contains("Different action"))
    );

    for (step, title) in [("back", "Form"), ("forward", "Second"), ("back", "Form")] {
        let response = act(json!([{"op":step}])).await?;
        assert_eq!(response.snapshot.ok_or("no history result")?.title, title);
        assert!(
            response
                .tabs
                .iter()
                .any(|tab| tab.tab_id == other && tab.active && tab.url.ends_with("/other"))
        );
    }
    let popup = act(json!([{"op":"click","selector":"#popup"}])).await?;
    assert_eq!(popup.opened_tab_ids.len(), 1);
    assert_ne!(popup.opened_tab_ids[0], other);
    assert_eq!(popup.tabs.len(), 3);
    assert_eq!(sessions.reap_actor(&bot.label()).await.len(), 3);
    check_dialog_destination(sessions, &bot, url, &cancel).await
}

async fn check_dialog_destination(
    sessions: &SessionManager,
    bot: &Actor,
    url: &str,
    cancel: &CancelToken,
) -> TestResult {
    let tab = sessions
        .open(
            bot,
            OpenRequest {
                url: Some(format!("{url}form")),
                ..Default::default()
            },
            cancel,
        )
        .await?
        .tab_id
        .ok_or("missing tab")?;
    let request = serde_json::from_value(json!({"tab":tab,"steps":[
        {"op":"click","selector":"#next"},
        {"op":"wait","ms":1600},
        {"op":"dialog","accept":true}
    ]}))?;
    let changed = sessions
        .act(bot, request, None, cancel)
        .await
        .err()
        .ok_or("responded on a different page")?;
    assert_eq!(changed.code(), "navigation_changed", "{changed}");
    assert!(
        changed.to_string().contains("steps[2] (dialog)"),
        "{changed}"
    );
    let dismiss = serde_json::from_value(json!({"tab":tab,"steps":[
        {"op":"dialog","accept":false},
        {"op":"wait","text":"Declined","ms":2500}
    ]}))?;
    sessions.act(bot, dismiss, None, cancel).await?;
    Ok(())
}

async fn open_tabs(
    sessions: &SessionManager,
    bot: &Actor,
    url: &str,
    cancel: &CancelToken,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let first = sessions
        .open(
            bot,
            OpenRequest {
                url: Some(url.to_owned()),
                ..Default::default()
            },
            cancel,
        )
        .await?
        .tab_id
        .ok_or("missing first tab")?;
    let other = sessions
        .open(
            bot,
            OpenRequest {
                url: Some(format!("{url}other")),
                new_tab: true,
                ..Default::default()
            },
            cancel,
        )
        .await?
        .tab_id
        .ok_or("missing second tab")?;

    Ok((first, other))
}

async fn check_observations(
    sessions: &SessionManager,
    bot: &Actor,
    tab_id: &str,
    cancel: &CancelToken,
) -> TestResult {
    let request = |kind, filter: &str| InspectRequest {
        tab: Some(tab_id.to_owned()),
        kind,
        expr: None,
        filter: Some(filter.to_owned()),
    };
    let trace = sessions
        .inspect(bot, request(InspectKind::Network, "/trace"), cancel)
        .await?
        .data;
    assert_eq!(trace["count"], 1);
    assert_eq!(trace["entries"][0]["method"], "GET");
    assert!(!trace.to_string().contains("token"));
    let console = sessions
        .inspect(bot, request(InspectKind::Console, "Showing"), cancel)
        .await?
        .data;
    assert_eq!(
        console["console"][0]["message"].as_str().map(str::trim),
        Some("Showing controls")
    );
    Ok(())
}
