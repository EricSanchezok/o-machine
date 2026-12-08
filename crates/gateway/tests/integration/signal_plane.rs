// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for the non-exclusive `WS /v1/signal` endpoint,
//! live `SignalFilter` hot-swapping, custom signal emission (`signal.emit`) and catalog
//! introspection (`signal.list`), `exclude_self`, browser subprotocol authentication,
//! permission enforcement, and terminal `Close(1008)` stop on token revocation.

use std::time::Duration;

use gateway::{
    BotSpawnRequest, BotTalkRequest, ClientConfig, CodecKind, ExtensionEvent, GatewayError,
    OMachineClient, ReconnectPolicy, RuntimeChangeKind, ServerConfig, SignalEmitRequest,
    SignalSpec, SignalStreamEvent,
};
use kernel::gateway::TokenPolicy;
use proto::event::{Part, Priority, Source, StreamFrame};
use proto::runtime::RuntimeConfigPatch;
use proto::signal::{Signal, SignalChannel, SignalFilter, SignalTopic};
use proto::wire::{ExtensionRegistration, ExtensionServerFrame, SignalServerFrame};
use proto::{Actor, ExtensionId, ExtensionPermissions, SourceId, UpcallKind};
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

#[tokio::test]
async fn signal_hardening_mid_handshake_non_capability_extension_and_oversized_lag_degradation()
-> TestResult {
    let rig = GatewayTestRig::start_with_config(ServerConfig {
        max_ws_frame_bytes: 2_048,
        ..ServerConfig::default()
    })
    .await?;

    // P0-2: Signal-only extension (NO UpcallKind::Capability) calling subscribe_signals()
    // immediately during initial handshake must NOT emit CapabilitiesSync or die with Close(1008).
    let mut perms = ExtensionPermissions::minimal(ExtensionId::new("sigonly")?);
    perms.upcalls.insert(UpcallKind::Signal);
    rig.kernel
        .gateway()
        .set_memory_token("tok-sigonly", TokenPolicy::extension(perms))?;
    let ext_client = rig.client("tok-sigonly")?;
    let mut ext_conn = ext_client.connect_extension_resilient(ExtensionRegistration::new(
        Source::new(SourceId::new("ext:sigonly")?, "extension"),
    ));
    ext_conn
        .sender()
        .subscribe_signals(Some(SignalFilter::custom(["ops.*"])))
        .await?;

    let first_ev = timeout_op("sigonly registered", ext_conn.recv())
        .await?
        .ok_or("sigonly closed prematurely")?;
    assert!(matches!(first_ev, ExtensionEvent::Registered { .. }));

    // P1-4: Oversized custom signal (> 2 KiB max_ws_frame_bytes) degrades to Lagged / SignalLagged
    // without terminating either WS /v1/signal or WS /v1/extension with Close(1009).
    let admin = rig.client(TOKEN_FULL)?;
    let mut watcher = admin
        .connect_signals(SignalFilter::custom(["ops.*"]))
        .await?;
    let _ = admin
        .signals()
        .emit(&SignalEmitRequest::new(
            "ops.huge",
            json!({ "blob": "x".repeat(4_096) }),
        ))
        .await?;
    let _ = admin
        .signals()
        .emit(&SignalEmitRequest::new("ops.small", json!({ "ok": true })))
        .await?;

    let mut watcher_saw_lagged = false;
    let mut watcher_saw_small = false;
    for _ in 0..4 {
        let frame = timeout_op("watcher post-oversized frame", watcher.recv())
            .await?
            .ok_or("watcher closed after oversized signal")??;
        match frame {
            SignalServerFrame::Lagged {
                channel: SignalChannel::Custom,
                skipped: 1,
            } => watcher_saw_lagged = true,
            SignalServerFrame::Signal {
                signal: Signal::Custom(sig),
            } if sig.name == "ops.small" => {
                watcher_saw_small = true;
                break;
            }
            _ => {}
        }
    }
    assert!(
        watcher_saw_lagged,
        "WS /v1/signal must degrade oversized signal to Lagged"
    );
    assert!(
        watcher_saw_small,
        "WS /v1/signal must stay alive after oversized signal"
    );

    let mut ext_saw_lagged = false;
    let mut ext_saw_small = false;
    for _ in 0..4 {
        let ev = timeout_op("sigonly post-oversized event", ext_conn.recv())
            .await?
            .ok_or("sigonly closed after oversized signal")?;
        match ev {
            ExtensionEvent::Frame(ExtensionServerFrame::SignalLagged {
                channel: SignalChannel::Custom,
                skipped: 1,
            }) => ext_saw_lagged = true,
            ExtensionEvent::Frame(ExtensionServerFrame::Signal {
                signal: Signal::Custom(sig),
            }) if sig.name == "ops.small" => {
                ext_saw_small = true;
                break;
            }
            ExtensionEvent::Disconnected { error, .. } => {
                return Err(format!("sigonly unexpectedly disconnected: {error}").into());
            }
            _ => {}
        }
    }
    assert!(
        ext_saw_lagged,
        "WS /v1/extension must degrade oversized signal to SignalLagged"
    );
    assert!(
        ext_saw_small,
        "WS /v1/extension must survive mid-handshake update and oversized signal"
    );
    ext_conn.close();
    watcher.close().await;
    Ok(())
}

