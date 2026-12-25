// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Count actual deliveries independently of what the automation backend reports.

use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::extract::{Path, State};
use axum::response::Html;
use axum::routing::{get, post};
use om_ext_browser::contract::{
    ActRequest, ActStep, OpenRequest, SnapAfter, SnapshotMode, SnapshotRequest,
};
use om_ext_browser::{BrowserManager, SessionManager};
use proto::{Actor, BotId};
use sdk::CancelToken;
use tempfile::tempdir;
use tokio::net::TcpListener;

use crate::harness::{LiveGateway, RecordingOracle, TestResult, live_config};

const INDEX: &str = r#"<!doctype html><title>Index</title>
<a href="/landing" id="next">Newest</a>
<a href="/unused" id="history">Same document</a>
<button id="slow">Slow handler</button>
<div style="position:relative">
  <button id="other" style="width:130px;height:32px">Unrelated</button>
  <a id="shift" href="/unused" style="position:absolute;left:0;top:0;width:130px;height:32px;background:white">Moving link</a>
</div>
<script>
  document.getElementById('shift').addEventListener('mousemove', e => {
    e.target.style.left = '180px';
  });
  document.addEventListener('click', e => {
    const id = e.target.id;
    navigator.sendBeacon('/events/' + id + '-' + e.isTrusted);
    if (id === 'shift') e.preventDefault();
    if (id === 'history') {
      e.preventDefault();
      history.pushState({}, '', '/changed');
    }
    if (id === 'slow') {
      // Keep the handler busy beyond the backend's normal pointer fallback deadline.
      const end = performance.now() + 450;
      while (performance.now() < end) {}
    }
  });
</script>"#;

type Events = Arc<Mutex<Vec<String>>>;

async fn record(State(events): State<Events>, Path(event): Path<String>) {
    events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(event);
}

async fn landing(State(events): State<Events>) -> Html<&'static str> {
    events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push("landing".to_owned());
    Html(
        r#"<!doctype html><title>Destination | Fixture</title>
        <a id="next" href="/unwanted" onclick="navigator.sendBeacon('/events/unwanted')">Other control</a>"#,
    )
}

#[tokio::test]
#[ignore = "requires live PinchTab + Chromium (run with --ignored)"]
async fn one_click_delivers_one_page_event_even_after_navigation() -> TestResult {
    let events = Events::default();
    let page = Router::new()
        .route("/", get(|| async { Html(INDEX) }))
        .route("/landing", get(landing))
        .route("/events/{event}", post(record))
        .with_state(events.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, page).await });
    let directory = tempdir()?;
    let manager = BrowserManager::start(live_config(directory.path()), None).await?;
    let result = exercise_page(manager.sessions(), url).await;
    manager.shutdown().await;
    server.abort();

    let deliveries = events.lock().unwrap_or_else(PoisonError::into_inner);
    for name in ["slow", "shift", "history", "next", "landing"] {
        assert_eq!(
            deliveries
                .iter()
                .filter(|event| event.starts_with(name))
                .count(),
            1,
            "{name}: {deliveries:?}"
        );
    }
    assert_eq!(
        deliveries.len(),
        5,
        "unrequested target received an event: {deliveries:?}"
    );
    result
}

async fn exercise_page(sessions: &SessionManager, url: String) -> TestResult {
    let bot = Actor::Bot {
        id: BotId::new("b_nav")?,
        name: "navigation".to_owned(),
        role: None,
        hop: 1,
    };
    let cancel = CancelToken::new();
    let tab = sessions
        .open(
            &bot,
            OpenRequest {
                url: Some(url),
                ..Default::default()
            },
            &cancel,
        )
        .await?
        .tab_id;
    bring_tab_to_front(sessions, &bot, &cancel).await?;
    let mut destination_ref = None;
    for (name, selector) in [
        ("slow", Some("#slow")),
        ("shift", Some("#shift")),
        ("history", Some("#history")),
        ("next", None),
    ] {
        let mut steps = Vec::new();
        if name == "history" {
            steps.push(ActStep::Focus {
                r#ref: None,
                selector: selector.map(str::to_owned),
            });
        }
        steps.push(ActStep::Click {
            r#ref: destination_ref.take(),
            selector: selector.map(str::to_owned),
        });
        if name == "next" {
            steps.push(ActStep::Wait {
                ms: Some(2_000),
                selector: None,
                text: None,
                url: None,
            });
        }
        let response = sessions
            .act(
                &bot,
                ActRequest {
                    tab: tab.clone(),
                    steps,
                    snap_after: SnapAfter::Interactive,
                },
                None,
                &cancel,
            )
            .await?;
        let snapshot = response.snapshot.ok_or("missing post-click snapshot")?;
        let body = snapshot.content.ok_or("missing page content")?;
        assert_eq!(body.matches("<untrusted_web_content").count(), 1);
        assert!(body.ends_with("</untrusted_web_content>"));
        assert!(response.warnings.is_empty());
        assert_eq!(
            response.results.len(),
            if matches!(name, "history" | "next") {
                2
            } else {
                1
            }
        );
        if name == "history" {
            assert!(snapshot.url.ends_with("/changed"));
            let reference = body
                .lines()
                .find(|line| line.contains("Newest"))
                .and_then(|line| line.split_once(":link"))
                .ok_or("missing link ref")?
                .0;
            destination_ref = Some(reference.trim().to_owned());
        }
        if name == "next" {
            assert!(body.contains("Other control"));
            assert!(snapshot.url.ends_with("/landing"));
            assert!(
                response
                    .tabs
                    .iter()
                    .any(|t| t.url == snapshot.url && t.title == "Destination | Fixture")
            );
        }
    }
    Ok(())
}

async fn bring_tab_to_front(
    sessions: &SessionManager,
    bot: &Actor,
    cancel: &CancelToken,
) -> TestResult {
    // A screenshot brings Chromium's background tab to the foreground. A background
    // compositor alone can hide the duplicate pointer/DOM dispatch in the old path.
    let gw = LiveGateway::start(
        RecordingOracle::new(Vec::new()),
        storage::StorageBundle::in_memory(),
    )
    .await?;
    let blobs = gw.build_ext_omachine()?;
    sessions
        .snapshot(
            bot,
            SnapshotRequest {
                mode: SnapshotMode::Screenshot,
                ..Default::default()
            },
            Some(&blobs),
            cancel,
        )
        .await?;
    Ok(())
}
