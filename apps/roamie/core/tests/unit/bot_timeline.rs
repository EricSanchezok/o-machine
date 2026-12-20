// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bots have a separate tape. A live step and its eventual stored result are one row.

use super::fixtures::{TestResult, reply, session};
use o_machine_roamie_core::{
    BotTimeline, RoamieError,
    contract::{
        bot::{BotChange, BotMessageOrigin, BotProcessStep, BotRow},
        chat::ExecutionStep,
        identifiers::BotEventId,
    },
};
use proto::{
    BotId, Signal, SourceId, StreamFrame,
    actor::Actor,
    capability::CapabilityCall,
    control::EventPage,
    event::{AssistantTurn, Event, EventKind, EventStream, Part, ReasoningBlock, Source},
};
use serde_json::json;

fn bot() -> TestResult<BotId> {
    Ok(BotId::new("bot_a")?)
}

fn event(id: u64, kind: EventKind) -> TestResult<Event> {
    Ok(Event {
        stream: EventStream::Bot(bot()?),
        kind,
        created_at: i64::try_from(id).unwrap_or(i64::MAX),
        idempotency_key: Some("private replay key".into()),
        ..reply(&session()?.1, id, None)
    })
}

fn call(id: u64) -> TestResult<Event> {
    event(
        id,
        EventKind::Assistant(AssistantTurn {
            parts: vec![],
            reasoning: vec![ReasoningBlock {
                text: Some("private thought".into()),
                signature: Some("private signature".into()),
            }],
            calls: vec![CapabilityCall::new(
                "private id",
                "lookup",
                json!({"data":"private arguments"}),
            )],
        }),
    )
}

fn output(id: u64) -> TestResult<Event> {
    event(
        id,
        EventKind::CapabilityResult {
            call_id: "private id".into(),
            parts: vec![Part::text("private output")],
            is_error: false,
        },
    )
}

fn page(events: Vec<Event>, has_more: bool) -> EventPage {
    EventPage { events, has_more }
}

fn timeline(events: Vec<Event>, has_more: bool) -> TestResult<BotTimeline> {
    Ok(BotTimeline::from_history(
        session()?.1,
        bot()?,
        page(events, has_more),
        3,
    )?)
}

fn stream(turn_id: u64, frame: StreamFrame) -> TestResult<Signal> {
    Ok(Signal::Stream {
        actor: Actor::Bot {
            id: bot()?,
            name: "bot".into(),
            role: None,
            hop: 0,
        },
        turn_id,
        frame,
    })
}

fn committed(event: Event) -> Signal {
    Signal::EventAppended {
        event,
        standalone: false,
    }
}

#[test]
fn loading_an_older_call_repairs_the_orphan_and_omits_private_content() -> TestResult {
    let mut answer = event(
        u64::MAX,
        EventKind::Assistant(AssistantTurn {
            parts: vec![
                Part::text("visible"),
                Part::Data {
                    kind: "card".into(),
                    payload: json!("private card"),
                },
            ],
            ..AssistantTurn::default()
        }),
    )?;
    answer.interrupted = true;
    let mut history = timeline(vec![output(95)?, answer], true)?;
    assert!(matches!(&history.rows()[0], BotRow::Process(block)
        if matches!(&block.steps[..], [BotProcessStep::Capability { name: None, call_event_id: None, .. }])));
    let before = history.next_before().ok_or("older page missing")?;
    history.prepend_history(before, page(vec![call(50)?], false), 1)?;
    assert_eq!(history.next_before(), None);
    let rows = history.rows();
    assert!(
        matches!(&rows[..], [BotRow::Process(block), BotRow::Message { interrupted: true, .. }]
        if matches!(&block.steps[..], [
            BotProcessStep::Thinking { .. },
            BotProcessStep::Capability { name: Some("lookup"), phase: Some(ExecutionStep::Succeeded),
                elapsed_ms: Some(45), result_event_id: Some(_), .. },
        ]))
    );
    let projection = serde_json::to_string(&rows)?;
    assert!(projection.contains(&format!("\"{}\"", u64::MAX)));
    assert!(projection.contains("visible") && projection.contains("unsupported"));
    assert!(!projection.contains("private"));
    assert!(!format!("{history:?}").contains("visible"));
    Ok(())
}

#[test]
fn invalid_pages_and_conflicts_never_partially_mutate_the_thread() -> TestResult {
    let mut history = timeline(vec![call(10)?], true)?;
    let before = BotEventId::new(10)?;
    for invalid in [
        page(vec![call(1)?, reply(&session()?.1, 4, None)], false),
        page(vec![call(6)?, output(5)?], false),
        page(vec![call(7)?, output(7)?], false),
        page(vec![call(10)?], false),
        page(vec![], true),
    ] {
        assert_eq!(
            history.prepend_history(before, invalid, 2),
            Err(RoamieError::InvalidHistoryPage)
        );
        assert_eq!(history.next_before(), Some(before));
    }
    assert_eq!(
        history.observe(committed(output(10)?)),
        Err(RoamieError::InvalidHistoryPage)
    );
    assert_eq!(history.observe(committed(call(10)?))?, BotChange::Unchanged);
    assert_eq!(
        history.observe(committed(reply(&session()?.1, 11, None)))?,
        BotChange::Unchanged
    );
    assert_eq!(history.rows().len(), 1);
    Ok(())
}