#[tokio::test]
async fn signal_invalid_hotswap_returns_invalid_argument_and_control_error_preserves_code()
-> TestResult {
    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_FULL)?;

    // P2-1: Invalid hot-swap Subscribe closes with Close(1007) -> InvalidArgument (NOT Unauthorized).
    let mut conn = admin
        .connect_signals(SignalFilter::topics([SignalTopic::Runtime]))
        .await?;
    conn.subscribe(SignalFilter {
        topics: vec![SignalTopic::Bots],
        custom_patterns: vec!["demo.*".to_owned()],
        bot_ids: Vec::new(),
        channel_prefix: None,
        exclude_self: false,
    })
    .await?;
    let err_frame = timeout_op("invalid hotswap error frame", conn.recv())
        .await?
        .ok_or("expected error frame before close")??;
    assert!(matches!(
        err_frame,
        SignalServerFrame::Error { ref code, .. } if code == "invalid_argument"
    ));
    let close_err = timeout_op("invalid hotswap close err", conn.recv())
        .await?
        .ok_or("expected Close(1007) error")?;
    assert!(
        matches!(close_err, Err(GatewayError::InvalidArgument(_))),
        "invalid hot-swap must map to InvalidArgument, got {close_err:?}"
    );

    // P2-1: GatewayError::Control preserves exact kernel code & retryability, and rate limit
    // preserves retry_after_secs.
    let _ = admin
        .config()
        .patch(&RuntimeConfigPatch {
            signal_max_hops: Some(1),
            signal_max_emits_per_minute: Some(1),
            ..RuntimeConfigPatch::default()
        })
        .await?;
    let mut ext_perms = ExtensionPermissions::minimal(ExtensionId::new("emitter")?);
    ext_perms.signal_emit.insert("emitter".to_owned());
    let mut ext_policy = TokenPolicy::extension(ext_perms);
    ext_policy.planes.control = true;
    rig.kernel
        .gateway()
        .set_memory_token("tok-emitter", ext_policy)?;
    let ext_client = rig.client("tok-emitter")?;
    let root = ext_client
        .signals()
        .emit(&SignalEmitRequest::new("emitter.root", json!({})))
        .await?;
    let Err(rate_err) = ext_client
        .signals()
        .emit(&SignalEmitRequest::new("emitter.second", json!({})))
        .await
    else {
        return Err("second emit must hit signal_rate_limited".into());
    };
    assert!(
        matches!(
            rate_err,
            GatewayError::RateLimited {
                retry_after_secs: Some(secs),
                ..
            } if (1..=60).contains(&secs)
        ),
        "expected RateLimited with retry_after_secs, got {rate_err:?}"
    );
    // Raise rate limit so we can verify lossless GatewayError::Control on signal_hop_limit_exceeded.
    let _ = admin
        .config()
        .patch(&RuntimeConfigPatch {
            signal_max_emits_per_minute: Some(100),
            ..RuntimeConfigPatch::default()
        })
        .await?;
    let hop1 = admin
        .signals()
        .emit(&SignalEmitRequest::new("ops.hop1", json!({})).with_parent_signal_id(root.id))
        .await?;
    let Err(hop2_err) = admin
        .signals()
        .emit(&SignalEmitRequest::new("ops.hop2", json!({})).with_parent_signal_id(hop1.id))
        .await
    else {
        return Err("hop 2 must fail with signal_hop_limit_exceeded".into());
    };
    assert_eq!(hop2_err.code(), "signal_hop_limit_exceeded");
    assert!(!hop2_err.is_retryable());
    assert!(matches!(hop2_err, GatewayError::Control { .. }));
    Ok(())
}

