// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::path::PathBuf;

use host::theme::ColorMode;
use o_machine_cli::cli::chat::commands::{SlashCommand, parse_slash_command, slash_help_text};
use o_machine_cli::cli::chat::stream::{StreamOutput, StreamRenderer, TrajectoryTracker};
use proto::event::{AssistantTurn, Event, EventKind, EventStream, Part, StreamFrame};
use proto::wire::DataServerFrame;
use proto::{BlobId, SourceId};
use serde_json::json;

use crate::TestResult;

#[test]
fn slash_command_parser_handles_all_commands_quotes_and_plain_messages() {
    assert_eq!(parse_slash_command("hello world"), None);
    assert_eq!(
        parse_slash_command("/urgent stop and check logs"),
        Some(SlashCommand::Urgent("stop and check logs".to_owned()))
    );
    assert_eq!(
        parse_slash_command("/reply 42 follow up on this"),
        Some(SlashCommand::Reply {
            event_id: Some(42),
            message: "follow up on this".to_owned(),
        })
    );
    assert_eq!(
        parse_slash_command("/reply #42 with hash prefix"),
        Some(SlashCommand::Reply {
            event_id: Some(42),
            message: "with hash prefix".to_owned(),
        })
    );
    assert_eq!(
        parse_slash_command("/reply 0 zero rejected"),
        Some(SlashCommand::Reply {
            event_id: None,
            message: "zero rejected".to_owned(),
        })
    );
    assert_eq!(
        parse_slash_command("/reply 42"),
        Some(SlashCommand::Reply {
            event_id: Some(42),
            message: String::new(),
        })
    );
    assert_eq!(
        parse_slash_command("/attach ./chart.png explain this"),
        Some(SlashCommand::Attach {
            path: PathBuf::from("./chart.png"),
            caption: Some("explain this".to_owned()),
        })
    );
    assert_eq!(
        parse_slash_command(r#"/attach "my photo.png" look closely"#),
        Some(SlashCommand::Attach {
            path: PathBuf::from("my photo.png"),
            caption: Some("look closely".to_owned()),
        })
    );
    assert_eq!(parse_slash_command("/bots"), Some(SlashCommand::Bots));
    assert_eq!(parse_slash_command("/status"), Some(SlashCommand::Status));
    assert_eq!(parse_slash_command("/usage"), Some(SlashCommand::Usage));
    assert_eq!(parse_slash_command("/context"), Some(SlashCommand::Context));
    assert_eq!(
        parse_slash_command("/compact"),
        Some(SlashCommand::Compact(None))
    );
    assert_eq!(
        parse_slash_command("/compact preserve file paths"),
        Some(SlashCommand::Compact(Some(
            "preserve file paths".to_owned()
        )))
    );
    assert_eq!(parse_slash_command("/surface"), Some(SlashCommand::Surface));
    assert_eq!(
        parse_slash_command("/think"),
        Some(SlashCommand::Think(None))
    );
    assert_eq!(
        parse_slash_command("/think on"),
        Some(SlashCommand::Think(Some(true)))
    );
    assert_eq!(
        parse_slash_command("/think off"),
        Some(SlashCommand::Think(Some(false)))
    );
    assert_eq!(
        parse_slash_command("/cancel"),
        Some(SlashCommand::Cancel(None))
    );
    assert_eq!(parse_slash_command("/help"), Some(SlashCommand::Help));
    assert_eq!(parse_slash_command("/exit"), Some(SlashCommand::Exit));
    assert_eq!(parse_slash_command("/quit"), Some(SlashCommand::Exit));
    assert_eq!(
        parse_slash_command("/unknown"),
        Some(SlashCommand::Unknown("/unknown".to_owned()))
    );
    for line in slash_help_text().lines() {
        assert!(
            line.chars().count() <= 60,
            "slash help line should fit 60-col split panes: `{line}`"
        );
    }
}

#[test]
fn slash_cancel_command_parses_optional_turn_id() {
    assert_eq!(
        parse_slash_command("/cancel"),
        Some(SlashCommand::Cancel(None))
    );
    assert_eq!(
        parse_slash_command("/cancel 42"),
        Some(SlashCommand::Cancel(Some(42)))
    );
    assert_eq!(
        parse_slash_command("/cancel #7"),
        Some(SlashCommand::Cancel(Some(7)))
    );
    assert_eq!(
        parse_slash_command("/cancel 0"),
        Some(SlashCommand::Unknown("/cancel 0".to_owned()))
    );
    assert_eq!(
        parse_slash_command("/cancel nope"),
        Some(SlashCommand::Unknown("/cancel nope".to_owned()))
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn stream_renderer_emits_tokens_immediately_suppresses_send_noise_and_dedups_own_ack() -> TestResult
{
    let channel = EventStream::Channel(SourceId::new("cli:macbook")?);
    let mut renderer = StreamRenderer::new(ColorMode::Plain, true);

    // Own Ack registers event_id #1 so server echo of our own User event is suppressed.
    let ack_out = renderer.handle_frame(DataServerFrame::Ack {
        idempotency_key: "k1".to_owned(),
        event_id: 1,
    });
    assert!(ack_out.is_empty(), "expected no output on Ack: {ack_out:?}");
    let echo_out = renderer.handle_frame(DataServerFrame::Event {
        event: Event {
            id: 1,
            stream: channel.clone(),
            source: None,
            kind: EventKind::User {
                parts: vec![Part::text("hi")],
            },
            interrupted: false,
            idempotency_key: None,
            reply_to: None,
            created_at: 1,
        },
    });
    assert!(
        echo_out.is_empty(),
        "expected own User echo suppressed: {echo_out:?}"
    );

    // Partial reasoning token emits IMMEDIATELY (zero newline buffering) with leading gutter.
    let first_chunk = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::Reasoning {
            text: "Checking ".to_owned(),
        },
    });
    assert_eq!(
        first_chunk,
        vec![StreamOutput::Token("  │ Checking ".to_owned())]
    );

    // Continuation chunk appends inline, emits a newline, and continues reasoning on the next line.
    let second_chunk = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::Reasoning {
            text: "bots...\nStill thinking".to_owned(),
        },
    });
    let reasoning_text: String = first_chunk
        .into_iter()
        .chain(second_chunk)
        .filter_map(|item| match item {
            StreamOutput::Token(t) => Some(t),
            StreamOutput::Block(_) => None,
        })
        .collect();
    let lines: Vec<&str> = reasoning_text.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("Checking bots..."));
    assert!(lines[1].contains("Still thinking"));

    // Non-send tool call closes the open mid-line with `\n` and emits compact tool badge block.
    let tool_out = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::CapabilityCall {
            call_id: "c1".to_owned(),
            name: "query_bots".to_owned(),
            args: json!({ "limit": 5 }),
        },
    });
    assert_eq!(tool_out.len(), 2);
    assert_eq!(tool_out[0], StreamOutput::Token("\n".to_owned()));
    assert!(matches!(&tool_out[1], StreamOutput::Block(b) if b.contains("query_bots")));

    // Successful `send` wrapper call & result stay silent because Event renders the reply cleanly.
    let send_call_out = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::CapabilityCall {
            call_id: "c2".to_owned(),
            name: "send".to_owned(),
            args: json!({ "target": "cli:macbook", "text": "Hello!" }),
        },
    });
    assert!(
        send_call_out.is_empty(),
        "expected send call silent: {send_call_out:?}"
    );
    let send_res_out = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::CapabilityResult {
            call_id: "c2".to_owned(),
            name: "send".to_owned(),
            parts: vec![Part::text("sent")],
            is_error: false,
            staged: false,
        },
    });
    assert!(
        send_res_out.is_empty(),
        "expected send result silent: {send_res_out:?}"
    );

    // Authoritative assistant Event with both text and Blob renders cleanly as a Block.
    let blob_id =
        BlobId::new("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")?;
    let reply_out = renderer.handle_frame(DataServerFrame::Event {
        event: Event {
            id: 2,
            stream: channel.clone(),
            source: None,
            kind: EventKind::Assistant(AssistantTurn {
                parts: vec![
                    Part::text("All clear!"),
                    Part::blob(blob_id, "image/png", Some("chart.png".to_owned())),
                ],
                reasoning: Vec::new(),
                calls: Vec::new(),
            }),
            interrupted: false,
            idempotency_key: None,
            reply_to: None,
            created_at: 2,
        },
    });
    assert_eq!(reply_out.len(), 1);
    match &reply_out[0] {
        StreamOutput::Block(card) => {
            assert!(card.contains("O-Machine"));
            assert!(card.contains("All clear!"));
            assert!(card.contains("chart.png") && card.contains("image/png"));
        }
        StreamOutput::Token(t) => return Err(format!("expected Block card, got Token({t})").into()),
    }

    // Duplicate Sync containing already-rendered event #2 is skipped.
    let dup_sync_out = renderer.handle_frame(DataServerFrame::Sync {
        events: vec![Event {
            id: 2,
            stream: channel.clone(),
            source: None,
            kind: EventKind::Assistant(AssistantTurn {
                parts: vec![Part::text("All clear!")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            }),
            interrupted: false,
            idempotency_key: None,
            reply_to: None,
            created_at: 2,
        }],
        has_more: false,
    });
    assert!(
        dup_sync_out.is_empty(),
        "expected duplicate Sync skipped: {dup_sync_out:?}"
    );

    // Post-reply monologue token followed by StreamFrame::End flushes `\n` and clears turn_active.
    let tail_tok = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::Text {
            text: "Done.".to_owned(),
        },
    });
    assert_eq!(tail_tok, vec![StreamOutput::Token("  │ Done.".to_owned())]);

    let end_out = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::End { event_id: Some(2) },
    });
    assert_eq!(end_out, vec![StreamOutput::Token("\n".to_owned())]);

    // Disabling thinking hides subsequent reasoning deltas.
    let toggle_out = renderer.set_show_thinking(false);
    assert!(
        toggle_out.is_empty(),
        "expected no output toggling thinking off: {toggle_out:?}"
    );
    let hidden_out = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 11,
        frame: StreamFrame::Reasoning {
            text: "hidden thought\n".to_owned(),
        },
    });
    assert!(
        hidden_out.is_empty(),
        "expected hidden reasoning suppressed: {hidden_out:?}"
    );
    Ok(())
}

