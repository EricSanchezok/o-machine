// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::time::Duration;

use om_ext_todo::{CONTROL_STATUS, TODO_CONTROL_NAMESPACE, TOOL_SET, TOOL_UPDATE};
use proto::actor::Actor;
use proto::control::{BotSpawnRequest, TimelineSubmitRequest};
use proto::event::{Part, Priority};
use proto::{BotId, Map, SourceId};
use serde_json::json;
use tempfile::tempdir;

use crate::TestResult;
use crate::harness::{ScriptedStep, TodoHarness, wait_until};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreground_sees_zero_tools_and_zero_injection_while_bots_receive_linked_set_and_update()
-> TestResult {
    let dir = tempdir()?;
    let h = TodoHarness::start(dir.path(), 100_000).await?;

    let wire_set = h.wire_tool(TOOL_SET);
    let wire_update = h.wire_tool(TOOL_UPDATE);

    // 1. Trigger Foreground turn -> zero todo tools, zero <todo_list>, concise claim present.
    h.oracle.push_step(ScriptedStep::finish());
    h.admin
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("hello foreground")],
            priority: Priority::High,
            source_id: Some(SourceId::new("cli:user")?),
            source_kind: Some("cli".to_owned()),
            idempotency_key: Some("fg-check-1".to_owned()),
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    wait_until(Duration::from_secs(5), || async {
        h.oracle.recorded_len() >= 1
    })
    .await?;

    let fg_rec = h.oracle.take_recorded();
    assert_eq!(fg_rec.len(), 1);
    assert!(
        !fg_rec[0].tool_names.iter().any(|n| n.contains("todo")),
        "Foreground must see zero todo tools, got {:?}",
        fg_rec[0].tool_names
    );
    assert!(
        !fg_rec[0]
            .user_texts
            .iter()
            .any(|t| t.contains("<todo_list")),
        "Foreground must receive 0 bytes from todo_awareness"
    );
    assert!(
        fg_rec[0].system.contains("ext_todo_todo"),
        "Foreground should see delegatable Bot group claim in system prompt"
    );

    // 2. Spawn Bot -> sees linked set & update with zero unresolved {{...}} tokens.
    h.oracle.push_step(ScriptedStep::finish());
    let bot = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "researcher".to_owned(),
            role: "Long-horizon research specialist".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("say hi")]),
        })
        .await?;
    h.wait_bot_idle(&bot.id).await?;

    let bot_rec = h.oracle.take_recorded();
    assert_eq!(bot_rec.len(), 1);
    assert!(bot_rec[0].tool_names.contains(&wire_set));
    assert!(bot_rec[0].tool_names.contains(&wire_update));
    assert!(bot_rec[0].system.contains(&wire_set));
    assert!(bot_rec[0].system.contains(&wire_update));
    assert!(!bot_rec[0].system.contains("{{tool:"));
    assert!(!bot_rec[0].system.contains("{{builtin:"));
    for desc in &bot_rec[0].tool_descriptions {
        assert!(!desc.contains("{{tool:"));
    }

    // 3. Control Plane auth allowlist rejects Actor::Bot, Actor::Foreground, and unauthenticated None.
    for rejected in [
        None,
        Some(Actor::Foreground),
        Some(Actor::Bot {
            id: BotId::new("bot-unauthorized")?,
            name: "unauthorized".to_owned(),
            role: None,
            hop: 0,
        }),
    ] {
        let err = h
            .manager
            .handle_control(
                TODO_CONTROL_NAMESPACE,
                CONTROL_STATUS,
                json!({}),
                rejected.as_ref(),
            )
            .await
            .err()
            .ok_or("non-control/extension actor must be rejected on todo.* Control Plane")?;
        assert_eq!(err.code, "unauthorized");
    }

    h.shutdown().await
}
