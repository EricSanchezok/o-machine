// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::atomic::Ordering;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BodyEvent, BodyTransportSpec, BodyUpsertRequest, DEFAULT_EMBODIED_GROUP,
    EmbodiedControlClient as _, EmbodiedRuntimeConfig, TOOL_ATTACH,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::control::BotSpawnRequest;
use proto::event::Part;
use serde_json::json;
use tempfile::tempdir;

use crate::harness::{EmbodiedHarness, MockWsBody, TestResult, make_handshake, wait_until};

use super::count_bot_text_events;

/// Verifies ADR 0047 sideband `body.activity` telemetry end-to-end:
/// 1. High-frequency `StreamFrame::Reasoning` deltas coalesce to a single `Thinking` event.
/// 2. `CapabilityCall` extracts strictly allowlisted, credential-free `tool_hint` values
///    (`exec` unwraps `om-call` skeletons, `read_skill` keeps relative path, `join_server`
///    passwords and env secrets are never exposed), and `CapabilityResult` restores `Thinking`.
/// 3. Speech tools (`*__chat`, `talk`) transition directly to `Responding` without leaking text.
/// 4. `Actor::Foreground` and unbound `Bot` streams are strictly ignored.
/// 5. Turn completion (`End` / `BotStatus::Idle`) cleanly emits `Idle`.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn sideband_brain_activity_telemetry_coalescing_scrubbing_and_isolation() -> TestResult {
    use om_ext_embodied::BodyActivityPhase;
    use proto::event::StreamFrame;
    use proto::signal::Signal;
    use proto::{Actor, BotId};

    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "mc_activity".to_owned(),
            display_name: Some("Activity Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            cerebellum_disabled: true,
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("mc_activity")
        .await?;
    let hs = make_handshake(
        "mc_activity",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("mc_activity")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "act_att",
        cap_attach,
        json!({ "body_id": "mc_activity" }),
    )]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("activity-bot", "Verify sideband body.activity")
                .with_parts(vec![Part::text("Attach to mc_activity.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            if harness.bot_idle_signals_handled.load(Ordering::Acquire) < 1 {
                return false;
            }
            let acts = body.activities.lock().await;
            acts.is_empty()
                || acts
                    .last()
                    .is_some_and(|ev| ev.phase == BodyActivityPhase::Idle)
        })
        .await,
        "attach turn activity stream must settle at Idle before clearing"
    );
    body.activities.lock().await.clear();

    let signals = harness.kernel.signals();

    // 1. Unbound bot and Foreground streams MUST be completely ignored (FIFO Signal::Stream order
    //    guarantees turn 901/902 are processed strictly before turn 42 below).
    let bot_actor = |id: &BotId| Actor::Bot {
        id: id.clone(),
        name: "activity-bot".to_owned(),
        role: Some("test".to_owned()),
        hop: 0,
    };
    let other_bot = BotId::new("bot_unbound_other")?;
    signals.publish(Signal::Stream {
        actor: Actor::Foreground,
        turn_id: 901,
        frame: StreamFrame::Reasoning {
            text: "foreground private thought".to_owned(),
        },
    });
    signals.publish(Signal::Stream {
        actor: bot_actor(&other_bot),
        turn_id: 902,
        frame: StreamFrame::CapabilityCall {
            call_id: "c_other".to_owned(),
            name: "ext_workspace_ws__exec".to_owned(),
            args: json!({ "cmd": "python3 secret.py" }),
        },
    });

    // 2. Burst of 12 Reasoning deltas for bound Bot must coalesce into ONE `Thinking` frame.
    for idx in 0..12 {
        signals.publish(Signal::Stream {
            actor: bot_actor(&bot.id),
            turn_id: 42,
            frame: StreamFrame::Reasoning {
                text: format!("secret reasoning token #{idx}"),
            },
        });
    }
    // 3. Exec calling `om-call` with env secret prefix -> scrubbed skeleton, secret dropped.
    signals.publish(Signal::Stream {
        actor: bot_actor(&bot.id),
        turn_id: 42,
        frame: StreamFrame::CapabilityCall {
            call_id: "c_exec".to_owned(),
            name: "ext_workspace_ws__exec".to_owned(),
            args: json!({
                "cmd": "API_KEY=supersecret om-call -o json minecraft design_blueprint --dry-run --draft @/tmp/plan.json"
            }),
        },
    });
    // 4. `join_server` with password -> `tool_hint` MUST be None (never exposes password).
    signals.publish(Signal::Stream {
        actor: bot_actor(&bot.id),
        turn_id: 42,
        frame: StreamFrame::CapabilityCall {
            call_id: "c_join".to_owned(),
            name: "ext_embodied_b_minecraft__join_server".to_owned(),
            args: json!({ "host": "1.2.3.4", "password": "top_secret_password_123" }),
        },
    });
    signals.publish(Signal::Stream {
        actor: bot_actor(&bot.id),
        turn_id: 42,
        frame: StreamFrame::CapabilityResult {
            call_id: "c_join".to_owned(),
            name: "ext_embodied_b_minecraft__join_server".to_owned(),
            parts: Vec::new(),
            is_error: false,
            staged: false,
        },
    });
    signals.publish(Signal::Stream {
        actor: bot_actor(&bot.id),
        turn_id: 42,
        frame: StreamFrame::CapabilityResult {
            call_id: "c_exec".to_owned(),
            name: "ext_workspace_ws__exec".to_owned(),
            parts: Vec::new(),
            is_error: false,
            staged: false,
        },
    });
    // 5. `read_skill` -> safe relative path; then `chat` -> `Responding` with no message leakage.
    signals.publish(Signal::Stream {
        actor: bot_actor(&bot.id),
        turn_id: 42,
        frame: StreamFrame::CapabilityCall {
            call_id: "c_skill".to_owned(),
            name: "read_skill".to_owned(),
            args: json!({
                "name": "minecraft-ops",
                "path": "references/building-and-architecture.md"
            }),
        },
    });
    signals.publish(Signal::Stream {
        actor: bot_actor(&bot.id),
        turn_id: 42,
        frame: StreamFrame::CapabilityResult {
            call_id: "c_skill".to_owned(),
            name: "read_skill".to_owned(),
            parts: Vec::new(),
            is_error: false,
            staged: false,
        },
    });
    signals.publish(Signal::Stream {
        actor: bot_actor(&bot.id),
        turn_id: 42,
        frame: StreamFrame::CapabilityCall {
            call_id: "c_chat".to_owned(),
            name: "ext_embodied_b_minecraft__chat".to_owned(),
            args: json!({ "message": "private whisper secret text" }),
        },
    });
    signals.publish(Signal::Stream {
        actor: bot_actor(&bot.id),
        turn_id: 42,
        frame: StreamFrame::End { event_id: Some(1) },
    });

    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.activities
                .lock()
                .await
                .last()
                .is_some_and(|ev| ev.phase == BodyActivityPhase::Idle)
        })
        .await,
        "activity stream must terminate cleanly at Idle"
    );

    let events = body.activities.lock().await.clone();
    let serialized = serde_json::to_string(&events)?;
    assert!(
        !serialized.contains("secret reasoning")
            && !serialized.contains("supersecret")
            && !serialized.contains("top_secret_password_123")
            && !serialized.contains("private whisper")
            && !serialized.contains("secret.py"),
        "body.activity must never leak reasoning text, passwords, env secrets, unbound streams, or chat bodies: {serialized}"
    );
    assert_eq!(events[0].phase, BodyActivityPhase::Thinking);
    assert_eq!(events[1].phase, BodyActivityPhase::ToolRunning);
    assert_eq!(
        events[1].tool_name.as_deref(),
        Some("ext_workspace_ws__exec")
    );
    assert_eq!(
        events[1].tool_hint.as_deref(),
        Some("om-call minecraft design_blueprint dry_run")
    );
    assert_eq!(events[2].phase, BodyActivityPhase::ToolRunning);
    assert_eq!(
        events[2].tool_name.as_deref(),
        Some("ext_embodied_b_minecraft__join_server")
    );
    assert_eq!(events[2].tool_hint, None);
    assert!(
        events.iter().any(|ev| {
            ev.phase == BodyActivityPhase::ToolRunning
                && ev.tool_name.as_deref() == Some("read_skill")
                && ev.tool_hint.as_deref()
                    == Some("minecraft-ops/references/building-and-architecture.md")
        }),
        "read_skill hint must preserve safe relative reference path"
    );
    assert!(
        events
            .iter()
            .any(|ev| ev.phase == BodyActivityPhase::Responding),
        "chat tool call must transition to Responding"
    );
    assert_eq!(
        events.last().map(|ev| ev.phase),
        Some(BodyActivityPhase::Idle)
    );

    body.disconnect().await;
    harness.shutdown().await;
    Ok(())
}