#[test]
fn speculative_phases_reconcile_with_commit_and_do_not_regress() -> TestResult {
    let mut history = timeline(vec![], false)?;
    let start = stream(
        7,
        StreamFrame::CapabilityCall {
            call_id: "private id".into(),
            name: "lookup".into(),
            args: json!("private live"),
        },
    )?;
    let staged = stream(
        7,
        StreamFrame::CapabilityResult {
            call_id: "private id".into(),
            name: "lookup".into(),
            parts: vec![Part::text("private result")],
            is_error: false,
            staged: true,
        },
    )?;
    history.observe(start.clone())?;
    history.observe(committed(call(1)?))?;
    history.observe(staged.clone())?;
    assert_eq!(history.observe(start)?, BotChange::Unchanged);
    let rows = history.rows();
    assert!(
        matches!(&rows[..], [BotRow::Process(block)] if block.steps.len()==2
        && matches!(block.steps[1], BotProcessStep::Capability { phase: Some(ExecutionStep::Staged), .. }))
    );
    history.observe(committed(output(3)?))?;
    history.observe(staged)?;
    let projection = serde_json::to_string(&history.rows())?;
    assert_eq!(projection.matches("lookup").count(), 1);
    assert!(projection.contains("succeeded"));
    assert!(!projection.contains("private") && !projection.contains("staged"));
    history.observe(stream(7, StreamFrame::End { event_id: Some(3) })?)?;
    assert!(history.preview().is_none());
    Ok(())
}

#[test]
fn aborted_drafts_and_late_turns_cannot_reappear_in_a_new_attempt() -> TestResult {
    let mut history = timeline(vec![], false)?;
    let text = |data: &str| StreamFrame::Text { text: data.into() };
    history.observe(stream(5, text(&"🙂你".repeat(5000)))?)?;
    let preview = history.preview().ok_or("no preview")?;
    assert!(preview.text.len() <= 16 * 1024 && preview.truncated);
    assert_eq!(
        history.observe(stream(5, text("overflow"))?)?,
        BotChange::Unchanged
    );
    history.observe(stream(
        5,
        StreamFrame::TrajectoryRebased {
            base_version: 1,
            retry: 1,
        },
    )?)?;
    assert_eq!(history.preview().ok_or("missing new attempt")?.text, "");
    history.observe(stream(
        5,
        StreamFrame::Reasoning {
            text: "hidden".into(),
        },
    )?)?;
    history.observe(stream(
        5,
        StreamFrame::Error {
            code: "private code".into(),
            message: "private error".into(),
            retryable: false,
        },
    )?)?;
    assert!(history.preview().is_some_and(|p| p.failed));
    history.observe(stream(5, StreamFrame::End { event_id: None })?)?;
    assert_eq!(
        history.observe(stream(5, text("stale"))?)?,
        BotChange::Unchanged
    );
    history.observe(stream(8, text("new"))?)?;
    history.observe(stream(5, StreamFrame::End { event_id: None })?)?;
    assert_eq!(history.preview().ok_or("current turn lost")?.text, "new");
    assert_eq!(
        history.observe(stream(8, StreamFrame::End { event_id: Some(20) })?)?,
        BotChange::RefreshHistory
    );
    assert!(history.preview().is_none());
    assert!(history.rows().is_empty());
    Ok(())
}

#[test]
fn bounded_tail_preserves_order_and_can_page_back_to_evicted_events() -> TestResult {
    let mut history = timeline(vec![call(7)?, output(10)?], false)?;
    history.observe(committed(call(15)?))?;
    history.observe(committed(output(16)?))?;
    assert_eq!(history.next_before(), Some(BotEventId::new(10)?));
    assert_eq!(
        history.observe(committed(call(12)?))?,
        BotChange::RefreshHistory
    );
    assert_eq!(history.observe(committed(call(7)?))?, BotChange::Unchanged);
    history.prepend_history(BotEventId::new(10)?, page(vec![call(7)?], false), 1)?;
    assert!(matches!(&history.rows()[..], [BotRow::Process(block)] if block.steps.len() == 4));
    Ok(())
}

#[test]
fn replaying_an_earlier_assistant_step_cannot_clear_a_later_draft() -> TestResult {
    let mut history = timeline(vec![], false)?;
    history.observe(committed(call(10)?))?;
    history.observe(committed(output(11)?))?;
    history.observe(stream(
        2,
        StreamFrame::Text {
            text: "next step".into(),
        },
    )?)?;
    assert_eq!(history.observe(committed(call(10)?))?, BotChange::Unchanged);
    assert_eq!(history.preview().ok_or("lost preview")?.text, "next step");
    Ok(())
}

#[test]
fn extension_inputs_use_the_authenticated_source_even_when_message_text_is_identical() -> TestResult
{
    let make = |id, sender: Source| -> TestResult<Event> {
        let mut input = event(
            id,
            EventKind::User {
                parts: vec![Part::text("[Scheduler Wakeup] check the weather")],
            },
        )?;
        input.source = Some(sender);
        Ok(input)
    };
    let events = vec![
        make(1, Source::new(SourceId::new("ext:reminders")?, "extension"))?,
        make(2, Source::new(SourceId::new("mobile:other")?, "extension"))?,
        make(3, Source::new(session()?.1.channel.source_id, "control"))?,
    ];
    let view = timeline(events, false)?;
    let rows = view.rows();
    assert!(matches!(
        &rows[..],
        [
            BotRow::Message {
                origin: BotMessageOrigin::Extension,
                ..
            },
            BotRow::Message {
                origin: BotMessageOrigin::OtherSource,
                ..
            },
            BotRow::Message {
                origin: BotMessageOrigin::ThisDevice,
                ..
            },
        ]
    ));
    let rendered = serde_json::to_string(&rows)?;
    assert_eq!(rendered.matches("check the weather").count(), 3);
    assert!(!rendered.contains("ext:reminders"));
    Ok(())
}
