// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BodyEvent, BodyTransportSpec, BodyUpsertRequest, DEFAULT_EMBODIED_GROUP,
    EmbodiedControlClient as _, EmbodiedRuntimeConfig, TOOL_ATTACH, TOOL_SET_DIRECTIVE,
};
use proto::capability::{
    CapabilityCall, CapabilitySpec, InterruptPolicy, encode_remote_capability_name,
};
use proto::control::BotSpawnRequest;
use proto::event::{EventKind, Part};
use serde_json::json;
use tempfile::tempdir;

use crate::harness::{EmbodiedHarness, MockWsBody, TestResult, make_handshake, wait_until};

use crate::harness::coordination::simple_perception;

use super::count_bot_text_events;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn dialogue_formats_rfc3339_and_interrupted_work_notifies_once_across_reconnects()
-> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "talker_1".to_owned(),
            display_name: Some("Talker".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: None,
            ..Default::default()
        })
        .await?;
    let tok = harness.admin.embodied_body_token_create("talker_1").await?;
    let mut hs = make_handshake(
        "talker_1",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    hs.supports_projection_context = true;
    let body1 = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs.clone()).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("talker_1")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_dir = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    harness.oracle.push_turn(vec![
        CapabilityCall::new("t1", cap_attach, json!({ "body_id": "talker_1" })),
        CapabilityCall::new(
            "t2",
            cap_dir,
            json!({ "body_id": "talker_1", "intent": "Escort teammate", "rules": ["Stay nearby"] }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("talk-bot", "Escort")
                .with_parts(vec![Part::text("Attach and escort.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    assert!(
        wait_until(Duration::from_secs(2), || async {
            !body1.projection_contexts.lock().await.is_empty()
        })
        .await
    );
    assert_eq!(
        body1.projection_contexts.lock().await[0].intent,
        "Escort teammate"
    );

    body1
        .send_event(BodyEvent::Dialogue {
            batch_id: "chat_batch_1".to_owned(),
            pending: false,
            lines: vec![om_ext_embodied::Utterance {
                sequence: 1,
                received_at_ms: 1_797_095_708_000,
                channel: om_ext_embodied::DialogueChannel::Public,
                peer: None,
                speaker: "Kai".to_owned(),
                text: "Wait by the bridge".to_owned(),
                relevant: true,
                scene: json!({ "biome": "river" }),
            }],
        })
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            count_bot_text_events(&harness, &bot.id, "Kai: Wait by the bridge")
                .await
                .unwrap_or(0)
                >= 1
        })
        .await
    );
    assert!(count_bot_text_events(&harness, &bot.id, "2026-12-12T17:15:08Z").await? >= 1);

    // Disconnect and reconnect TWICE -> interrupted work must notify ONCE and then be deleted.
    body1.disconnect().await;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("talker_1")
                .await
                .is_ok_and(|b| !b.online)
        })
        .await
    );
    let body2 = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs.clone()).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            count_bot_text_events(&harness, &bot.id, "Connection restored for talker_1")
                .await
                .unwrap_or(0)
                == 1
        })
        .await,
        "expected interrupted work notification on first reconnect"
    );
    body2.disconnect().await;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("talker_1")
                .await
                .is_ok_and(|b| !b.online)
        })
        .await
    );
    let body3 = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_body_get("talker_1")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );
    // Send a sentinel Alert on body3 (processed on the exact same per-Body FIFO slow worker
    // strictly after `Connected` tail) so we deterministically prove no duplicate work notice ran.
    body3
        .send_event(BodyEvent::Alert {
            code: "reconnect_sentinel".to_owned(),
            urgency: om_ext_embodied::EscalationUrgency::Normal,
            halt_cerebellum: false,
            cooldown_secs: None,
            summary: "reconnect sentinel".to_owned(),
            frame_id: None,
            frame: None,
        })
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            count_bot_text_events(&harness, &bot.id, "reconnect_sentinel")
                .await
                .unwrap_or(0)
                >= 1
        })
        .await,
        "sentinel alert on body3 must arrive on Bot timeline"
    );
    assert_eq!(
        count_bot_text_events(&harness, &bot.id, "Connection restored for talker_1").await?,
        1,
        "second reconnect must never re-spam work notice"
    );

    body3.disconnect().await;
    harness.shutdown().await;
    Ok(())
}