/// Scenario 39: Per-alert additive `cooldown_secs` override on `BodyEvent::Alert`:
/// - Alerts omitting `cooldown_secs` retain `runtime_config.escalation_cooldown_secs` (30s global),
///   throttling rapid repeating sensor alerts (`low_health_danger`).
/// - Discrete alerts specifying `cooldown_secs: Some(2)` wake the Bot on consecutive turns `< 30s`
///   apart while still throttling immediate duplicates within the 2s floor.
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_39_alert_per_event_cooldown_override() -> TestResult {
    let tmp = tempdir()?;
    let cfg = EmbodiedRuntimeConfig {
        escalation_cooldown_secs: 30,
        ..EmbodiedRuntimeConfig::default()
    };
    let harness = EmbodiedHarness::start(tmp.path(), cfg).await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "chess_body".to_owned(),
            display_name: Some("Chess Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(10),
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("chess_body")
        .await?;
    let hs = make_handshake(
        "chess_body",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("chess_body")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "a1",
        cap_attach,
        json!({ "body_id": "chess_body" }),
    )]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("chess-bot", "Test alert cooldown override")
                .with_parts(vec![Part::text("Attach chess_body.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // 1. Default sensor alert (cooldown_secs = None): 2 rapid alerts -> only 1 delivered.
    body.send_event(BodyEvent::Alert {
        code: "low_health_danger".to_owned(),
        urgency: om_ext_embodied::EscalationUrgency::High,
        halt_cerebellum: false,
        cooldown_secs: None,
        summary: "low_hp_first".to_owned(),
        frame_id: None,
        frame: None,
    })
    .await?;
    assert!(
        wait_until(Duration::from_secs(10), || async {
            count_bot_text_events(&harness, &bot.id, "low_hp_first")
                .await
                .unwrap_or(0)
                >= 1
        })
        .await
    );
    let _ = harness.wait_bot_idle(&bot.id).await?;

    body.send_event(BodyEvent::Alert {
        code: "low_health_danger".to_owned(),
        urgency: om_ext_embodied::EscalationUrgency::High,
        halt_cerebellum: false,
        cooldown_secs: None,
        summary: "low_hp_second_suppressed".to_owned(),
        frame_id: None,
        frame: None,
    })
    .await?;

    // 2. Discrete turn alert (cooldown_secs = Some(2)): send 1st and immediate duplicate
    //    back-to-back on the wire-ordered WS before waiting on Bot delivery/idle so CI jitter
    //    never outruns the 2s suppression window, then send 3rd after >= 2.2s (well inside
    //    the global 30s cooldown) to verify delivery.
    body.send_event(BodyEvent::Alert {
        code: "interactive_turn".to_owned(),
        urgency: om_ext_embodied::EscalationUrgency::High,
        halt_cerebellum: false,
        cooldown_secs: Some(2),
        summary: "turn_one_e4".to_owned(),
        frame_id: None,
        frame: None,
    })
    .await?;
    body.send_event(BodyEvent::Alert {
        code: "interactive_turn".to_owned(),
        urgency: om_ext_embodied::EscalationUrgency::High,
        halt_cerebellum: false,
        cooldown_secs: Some(2),
        summary: "turn_duplicate_within_cooldown".to_owned(),
        frame_id: None,
        frame: None,
    })
    .await?;
    assert!(
        wait_until(Duration::from_secs(10), || async {
            count_bot_text_events(&harness, &bot.id, "turn_one_e4")
                .await
                .unwrap_or(0)
                >= 1
        })
        .await
    );
    let admitted_upper_bound = tokio::time::Instant::now();
    let _ = harness.wait_bot_idle(&bot.id).await?;

    let cooldown_clear_at = admitted_upper_bound + Duration::from_millis(2_200);
    tokio::time::sleep_until(cooldown_clear_at).await;

    body.send_event(BodyEvent::Alert {
        code: "interactive_turn".to_owned(),
        urgency: om_ext_embodied::EscalationUrgency::High,
        halt_cerebellum: false,
        cooldown_secs: Some(2),
        summary: "turn_two_nf3".to_owned(),
        frame_id: None,
        frame: None,
    })
    .await?;
    assert!(
        wait_until(Duration::from_secs(10), || async {
            count_bot_text_events(&harness, &bot.id, "turn_two_nf3")
                .await
                .unwrap_or(0)
                >= 1
        })
        .await,
        "second interactive_turn alert after 2s override must bypass global 30s cooldown"
    );
    let _ = harness.wait_bot_idle(&bot.id).await?;

    assert_eq!(
        count_bot_text_events(&harness, &bot.id, "low_hp_second_suppressed").await?,
        0,
        "default sensor alert within 30s cooldown must stay suppressed"
    );
    assert_eq!(
        count_bot_text_events(&harness, &bot.id, "turn_duplicate_within_cooldown").await?,
        0,
        "duplicate discrete alert inside its 2s cooldown override must stay suppressed"
    );

    body.disconnect().await;
    harness.shutdown().await;
    Ok(())
}
