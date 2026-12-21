// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Bot timeline outlives the extension process.

use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BodyEvent, BodyTransportSpec, BodyUpsertRequest, DEFAULT_EMBODIED_GROUP,
    DialogueChannel, EmbodiedControlClient as _, EmbodiedRuntimeConfig, EscalationUrgency,
    SessionEmergencyStopRequest, SessionState, TOOL_ATTACH, Utterance,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::control::BotSpawnRequest;
use proto::event::{EventKind, Part, Priority};
use serde_json::json;
use tempfile::tempdir;

use crate::harness::{EmbodiedHarness, MockWsBody, TestResult, make_handshake, wait_until};

async fn attach(
    harness: &EmbodiedHarness,
    id: &str,
) -> Result<(MockWsBody, proto::BotId), Box<dyn std::error::Error + Send + Sync>> {
    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: id.to_owned(),
            transport: BodyTransportSpec::ReverseWs,
            cerebellum_disabled: true,
            max_rate_hz_override: Some(10),
            ..Default::default()
        })
        .await?;
    let tok = harness.admin.embodied_body_token_create(id).await?;
    let hs = make_handshake(id, false, vec![ActionMode::DiscreteChoice], Vec::new());
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get(id)
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );
    let attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "attach",
        attach,
        json!({"body_id": id}),
    )]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("operator", "Watch the gripper")
                .with_parts(vec![Part::text("Attach.")]),
        )
        .await?;
    harness.wait_bot_idle(&bot.id).await?;
    Ok((body, bot.id))
}

async fn expect_notice(harness: &EmbodiedHarness, bot: &proto::BotId, text: &str) -> TestResult {
    let find_delivery = |ev: &proto::event::Event| match &ev.kind {
        EventKind::User { parts, .. }
            if parts
                .iter()
                .any(|part| part.as_text().is_some_and(|s| s.contains(text))) =>
        {
            ev.idempotency_key.clone()
        }
        _ => None,
    };
    let delivered = wait_until(Duration::from_secs(3), || async {
        harness
            .bot_events(bot)
            .await
            .is_ok_and(|events| events.iter().any(|ev| find_delivery(ev).is_some()))
    })
    .await;
    assert!(delivered, "missing {text} from the bound Bot timeline");
    let key = harness
        .bot_events(bot)
        .await?
        .iter()
        .find_map(find_delivery)
        .ok_or("missing delivery key")?;
    // Retrying the delivery must still deduplicate.
    assert!(
        !harness
            .kernel
            .bots()
            .talk(
                &BotSender::Agent(Caller::Foreground),
                bot,
                vec![Part::text(text)],
                Priority::Normal,
                Some(key)
            )
            .await?
    );
    Ok(())
}

#[tokio::test]
async fn fresh_notices_survive_a_reused_session_revision() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;
    let id = "gripper";
    let (body, bot) = attach(&harness, id).await?;
    let revision = harness
        .admin
        .embodied_session_inspect(id)
        .await?
        .directive_revision;
    // Committed notices from the previous runtime, including its first escalation.
    for key in [
        format!("embodied:esc:{id}:pressure:{revision}:1"),
        format!("embodied:opstop:{id}:{}", revision + 1),
    ] {
        assert!(
            harness
                .kernel
                .bots()
                .talk(
                    &BotSender::Agent(Caller::Foreground),
                    &bot,
                    vec![Part::text("Earlier run")],
                    Priority::Normal,
                    Some(key)
                )
                .await?
        );
        harness.wait_bot_idle(&bot).await?;
    }
    body.send_event(BodyEvent::Alert {
        code: "pressure".to_owned(),
        urgency: EscalationUrgency::High,
        halt_cerebellum: false,
        cooldown_secs: Some(0),
        summary: "Load changed".to_owned(),
        frame_id: None,
        frame: None,
    })
    .await?;
    expect_notice(&harness, &bot, "Load changed").await?;
    harness
        .admin
        .embodied_session_emergency_stop(&SessionEmergencyStopRequest {
            body_id: Some(id.to_owned()),
            reason: Some("Physical stop".to_owned()),
        })
        .await?;
    assert_eq!(
        harness.admin.embodied_session_inspect(id).await?.state,
        SessionState::PausedByHuman
    );
    expect_notice(&harness, &bot, "Physical stop").await?;
    body.disconnect().await;
    harness.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn accepted_identifiers_fit_the_bot_inbox() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;
    let id = "g".repeat(64);
    let (body, bot) = attach(&harness, &id).await?;
    body.send_event(BodyEvent::Dialogue {
        batch_id: "b".repeat(64),
        pending: false,
        lines: vec![Utterance {
            sequence: 1,
            received_at_ms: 1_797_095_708_000,
            channel: DialogueChannel::Public,
            peer: None,
            speaker: "Kai".to_owned(),
            text: "Release the lever".to_owned(),
            relevant: true,
            scene: json!({}),
        }],
    })
    .await?;
    expect_notice(&harness, &bot, "Kai: Release the lever").await?;
    body.send_event(BodyEvent::Alert {
        code: "c".repeat(64),
        urgency: EscalationUrgency::Normal,
        halt_cerebellum: false,
        cooldown_secs: Some(0),
        summary: "End of travel".to_owned(),
        frame_id: None,
        frame: None,
    })
    .await?;
    expect_notice(&harness, &bot, "End of travel").await?;
    body.disconnect().await;
    harness.shutdown().await;
    Ok(())
}