#[tokio::test]
async fn live_event_append_and_token_revoked_signal_flow_end_to_end() -> TestResult {
    use gateway::{EventAppendRequest, EventAppendRole, TokenRevocationReason};
    use proto::event::Part;
    use proto::permissions::{CreateTokenRequest, PlaneAccess, SyscallScope, UpcallKind};
    use proto::wire::{EXTENSION_PROTOCOL_VERSION, ExtensionRegistration, ExtensionServerFrame};
    use proto::{Map, SourceId};

    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(TOKEN_FULL)?;

    let mut rt_perms = ExtensionPermissions::minimal(ExtensionId::new("realtime")?);
    rt_perms.upcalls.insert(UpcallKind::Signal);
    rig.kernel
        .gateway()
        .set_memory_token("tok-realtime", TokenPolicy::extension(rt_perms))?;
    let mut ext_conn = rig
        .client("tok-realtime")?
        .connect_extension(ExtensionRegistration {
            protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
            source: proto::event::Source::new(SourceId::new("ext:realtime")?, "extension"),
            capability_groups: Vec::new(),
            skills: Vec::new(),
            hooks: Vec::new(),
            control_services: Vec::new(),
            signal_specs: Vec::new(),
            signal_filter: Some(SignalFilter::topics([SignalTopic::Auth])),
        })
        .await?;

    let phone = SourceId::new("dev:iphone")?;
    let minted = admin
        .tokens()
        .create(&CreateTokenRequest {
            source_id: phone.clone(),
            planes: PlaneAccess::FULL,
            label: Some("iPhone".to_owned()),
            ttl_secs: None,
            extension: None,
        })
        .await?;
    assert!(admin.tokens().revoke(&minted.summary.id).await?);

    let frame = timeout_op("ext auth signal", ext_conn.recv())
        .await?
        .ok_or("expected extension signal frame")??;
    assert_eq!(
        frame,
        ExtensionServerFrame::Signal {
            signal: Signal::TokenRevoked {
                token_id: minted.summary.id.clone(),
                source_id: phone,
                reason: TokenRevocationReason::Revoked,
                has_other_active_tokens: false,
            },
        }
    );

    let mut sig_conn = admin
        .connect_signals(SignalFilter::topics([SignalTopic::Events]))
        .await?;
    let mut voice_perms = ExtensionPermissions::minimal(ExtensionId::new("voice")?);
    voice_perms.syscalls.insert(SyscallScope::TimelineAppend);
    rig.kernel
        .gateway()
        .set_memory_token("tok-voice", TokenPolicy::extension(voice_perms))?;
    let receipt = rig
        .client("tok-voice")?
        .timeline()
        .append(&EventAppendRequest {
            timeline: "foreground".to_owned(),
            role: EventAppendRole::User,
            parts: vec![Part::text("Voice digest: moved Friday flight to Saturday.")],
            source_kind: Some("voice".to_owned()),
            source_id: None,
            interrupted: false,
            idempotency_key: Some("voice-digest-1".to_owned()),
            meta: Map::new(),
        })
        .await?;
    assert!(receipt.created && receipt.timeline == "foreground");
    assert_eq!(receipt.source_id.as_str(), "ext:voice");

    let ev_frame = timeout_op("standalone event signal", sig_conn.recv())
        .await?
        .ok_or("expected signal event")??;
    assert!(matches!(
        ev_frame,
        SignalServerFrame::Signal {
            signal: Signal::EventAppended { ref event, standalone: true },
        } if event.id == receipt.event_id
    ));
    Ok(())
}