#[test]
fn stream_renderer_renders_historical_sync_arriving_after_ack_and_dedups_own_message() -> TestResult
{
    let channel = EventStream::Channel(SourceId::new("cli:sync-order")?);
    let mut renderer = StreamRenderer::new(ColorMode::Plain, true);

    // An Ack for newly sent event #5 arrives BEFORE initial historical Sync([1, 2, 5]).
    let ack5_out = renderer.handle_frame(DataServerFrame::Ack {
        idempotency_key: "k5".to_owned(),
        event_id: 5,
    });
    assert!(ack5_out.is_empty(), "expected Ack silent: {ack5_out:?}");

    let synced = renderer.handle_frame(DataServerFrame::Sync {
        events: vec![
            Event {
                id: 1,
                stream: channel.clone(),
                source: None,
                kind: EventKind::User {
                    parts: vec![Part::text("earlier question")],
                },
                interrupted: false,
                idempotency_key: None,
                reply_to: None,
                created_at: 1,
            },
            Event {
                id: 2,
                stream: channel.clone(),
                source: None,
                kind: EventKind::Assistant(AssistantTurn {
                    parts: vec![Part::text("earlier answer")],
                    reasoning: Vec::new(),
                    calls: Vec::new(),
                }),
                interrupted: false,
                idempotency_key: None,
                reply_to: Some(1),
                created_at: 2,
            },
            Event {
                id: 5,
                stream: channel,
                source: None,
                kind: EventKind::User {
                    parts: vec![Part::text("my just-sent prompt")],
                },
                interrupted: false,
                idempotency_key: None,
                reply_to: None,
                created_at: 5,
            },
        ],
        has_more: false,
    });

    // Historical events #1 and #2 MUST render (with `#id` and `↩ #1`), while own Ack'd event #5 is suppressed.
    assert_eq!(synced.len(), 2);
    assert!(
        matches!(&synced[0], StreamOutput::Block(b) if b.contains("#1") && b.contains("earlier question"))
    );
    assert!(
        matches!(&synced[1], StreamOutput::Block(b) if b.contains("#2 ↩ #1") && b.contains("earlier answer"))
    );
    Ok(())
}

