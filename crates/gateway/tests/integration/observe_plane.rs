// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for the non-exclusive read-only `WS /v1/observe` Control Plane
//! endpoint, live `ObserveFilter` hot-swapping, browser subprotocol authentication, permission
//! enforcement, and terminal `Close(1008)` stop on token revocation.

use std::time::Duration;

use gateway::{
    BotSpawnRequest, BotTalkRequest, ClientConfig, CodecKind, GatewayError, OMachineClient,
    ObserveStreamEvent, ReconnectPolicy, RuntimeChangeKind,
};
use kernel::gateway::TokenPolicy;
use proto::event::{Part, Priority, Source};
use proto::observe::{ObserveEvent, ObserveFilter, ObserveTopic};
use proto::runtime::RuntimeConfigPatch;
use proto::wire::{ExtensionRegistration, ObserveServerFrame, StreamFrame};
use proto::{ExtensionId, ExtensionPermissions, SourceId};

use crate::TestResult;
use crate::harness::{
    GatewayTestRig, ScriptedStep, TOKEN_CONTROL, TOKEN_DATA, TOKEN_FULL, text_turn, timeout_op,
};

#[tokio::test]
async fn observe_plane_multi_window_non_exclusive_filter_hotswap_and_runtime_events() -> TestResult
{
    let rig = GatewayTestRig::start().await?;
    let full_client = rig.client(TOKEN_FULL)?;

    // 1. Keep an active WS /v1/extension node on the SAME SourceId (`ops:root`).
    let ext_source = Source::new(SourceId::new("ops:root")?, "node");
    let ext_conn = full_client
        .connect_extension(ExtensionRegistration::new(ext_source))
        .await?;

    // 2. Open TWO concurrent WS /v1/observe connections on the exact same SourceId & token:
    //    one using standard Authorization header (JSON), one using browser subprotocol + gzip.
    let mut obs_runtime = full_client
        .connect_observe(ObserveFilter::topics([ObserveTopic::Runtime]))
        .await?;

    let mut browser_cfg = ClientConfig::new(&rig.base_url, TOKEN_FULL);
    browser_cfg.auth_via_subprotocol = true;
    browser_cfg.codec = CodecKind::GzipJson;
    let browser_client = OMachineClient::new(browser_cfg)?;
    let mut obs_bot = browser_client
        .connect_observe(ObserveFilter::topics([ObserveTopic::Bots]))
        .await?;
    assert_eq!(obs_bot.codec(), CodecKind::GzipJson);

    // Extension session must remain undisturbed (non-exclusive).
    assert_eq!(
        full_client
            .status()
            .await?
            .metrics
            .active_extension_sessions,
        1,
        "WS /v1/observe must never displace WS /v1/extension"
    );

    // 3. Runtime invalidation broadcast reaches `obs_runtime` on config.patch.
    let _patched = full_client
        .config()
        .patch(&RuntimeConfigPatch {
            max_static_slot_bytes: Some(48 * 1024),
            ..Default::default()
        })
        .await?;
    let runtime_frame = timeout_op("runtime changed frame", obs_runtime.recv())
        .await?
        .ok_or("obs_runtime closed prematurely")??;
    assert_eq!(
        runtime_frame,
        ObserveServerFrame::Event {
            event: ObserveEvent::RuntimeChanged {
                kind: RuntimeChangeKind::Config,
            },
        }
    );

    // 4. Spawn a specialist Bot, hot-swap `obs_bot`'s filter live to watch its Stream + Bots,
    //    talk to the Bot, and assert live streaming deltas arrive over WS /v1/observe.
    let spawned = full_client
        .bots()
        .spawn(&BotSpawnRequest {
            name: "watcher-target".to_owned(),
            role: "Specialist watcher test".to_owned(),
            instructions: Some("Reply concisely.".to_owned()),
            parts: None,
            policy: None,
        })
        .await?;
    let bot_id = spawned.id;

    // Hot-swap filter live without disconnecting.
    let hot_filter = ObserveFilter::topics([ObserveTopic::Stream, ObserveTopic::Bots])
        .with_bot_ids([bot_id.clone()]);
    obs_bot.subscribe(hot_filter.clone()).await?;
    loop {
        let frame = timeout_op("resubscribe ack", obs_bot.recv())
            .await?
            .ok_or("obs_bot closed during hot-swap")??;
        if let ObserveServerFrame::Subscribed { filter } = frame {
            assert_eq!(filter, hot_filter);
            break;
        }
    }

    rig.oracle.push(ScriptedStep::streaming(
        vec!["hello-", "from-bot"],
        text_turn("hello-from-bot"),
    ));
    full_client
        .bots()
        .talk(&BotTalkRequest {
            bot_id: bot_id.clone(),
            parts: vec![Part::text("say hi")],
            priority: Priority::High,
            idempotency_key: None,
        })
        .await?;

    let (streamed_text, saw_bot_status) = collect_bot_stream(&mut obs_bot, &bot_id).await?;
    assert_eq!(streamed_text, "hello-from-bot");
    assert!(saw_bot_status, "expected BotStatusChanged for watched bot");

    assert_eq!(
        full_client
            .status()
            .await?
            .metrics
            .active_extension_sessions,
        1
    );
    ext_conn.close().await;
    obs_runtime.close().await;
    obs_bot.close().await;
    Ok(())
}