fn dialogue(sequence: u64, pending: bool) -> BodyEvent {
    BodyEvent::Dialogue {
        batch_id: format!("batch_{sequence}"),
        pending,
        lines: vec![Utterance {
            sequence,
            received_at_ms: 1_797_095_708_000,
            channel: DialogueChannel::Public,
            peer: None,
            speaker: "Kai".to_owned(),
            text: format!("message [{sequence}]"),
            relevant: true,
            scene: json!({}),
        }],
    }
}

#[tokio::test]
async fn dialogue_recovers_after_queue_pressure_and_exhausted_retries() -> TestResult {
    use crate::harness::{BarrierGate, coordination::simple_perception, inbox::StalledInbox};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = tempdir()?;
    let mut storage = storage::StorageBundle::in_memory();
    let (gate, entered, release) = BarrierGate::pair();
    let inbox = Arc::new(StalledInbox {
        inner: storage.events,
        first_attempt: tokio::sync::Mutex::new(Some(gate)),
        attempts: AtomicUsize::new(0),
    });
    storage.events = inbox.clone();
    let harness =
        EmbodiedHarness::start_with_storage(tmp.path(), EmbodiedRuntimeConfig::default(), storage)
            .await?;
    let id = "speaker";
    let (body, bot) = attach(&harness, id).await?;
    body.send_event(dialogue(1, false)).await?;
    tokio::time::timeout(Duration::from_secs(3), entered).await??;
    // While batch 1 is blocked, 2..=33 fit the FIFO and 34 must be retried later.
    for seq in 2..=34 {
        body.send_event(dialogue(seq, seq == 34)).await?;
    }
    body.send_perception(simple_perception(1, "FIFO barrier", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect(id)
                .await
                .is_ok_and(|session| session.last_perception_sequence == 1)
        })
        .await
    );
    release.send(()).map_err(|()| "inbox gate closed")?;
    expect_notice(&harness, &bot, "message [33]").await?;
    assert_eq!(inbox.attempts.load(Ordering::Relaxed), 3);
    body.send_event(dialogue(35, false)).await?;
    expect_notice(&harness, &bot, "message [35]").await?;
    let count = |events: &[proto::event::Event], seq: u64| {
        events
            .iter()
            .filter(|e| {
                e.idempotency_key
                    .as_ref()
                    .is_some_and(|key| key.ends_with(&format!(":batch_{seq}")))
            })
            .count()
    };
    let events = harness.bot_events(&bot).await?;
    assert_eq!(count(&events, 1), 0);
    assert_eq!(count(&events, 34), 0);

    for seq in [34, 1] {
        body.send_event(dialogue(seq, seq == 34)).await?;
        expect_notice(&harness, &bot, &format!("message [{seq}]")).await?;
    }
    // A second replay must not create a new Bot message.
    for seq in [34, 1, 36] {
        body.send_event(dialogue(seq, seq == 34)).await?;
    }
    expect_notice(&harness, &bot, "message [36]").await?;
    let events = harness.bot_events(&bot).await?;
    assert_eq!(count(&events, 1), 1);
    assert_eq!(count(&events, 34), 1);
    body.disconnect().await;
    harness.shutdown().await;
    Ok(())
}