#[test]
fn stream_renderer_surfaces_trajectory_lifecycle_and_staged_results() {
    let mut renderer = StreamRenderer::new(ColorMode::Plain, true);

    let bound = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 21,
        frame: StreamFrame::TrajectoryBound {
            triggers: vec![proto::TrajectoryTrigger::new(None, Some(99))],
            base_version: 3,
        },
    });
    assert!(bound.is_empty());

    let staged = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 21,
        frame: StreamFrame::CapabilityResult {
            call_id: "c_stage".to_owned(),
            name: "ext_memory_mem__remember".to_owned(),
            parts: vec![Part::text("staged")],
            is_error: false,
            staged: true,
        },
    });
    assert!(matches!(
        staged.as_slice(),
        [StreamOutput::Block(b)] if b.contains("ext_memory_mem__remember") && b.contains("staged")
    ));

    let rebased = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 21,
        frame: StreamFrame::TrajectoryRebased {
            base_version: 4,
            retry: 1,
        },
    });
    assert!(matches!(
        rebased.as_slice(),
        [StreamOutput::Block(b)] if b.contains("v4") && b.contains("retry 1")
    ));

    let coalesced = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 21,
        frame: StreamFrame::TrajectoryCoalesced { into_turn_id: 22 },
    });
    assert!(matches!(
        coalesced.as_slice(),
        [StreamOutput::Block(b)] if b.contains("#22")
    ));
}