async fn collect_bot_stream(
    obs_bot: &mut gateway::ObserveConnection,
    bot_id: &proto::BotId,
) -> Result<(String, bool), Box<dyn std::error::Error>> {
    let mut streamed_text = String::new();
    let mut saw_bot_status = false;
    for _ in 0..32 {
        let frame = timeout_op("bot stream/status event", obs_bot.recv())
            .await?
            .ok_or("obs_bot closed while watching bot")??;
        let ObserveServerFrame::Event { event } = frame else {
            continue;
        };
        match event {
            ObserveEvent::Stream {
                frame: StreamFrame::Text { text },
                ..
            } => streamed_text.push_str(&text),
            ObserveEvent::BotStatusChanged { bot_id: ev_bot, .. } if ev_bot == *bot_id => {
                saw_bot_status = true;
            }
            _ => {}
        }
        if streamed_text == "hello-from-bot" && saw_bot_status {
            break;
        }
    }
    Ok((streamed_text, saw_bot_status))
}

#[tokio::test]
async fn observe_plane_enforces_permissions_and_stops_resilient_client_on_token_revocation()
-> TestResult {
    let rig = GatewayTestRig::start().await?;

    // 1. DATA_ONLY token (no control plane) -> 403 Forbidden.
    let data_client = rig.client(TOKEN_DATA)?;
    let Err(err) = data_client
        .connect_observe(ObserveFilter::topics([ObserveTopic::Runtime]))
        .await
    else {
        return Err("expected DATA_ONLY token to be rejected on WS /v1/observe".into());
    };
    assert!(
        matches!(err, GatewayError::Forbidden(_)),
        "expected Forbidden for data-only token, got {err:?}"
    );

    // 2. Extension-bound token (even if planes.control were true) -> 403 Forbidden.
    let mut ext_policy = TokenPolicy::extension(ExtensionPermissions::minimal(ExtensionId::new(
        "ext-obs-denied",
    )?));
    ext_policy.planes.control = true;
    let ext_tok = "tok-ext-obs-denied";
    rig.kernel.gateway().set_memory_token(ext_tok, ext_policy)?;
    let ext_client = rig.client(ext_tok)?;
    let Err(err) = ext_client
        .connect_observe(ObserveFilter::topics([ObserveTopic::Runtime]))
        .await
    else {
        return Err("expected extension token to be rejected on WS /v1/observe".into());
    };
    assert!(
        matches!(err, GatewayError::Forbidden(_)),
        "expected Forbidden for extension token, got {err:?}"
    );

    // 3. Dedicated revocable control token -> ResilientObserveConnection connects, then stops
    //    immediately on Close(1008) when revoked (no infinite reconnect loop).
    let admin = rig.client(TOKEN_CONTROL)?;
    let revocable_id = "tok-obs-revocable-id";
    let revocable_secret = "tok-obs-revocable-secret";
    rig.kernel
        .gateway()
        .put_token(
            revocable_id,
            revocable_secret,
            TokenPolicy::control_only(SourceId::new("ui:mobile-watcher")?)
                .with_label("mobile watcher"),
        )
        .await?;

    let mut resilient_cfg = ClientConfig::new(&rig.base_url, revocable_secret);
    resilient_cfg.reconnect = ReconnectPolicy {
        initial_delay: Duration::from_millis(20),
        max_delay: Duration::from_millis(100),
        max_attempts: None,
    };
    let watcher_client = OMachineClient::new(resilient_cfg)?;
    let mut stream =
        watcher_client.connect_observe_resilient(ObserveFilter::topics([ObserveTopic::Runtime]));

    let first = timeout_op("resilient initial subscribed", stream.recv())
        .await?
        .ok_or("resilient observe stream closed before Subscribed")?;
    assert!(matches!(
        first,
        ObserveStreamEvent::Subscribed {
            reconnected: false,
            ..
        }
    ));

    // Revoke token on server -> server pushes Close(1008) -> client maps to Unauthorized
    // (non-retryable) -> Disconnected { will_retry: false } -> Closed.
    assert!(admin.tokens().revoke(revocable_id).await?);

    let mut saw_terminal_disconnect = false;
    let mut saw_closed = false;
    for _ in 0..8 {
        let Some(ev) = timeout_op("post-revoke observe event", stream.recv()).await? else {
            break;
        };
        match ev {
            ObserveStreamEvent::Disconnected { will_retry, .. } => {
                assert!(
                    !will_retry,
                    "revoked token Close(1008) must NOT trigger reconnect"
                );
                saw_terminal_disconnect = true;
            }
            ObserveStreamEvent::Closed => {
                saw_closed = true;
                break;
            }
            _ => {}
        }
    }
    assert!(saw_terminal_disconnect);
    assert!(saw_closed);

    Ok(())
}