/// Scenario 18:
/// - Private `whisper` batches render explicit `PRIVATE WHISPER` framing without leaking into
///   public conversation framing.
/// - Pre-commit `set_directive` gate intercepts when newer `relevant: true` dialogue arrives
///   mid-inference (while `Oracle::infer` is running and before `PriorityInbox` drains), ignores
///   `relevant: false` distant chatter, holds on `pending: true` until `pending: false`, and
///   succeeds immediately on the next step once watermark advances (zero infinite loop).
/// - `body.invoke_tool` propagates exact `dialogue_watermark` to Body, honors Body-returned
///   `dialogue_watermark` on the following step, and resets cleanly on reconnect.
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_18_whisper_isolation_and_precommit_dialogue_watermark_guard() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    let mut hs = make_handshake(
        "guard_body",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    hs.supports_projection_context = true;
    hs.domain_tools.push(CapabilitySpec {
        name: "pick_object".to_owned(),
        description: "Pick an object in the world.".to_owned(),
        params_schema: json!({
            "type": "object",
            "properties": { "object": { "type": "string" } },
            "required": ["object"],
            "additionalProperties": false
        }),
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
        exposure: None,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
    });
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "guard_body".to_owned(),
            display_name: Some("Guard Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: None,
            cerebellum_disabled: true,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: None,
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("guard_body")
        .await?;
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs.clone()).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("guard_body")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_dir = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    let cap_pick =
        encode_remote_capability_name(&harness.ext_source, "b_guard_body", "pick_object");

    // Step 0: Spawn Bot & attach cleanly.
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "t_attach",
        cap_attach,
        json!({ "body_id": "guard_body" }),
    )]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("guard-bot", "Guard dialogue test")
                .with_parts(vec![Part::text("Attach to guard_body.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // 1. Mid-inference private whisper (#1):
    //    Pause Oracle::infer -> send whisper #1 -> release Oracle to emit `set_directive` (old plan).
    //    `set_directive` MUST be intercepted pre-commit with `[dialogue_interrupted]` + PRIVATE WHISPER;
    //    Step 2 retries with revised intent and MUST succeed cleanly (zero loop)!
    let (step1_entered, release_step1) = harness.oracle.arm_infer_gate().await;
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "t_dir_stale",
        cap_dir.clone(),
        json!({ "body_id": "guard_body", "intent": "Mine oak wall" }),
    )]);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "t_dir_revised",
        cap_dir.clone(),
        json!({ "body_id": "guard_body", "intent": "Guard secret stash" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Start mining the oak wall.")],
            proto::event::Priority::High,
            None,
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(5), step1_entered).await??;
    body.send_event(BodyEvent::Dialogue {
        batch_id: "whisper_1".to_owned(),
        pending: false,
        lines: vec![om_ext_embodied::Utterance {
            sequence: 1,
            received_at_ms: 1_797_095_708_000,
            channel: om_ext_embodied::DialogueChannel::Whisper,
            peer: Some("Eric".to_owned()),
            speaker: "Eric".to_owned(),
            text: "Secret stash at x=12, stop mining".to_owned(),
            relevant: true,
            scene: json!({}),
        }],
    })
    .await?;
    // Follow with a FIFO perception frame on the same WS stream so `record_batch` (`latest_relevant_seq = 1`)
    // is deterministically observed before releasing `Oracle::infer`.
    body.send_perception(simple_perception(1, "sync after whisper_1", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("guard_body")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 1)
        })
        .await,
        "whisper_1 must be recorded before releasing Oracle::infer"
    );
    let _ = release_step1.send(());
    let events = harness.wait_bot_call_idle(&bot.id, "t_dir_revised").await?;

    assert!(
        wait_until(Duration::from_secs(5), || async {
            count_bot_text_events(&harness, &bot.id, "PRIVATE WHISPER from Eric")
                .await
                .unwrap_or(0)
                >= 1
                && count_bot_text_events(
                    &harness,
                    &bot.id,
                    "Private whisper received on body 'guard_body'",
                )
                .await
                .unwrap_or(0)
                    >= 1
        })
        .await,
        "whisper batch must render PRIVATE WHISPER framing on Timeline::Bot"
    );
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .bots()
                .get(&bot.id)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| r.status == kernel::store::BotStatus::Idle)
        })
        .await
    );
    let mut saw_interrupted = false;
    let mut saw_applied = false;
    for ev in &events {
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
            ..
        } = &ev.kind
        {
            let joined: String = parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            if call_id == "t_dir_stale" {
                assert!(
                    *is_error
                        && joined.contains("[dialogue_interrupted]")
                        && joined.contains("PRIVATE WHISPER from Eric")
                        && joined.contains("Secret stash at x=12, stop mining"),
                    "stale set_directive must be intercepted with whisper telemetry: {joined}"
                );
                saw_interrupted = true;
            }
            if call_id == "t_dir_revised" {
                assert!(!*is_error, "revised set_directive must succeed: {joined}");
                saw_applied = true;
            }
        }
    }
    assert!(saw_interrupted && saw_applied);
    assert_eq!(
        harness
            .admin
            .embodied_session_inspect("guard_body")
            .await?
            .directive
            .as_ref()
            .map(|d| d.intent.as_str()),
        Some("Guard secret stash")
    );

    // 2. Distant irrelevant public chatter (#2, relevant=false) arriving mid-inference must NOT
    //    intercept `set_directive`!
    let (irrel_entered, release_irrel) = harness.oracle.arm_infer_gate().await;
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "t_dir_irrel",
        cap_dir.clone(),
        json!({ "body_id": "guard_body", "intent": "Continue building" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Keep building.")],
            proto::event::Priority::High,
            None,
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(5), irrel_entered).await??;
    body.send_event(BodyEvent::Dialogue {
        batch_id: "distant_2".to_owned(),
        pending: false,
        lines: vec![om_ext_embodied::Utterance {
            sequence: 2,
            received_at_ms: 1_797_095_709_000,
            channel: om_ext_embodied::DialogueChannel::Public,
            peer: None,
            speaker: "Stranger".to_owned(),
            text: "Nice sunset over here".to_owned(),
            relevant: false,
            scene: json!({}),
        }],
    })
    .await?;
    body.send_perception(simple_perception(2, "sync after distant_2", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("guard_body")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 2)
        })
        .await
    );
    let _ = release_irrel.send(());
    let _ = harness.wait_bot_call_idle(&bot.id, "t_dir_irrel").await?;
    assert_eq!(
        harness
            .admin
            .embodied_session_inspect("guard_body")
            .await?
            .directive
            .as_ref()
            .map(|d| d.intent.as_str()),
        Some("Continue building"),
        "irrelevant distant chatter must not block set_directive"
    );

    // 3. Pending tail (`pending: true`) holds `set_directive` until `pending: false` clears it.
    let previous_batch = BodyEvent::Dialogue {
        batch_id: "split_3".to_owned(),
        pending: true,
        lines: vec![om_ext_embodied::Utterance {
            sequence: 3,
            received_at_ms: 1_797_095_710_000,
            channel: om_ext_embodied::DialogueChannel::Public,
            peer: None,
            speaker: "Eric".to_owned(),
            text: "Take the iron from the chest".to_owned(),
            relevant: true,
            scene: json!({}),
        }],
    };
    body.send_event(previous_batch.clone()).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            count_bot_text_events(&harness, &bot.id, "Take the iron from the chest")
                .await
                .unwrap_or(0)
                >= 1
        })
        .await
    );
    let _ = harness.wait_bot_idle(&bot.id).await?;
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "t_dir_pending",
        cap_dir.clone(),
        json!({ "body_id": "guard_body", "intent": "Empty iron chest" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Proceed before tail.")],
            proto::event::Priority::High,
            None,
        )
        .await?;
    let _ = harness.wait_bot_call_idle(&bot.id, "t_dir_pending").await?;
    assert_eq!(
        harness
            .admin
            .embodied_session_inspect("guard_body")
            .await?
            .directive
            .as_ref()
            .map(|d| d.intent.as_str()),
        Some("Continue building"),
        "pending=true must block premature directive update"
    );
    body.send_event(BodyEvent::Dialogue {
        batch_id: "split_4".to_owned(),
        pending: false,
        lines: vec![om_ext_embodied::Utterance {
            sequence: 4,
            received_at_ms: 1_797_095_711_000,
            channel: om_ext_embodied::DialogueChannel::Public,
            peer: None,
            speaker: "Eric".to_owned(),
            text: "Only take 5 ingots".to_owned(),
            relevant: true,
            scene: json!({}),
        }],
    })
    .await?;
    // Retrying a delayed earlier delivery must not reopen an already drained tail.
    body.send_event(previous_batch).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            count_bot_text_events(&harness, &bot.id, "Only take 5 ingots")
                .await
                .unwrap_or(0)
                >= 1
        })
        .await
    );
    let _ = harness.wait_bot_idle(&bot.id).await?;
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "t_dir_after_tail",
        cap_dir,
        json!({ "body_id": "guard_body", "intent": "Take 5 iron ingots" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Apply after tail.")],
            proto::event::Priority::High,
            None,
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;
    assert_eq!(
        harness
            .admin
            .embodied_session_inspect("guard_body")
            .await?
            .directive
            .as_ref()
            .map(|d| d.intent.as_str()),
        Some("Take 5 iron ingots")
    );

    // 4. `body.invoke_tool` propagates `dialogue_watermark` (=4) and honors Body's returned
    //    `dialogue_watermark` (=5) so the next tool call carries watermark=5!
    *body.next_tool_override.lock().await = Some((
        true,
        "[dialogue_interrupted] Stop mining!".to_owned(),
        Some(5),
    ));
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "t_pick_1",
        cap_pick.clone(),
        json!({ "object": "wall_plank" }),
    )]);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "t_pick_2",
        cap_pick.clone(),
        json!({ "object": "cobblestone" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Pick object.")],
            proto::event::Priority::High,
            None,
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;
    {
        let calls = body.tool_calls.lock().await;
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].dialogue_watermark, Some(4));
        assert_eq!(
            calls[1].dialogue_watermark,
            Some(5),
            "Body-returned dialogue_watermark must advance the next invocation's watermark"
        );
    }

    // 5. Reconnect resets watermark cleanly back to 0.
    body.disconnect().await;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("guard_body")
                .await
                .is_ok_and(|b| !b.online)
        })
        .await
    );
    let body2 = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("guard_body")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "t_pick_3",
        cap_pick,
        json!({ "object": "torch" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("Pick torch after reconnect.")],
            proto::event::Priority::High,
            None,
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;
    assert_eq!(body2.tool_calls.lock().await[0].dialogue_watermark, Some(0));

    body2.disconnect().await;
    harness.shutdown().await;
    Ok(())
}