#[test]
fn stream_renderer_disambiguates_interleaved_concurrent_turns_and_stays_clean_when_single() {
    let mut renderer = StreamRenderer::new(ColorMode::Plain, true);

    // Single active turn keeps clean zero-noise gutter without `[#turn_id]`.
    let single = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::Reasoning {
            text: "solo".to_owned(),
        },
    });
    assert_eq!(single, vec![StreamOutput::Token("  │ solo".to_owned())]);

    // Second concurrent turn arrives -> closes open line and prefixes `[#11] `.
    let second = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 11,
        frame: StreamFrame::Reasoning {
            text: "parallel".to_owned(),
        },
    });
    assert_eq!(
        second,
        vec![
            StreamOutput::Token("\n".to_owned()),
            StreamOutput::Token("  │ [#11] parallel".to_owned()),
        ]
    );

    // Tool call on turn #10 while #11 is still active carries `[#10] `.
    let call = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::CapabilityCall {
            call_id: "c1".to_owned(),
            name: "query_bots".to_owned(),
            args: json!({}),
        },
    });
    assert!(matches!(
        call.as_slice(),
        [StreamOutput::Token(nl), StreamOutput::Block(b)]
            if nl == "\n" && b.contains("[#10] query_bots")
    ));

    // Turn #11 ends -> concurrency drops back to 1 -> clean zero-noise prefix resumes.
    let _ = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 11,
        frame: StreamFrame::End { event_id: Some(2) },
    });
    let back_to_solo = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::Reasoning {
            text: "done".to_owned(),
        },
    });
    assert_eq!(
        back_to_solo,
        vec![StreamOutput::Token("  │ done".to_owned())]
    );
}

#[test]
fn trajectory_tracker_handles_out_of_order_bound_unrelated_end_and_coalesce_chains() {
    // 1. Out-of-order: TrajectoryBound arrives BEFORE Ack, unrelated End ignored, rebase keeps going.
    let mut tracker = TrajectoryTracker::new();
    tracker.track_submission("k-1");

    tracker.observe(&DataServerFrame::Stream {
        turn_id: 5,
        frame: StreamFrame::TrajectoryBound {
            triggers: vec![proto::TrajectoryTrigger::new(None, Some(101))],
            base_version: 1,
        },
    });
    assert_eq!(tracker.bound_turn_id(), None);
    assert!(!tracker.is_settled());

    // Unrelated concurrent turn #99 finishes first -> must NOT settle k-1.
    tracker.observe(&DataServerFrame::Stream {
        turn_id: 99,
        frame: StreamFrame::End { event_id: Some(88) },
    });
    assert!(!tracker.is_settled());

    tracker.observe(&DataServerFrame::Ack {
        idempotency_key: "k-1".to_owned(),
        event_id: 101,
    });
    assert_eq!(tracker.ack_event_id(), Some(101));
    assert_eq!(tracker.bound_turn_id(), Some(5));
    assert!(tracker.is_tracked_turn(5));
    assert!(!tracker.is_tracked_turn(99));

    // Rebase keeps the same turn active.
    tracker.observe(&DataServerFrame::Stream {
        turn_id: 5,
        frame: StreamFrame::TrajectoryRebased {
            base_version: 2,
            retry: 1,
        },
    });
    assert!(!tracker.is_settled());

    // Chained coalesce: 5 -> 6 -> 7. Ending 5 and 6 MUST NOT settle; ending 7 settles.
    tracker.observe(&DataServerFrame::Stream {
        turn_id: 5,
        frame: StreamFrame::TrajectoryCoalesced { into_turn_id: 6 },
    });
    tracker.observe(&DataServerFrame::Stream {
        turn_id: 5,
        frame: StreamFrame::End { event_id: None },
    });
    assert_eq!(tracker.bound_turn_id(), Some(6));
    assert!(!tracker.is_settled());

    tracker.observe(&DataServerFrame::Stream {
        turn_id: 6,
        frame: StreamFrame::TrajectoryCoalesced { into_turn_id: 7 },
    });
    tracker.observe(&DataServerFrame::Stream {
        turn_id: 6,
        frame: StreamFrame::End { event_id: None },
    });
    assert_eq!(tracker.bound_turn_id(), Some(7));
    assert!(!tracker.is_settled());

    tracker.observe(&DataServerFrame::Stream {
        turn_id: 7,
        frame: StreamFrame::End {
            event_id: Some(102),
        },
    });
    assert!(tracker.is_settled());
    assert_eq!(tracker.error(), None);

    // 2. Pre-Ack submission rejection (turn_id = 0) settles immediately with error.
    tracker.track_submission("k-reject");
    tracker.observe(&DataServerFrame::Stream {
        turn_id: 0,
        frame: StreamFrame::Error {
            code: "inbox_saturated".to_owned(),
            message: "queue full".to_owned(),
            retryable: true,
        },
    });
    assert!(tracker.is_settled());
    assert_eq!(tracker.error(), Some("inbox_saturated: queue full"));
}
