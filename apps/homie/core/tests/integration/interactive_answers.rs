// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_core::HomieRuntime;
use o_machine_homie_core::contract::{ChatPart, HomieEvent, SendMessageInput};
use om_ext_ui::{
    client::{AnswerRequest, Interaction},
    contract::Answer,
};
use proto::{control::BotSpawnRequest, event::Part};
use serde_json::json;

use crate::{
    TestResult,
    harness::{HomieTestRig, ScriptedStep, call_turn, text_turn, wait_for_event_or_live},
};

#[tokio::test]
async fn a_presentation_survives_delivery_without_sharing_edits_or_credentials() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let (dir, runtime, mut events) = rig.pair_fresh_homie("reader").await?;
    let admin = rig.admin_client()?;
    let document = Answer::compile(
        r#"<Toggle id="weekend" label="Weekend"/><Text when="weekend">Closed</Text>"#,
        Vec::new(),
    )?
    .document(Vec::new())?;
    let reference = admin.blobs().upload_presentation(&document).await?;
    let source = runtime.machine_snapshot().machines[0].source_id.clone();
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "answer",
        "send",
        json!({"target":source, "text":"Closed on weekends.", "presentation":reference.blob_id}),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));
    runtime
        .send_message(&SendMessageInput {
            text: "Check opening times".into(),
            upload_ids: vec![],
            urgent: false,
            reply_to: None,
        })
        .await?;
    wait_for_presentation(&runtime, &mut events, reference.blob_id.as_str()).await?;

    let generation = runtime
        .machine_snapshot()
        .session
        .ok_or("missing session")?;
    let event_id = runtime
        .chat_snapshot()
        .messages
        .last()
        .ok_or("missing reply")?
        .id
        .clone();
    let request = |change: bool| AnswerRequest {
        thread: "main".into(),
        event_id: event_id.clone(),
        document_id: reference.blob_id.clone(),
        revision: change.then(|| "0".into()),
        interaction: change.then(|| Interaction::Change {
            id: "weekend".into(),
            value: json!(true),
        }),
    };
    let initial = runtime
        .interactive_answer(&generation, request(false))
        .await?;
    assert_eq!(initial.elements.len(), 1);
    let view = runtime
        .interactive_answer(&generation, request(true))
        .await?;
    assert_eq!(view.elements[1]["text"], "Closed");
    assert!(
        runtime
            .interactive_answer(&generation, request(true))
            .await
            .is_err()
    );
    assert_eq!(
        runtime
            .interactive_answer(&generation, request(false))
            .await?
            .revision,
        "1"
    );
    assert!(
        runtime
            .interactive_answer("expired", request(false))
            .await
            .is_err()
    );

    verify_fresh_bot_copy(&rig, &runtime, &generation, &reference, request(false)).await?;

    let fresh = verify_reconnect(&runtime, &generation, || request(false)).await?;

    let choices = dir.path().join("answer-choices");
    assert!(choices.read_dir()?.next().is_some());
    runtime.remove_machine("reader").await?;
    assert!(runtime.machine_snapshot().answer_session.is_none());
    assert!(choices.read_dir()?.next().is_none());
    assert!(
        runtime
            .interactive_answer(&fresh, request(false))
            .await
            .is_err()
    );
    runtime.shutdown().await;
    Ok(())
}

async fn wait_for_presentation(
    runtime: &HomieRuntime,
    events: &mut tokio::sync::broadcast::Receiver<HomieEvent>,
    expected_doc_id: &str,
) -> TestResult {
    let has_presentation = |chat: &o_machine_homie_core::contract::ChatSnapshot| {
        chat.messages.iter().any(|m| {
            matches!(
                &m.parts[..],
                [ChatPart::Text { .. }, ChatPart::Presentation { document_id }]
                    if document_id == expected_doc_id
            )
        })
    };
    wait_for_event_or_live(
        events,
        "presentation delivered",
        || has_presentation(&runtime.chat_snapshot()).then_some(()),
        |event| {
            matches!(event, HomieEvent::ChatChanged(ref chat) if has_presentation(chat))
                .then_some(())
        },
    )
    .await
}

async fn verify_reconnect(
    runtime: &HomieRuntime,
    generation: &str,
    read: impl Fn() -> AnswerRequest,
) -> TestResult<String> {
    let scope = runtime
        .machine_snapshot()
        .answer_session
        .ok_or("missing answer lifetime")?;
    let next = runtime.reconnect_machine()?;
    assert_eq!(next.answer_session, Some(scope));
    let fresh = next.session.ok_or("missing new session")?;
    assert_ne!(fresh, generation);
    assert!(
        runtime
            .interactive_answer(generation, read())
            .await
            .is_err()
    );
    assert_eq!(
        runtime.interactive_answer(&fresh, read()).await?.revision,
        "1"
    );
    Ok(fresh)
}

async fn verify_fresh_bot_copy(
    rig: &HomieTestRig,
    runtime: &HomieRuntime,
    generation: &str,
    reference: &proto::Presentation,
    original: AnswerRequest,
) -> TestResult {
    let admin = rig.admin_client()?;
    let mut spawn = BotSpawnRequest::new("hours", "Check business hours");
    spawn.parts = Some(vec![Part::text("Hours"), reference.clone().into_part()]);
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));
    let bot = admin.bots().spawn(&spawn).await?;
    let thread = runtime
        .open_bot(Some(bot.id.as_str()))
        .await?
        .ok_or("missing bot")?;
    let first = thread.messages.first().ok_or("missing task")?;
    assert!(
        first
            .parts
            .iter()
            .any(|part| matches!(part, ChatPart::Presentation {document_id}
        if document_id == reference.blob_id.as_str()))
    );
    let copy = AnswerRequest {
        thread: format!("bot/{}", bot.id),
        event_id: first.id.clone(),
        ..original
    };
    assert_eq!(
        runtime.interactive_answer(generation, copy).await?.revision,
        "0"
    );

    Ok(())
}
