// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for the non-exclusive `WS /v1/signal` endpoint,
//! live `SignalFilter` hot-swapping, custom signal emission (`signal.emit`) and catalog
//! introspection (`signal.list`), `exclude_self`, browser subprotocol authentication,
//! permission enforcement, and terminal `Close(1008)` stop on token revocation.

use std::time::Duration;

use gateway::{
    BotSpawnRequest, BotTalkRequest, ClientConfig, CodecKind, GatewayError, OMachineClient,
    ReconnectPolicy, RuntimeChangeKind, SignalEmitRequest, SignalSpec, SignalStreamEvent,
};
use kernel::gateway::TokenPolicy;
use proto::event::{Part, Priority, Source};
use proto::runtime::RuntimeConfigPatch;
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::{ExtensionRegistration, SignalServerFrame, StreamFrame};
use proto::{Actor, ExtensionId, ExtensionPermissions, SourceId};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    GatewayTestRig, ScriptedStep, TOKEN_CONTROL, TOKEN_DATA, TOKEN_FULL, text_turn, timeout_op,
};

#[tokio::test]
async fn signal_plane_multi_window_non_exclusive_filter_hotswap_and_runtime_signals() -> TestResult
{
    let rig = GatewayTestRig::start().await?;
    let full_client = rig.client(TOKEN_FULL)?;

    // 1. Keep an active WS /v1/extension node on the SAME SourceId (`ops:root`).
    let ext_source = Source::new(SourceId::new("ops:root")?, "node");
    let ext_conn = full_client
        .connect_extension(ExtensionRegistration::new(ext_source))
        .await?;

    // 2. Open TWO concurrent WS /v1/signal connections on the exact same SourceId & token:
    //    one using standard Authorization header (JSON), one using browser subprotocol + gzip.
    let mut sig_runtime = full_client
        .connect_signals(SignalFilter::topics([SignalTopic::Runtime]))
        .await?;

    let mut browser_cfg = ClientConfig::new(&rig.base_url, TOKEN_FULL);
    browser_cfg.auth_via_subprotocol = true;
    browser_cfg.codec = CodecKind::GzipJson;
    let browser_client = OMachineClient::new(browser_cfg)?;
    let mut sig_bot = browser_client
        .connect_signals(SignalFilter::topics([SignalTopic::Bots]))
        .await?;
    assert_eq!(sig_bot.codec(), CodecKind::GzipJson);

    // Extension session must remain undisturbed (non-exclusive).
    assert_eq!(
        full_client
            .status()
            .await?
            .metrics
            .active_extension_sessions,
        1,
        "WS /v1/signal must never displace WS /v1/extension"
    );

    // 3. Runtime invalidation broadcast reaches `sig_runtime` on config.patch.
    let _patched = full_client
        .config()
        .patch(&RuntimeConfigPatch {
            max_static_slot_bytes: Some(48 * 1024),
            ..Default::default()
        })
        .await?;
    let runtime_frame = timeout_op("runtime changed frame", sig_runtime.recv())
        .await?
        .ok_or("sig_runtime closed prematurely")??;
    assert_eq!(
        runtime_frame,
        SignalServerFrame::Signal {
            signal: Signal::RuntimeChanged {
                kind: RuntimeChangeKind::Config,
            },
        }
    );

    // 4. Spawn a specialist Bot, hot-swap `sig_bot`'s filter live to watch its Stream + Bots,
    //    talk to the Bot, and assert live streaming deltas arrive over WS /v1/signal.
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
    let hot_filter = SignalFilter::topics([SignalTopic::Stream, SignalTopic::Bots])
        .with_bot_ids([bot_id.clone()]);
    sig_bot.subscribe(hot_filter.clone()).await?;
    loop {
        let frame = timeout_op("resubscribe ack", sig_bot.recv())
            .await?
            .ok_or("sig_bot closed during hot-swap")??;
        if let SignalServerFrame::Subscribed { filter } = frame {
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

    let (streamed_text, saw_bot_status) = collect_bot_stream(&mut sig_bot, &bot_id).await?;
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
    sig_runtime.close().await;
    sig_bot.close().await;
    Ok(())
}

async fn collect_bot_stream(
    sig_bot: &mut gateway::SignalConnection,
    bot_id: &proto::BotId,
) -> Result<(String, bool), Box<dyn std::error::Error>> {
    let mut streamed_text = String::new();
    let mut saw_bot_status = false;
    for _ in 0..32 {
        let frame = timeout_op("bot stream/status signal", sig_bot.recv())
            .await?
            .ok_or("sig_bot closed while watching bot")??;
        let SignalServerFrame::Signal { signal } = frame else {
            continue;
        };
        match signal {
            Signal::Stream {
                frame: StreamFrame::Text { text },
                ..
            } => streamed_text.push_str(&text),
            Signal::BotStatusChanged { bot_id: ev_bot, .. } if ev_bot == *bot_id => {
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

async fn recv_custom_signal(
    conn: &mut gateway::SignalConnection,
    label: &str,
) -> Result<proto::signal::CustomSignal, Box<dyn std::error::Error>> {
    let frame = timeout_op(label, conn.recv())
        .await?
        .ok_or_else(|| format!("{label} closed"))??;
    let SignalServerFrame::Signal {
        signal: Signal::Custom(sig),
    } = frame
    else {
        return Err(format!("expected Custom signal for {label}, got {frame:?}").into());
    };
    Ok(*sig)
}

#[tokio::test]
async fn signal_plane_supports_custom_signals_catalog_exclude_self_and_pattern_validation()
-> TestResult {
    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    let full = rig.client(TOKEN_FULL)?;

    // 1. Register an extension declaring `signal_emit = ["demo"]` and a live `SignalSpec`.
    let ext_id = ExtensionId::new("demo")?;
    let ext_source = Source::new(ext_id.source_id(), "extension");
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.signal_emit.insert("demo".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-demo-sig", TokenPolicy::extension(perms))?;
    let demo_client = rig.client("tok-demo-sig")?;
    let demo_conn = demo_client
        .connect_extension(
            ExtensionRegistration::new(ext_source).with_signal_specs(vec![
                SignalSpec::new("demo.ping").with_description("Health ping signal"),
            ]),
        )
        .await?;

    // Live catalog (`signal.list`) exposes the mounted SignalSpec.
    let specs = admin.signals().list().await?;
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "demo.ping");
    assert_eq!(specs[0].description, "Health ping signal");

    // 2. Open two WS /v1/signal watchers on `custom` topic:
    //    - `watch_all` (on TOKEN_CONTROL) receives everything matching `demo.*`
    //    - `watch_no_self` (on TOKEN_FULL with exclude_self=true) skips signals emitted by TOKEN_FULL.
    let mut watch_all = admin
        .connect_signals(SignalFilter::custom(["demo.*"]))
        .await?;
    let mut watch_no_self = full
        .connect_signals(SignalFilter::custom(["demo.*"]).with_exclude_self(true))
        .await?;

    // Emit from TOKEN_FULL -> reaches `watch_all`, suppressed by `exclude_self` on `watch_no_self`.
    let full_receipt = full
        .signals()
        .emit(&SignalEmitRequest {
            name: "demo.from_full".to_owned(),
            payload: json!({ "origin": "full" }),
            parent_signal_id: None,
        })
        .await?;
    assert_eq!(full_receipt.hop, 0);
    assert_eq!(full_receipt.correlation_id, full_receipt.id);

    // Emit from extension `demo` -> reaches BOTH `watch_all` and `watch_no_self`.
    let ext_receipt = demo_client
        .signals()
        .emit_simple("demo.ping", json!({ "seq": 1 }))
        .await?;
    assert_eq!(ext_receipt.name, "demo.ping");

    let sig1 = recv_custom_signal(&mut watch_all, "watch_all first").await?;
    assert_eq!(sig1.id, full_receipt.id);
    assert_eq!(sig1.name, "demo.from_full");

    let sig2 = recv_custom_signal(&mut watch_all, "watch_all second").await?;
    assert_eq!(sig2.id, ext_receipt.id);
    assert_eq!(
        sig2.source,
        Actor::Extension {
            id: ExtensionId::new("demo")?
        }
    );

    // `watch_no_self` must receive `demo.ping` directly (having skipped `demo.from_full`).
    let sig_filtered = recv_custom_signal(&mut watch_no_self, "watch_no_self first").await?;
    assert_eq!(sig_filtered.id, ext_receipt.id);
    assert_eq!(sig_filtered.name, "demo.ping");

    // 3. Invalid custom pattern rejected both on initial connect AND on live hot-swap.
    assert!(
        admin
            .connect_signals(SignalFilter::custom(["bot.*"]))
            .await
            .is_err(),
        "reserved namespace pattern 'bot.*' must be rejected on connect"
    );
    watch_all
        .subscribe(SignalFilter::custom(["INVALID..PAT"]))
        .await?;
    let err_frame = timeout_op("hot-swap error frame", watch_all.recv())
        .await?
        .ok_or("watch_all closed before error")??;
    assert!(
        matches!(err_frame, SignalServerFrame::Error { .. }),
        "expected Error frame on invalid hot-swap pattern, got {err_frame:?}"
    );

    demo_conn.close().await;
    watch_all.close().await;
    watch_no_self.close().await;
    Ok(())
}

#[tokio::test]
async fn signal_plane_enforces_permissions_and_stops_resilient_client_on_token_revocation()
-> TestResult {
    let rig = GatewayTestRig::start().await?;

    // 1. DATA_ONLY token (no control plane) -> 403 Forbidden.
    let data_client = rig.client(TOKEN_DATA)?;
    let Err(err) = data_client
        .connect_signals(SignalFilter::topics([SignalTopic::Runtime]))
        .await
    else {
        return Err("expected DATA_ONLY token to be rejected on WS /v1/signal".into());
    };
    assert!(
        matches!(err, GatewayError::Forbidden(_)),
        "expected Forbidden for data-only token, got {err:?}"
    );

    // 2. Extension-bound token (even if planes.control were true) -> 403 Forbidden.
    let mut ext_policy = TokenPolicy::extension(ExtensionPermissions::minimal(ExtensionId::new(
        "ext-sig-denied",
    )?));
    ext_policy.planes.control = true;
    let ext_tok = "tok-ext-sig-denied";
    rig.kernel.gateway().set_memory_token(ext_tok, ext_policy)?;
    let ext_client = rig.client(ext_tok)?;
    let Err(err) = ext_client
        .connect_signals(SignalFilter::topics([SignalTopic::Runtime]))
        .await
    else {
        return Err("expected extension token to be rejected on WS /v1/signal".into());
    };
    assert!(
        matches!(err, GatewayError::Forbidden(_)),
        "expected Forbidden for extension token, got {err:?}"
    );

    // 3. Dedicated revocable control token -> ResilientSignalConnection connects, then stops
    //    immediately on Close(1008) when revoked (no infinite reconnect loop).
    let admin = rig.client(TOKEN_CONTROL)?;
    let revocable_id = "tok-sig-revocable-id";
    let revocable_secret = "tok-sig-revocable-secret";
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
        watcher_client.connect_signals_resilient(SignalFilter::topics([SignalTopic::Runtime]));

    let first = timeout_op("resilient initial subscribed", stream.recv())
        .await?
        .ok_or("resilient signal stream closed before Subscribed")?;
    assert!(matches!(
        first,
        SignalStreamEvent::Subscribed {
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
        let Some(ev) = timeout_op("post-revoke signal event", stream.recv()).await? else {
            break;
        };
        match ev {
            SignalStreamEvent::Disconnected { will_retry, .. } => {
                assert!(
                    !will_retry,
                    "revoked token Close(1008) must NOT trigger reconnect"
                );
                saw_terminal_disconnect = true;
            }
            SignalStreamEvent::Closed => {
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
