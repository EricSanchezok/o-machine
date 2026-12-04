// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::path::PathBuf;

use host::theme::ColorMode;
use o_machine_cli::cli::chat::commands::{SlashCommand, parse_slash_command};
use o_machine_cli::cli::chat::stream::StreamRenderer;
use proto::event::{AssistantTurn, Event, EventKind, EventStream, Part};
use proto::wire::{DataServerFrame, StreamFrame};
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
    assert_eq!(parse_slash_command("/cancel"), Some(SlashCommand::Cancel));
    assert_eq!(parse_slash_command("/help"), Some(SlashCommand::Help));
    assert_eq!(parse_slash_command("/exit"), Some(SlashCommand::Exit));
    assert_eq!(parse_slash_command("/quit"), Some(SlashCommand::Exit));
    assert_eq!(
        parse_slash_command("/unknown"),
        Some(SlashCommand::Unknown("/unknown".to_owned()))
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn stream_renderer_buffers_lines_suppresses_send_noise_and_dedups_own_ack() -> TestResult {
    let channel = EventStream::Channel(SourceId::new("cli")?);
    let mut renderer = StreamRenderer::new(ColorMode::Plain, true);
    assert!(!renderer.is_turn_active());

    // Own Ack registers event_id #1 so server echo of our own User event is suppressed.
    assert!(
        renderer
            .handle_frame(DataServerFrame::Ack {
                idempotency_key: "k1".to_owned(),
                event_id: 1,
            })
            .is_empty()
    );
    assert!(
        renderer
            .handle_frame(DataServerFrame::Event {
                event: Event {
                    id: 1,
                    stream: channel.clone(),
                    source: None,
                    kind: EventKind::User {
                        parts: vec![Part::text("hi")],
                    },
                    interrupted: false,
                    created_at: 1,
                },
            })
            .is_empty()
    );

    // Partial reasoning line buffers until newline or tool call.
    assert!(
        renderer
            .handle_frame(DataServerFrame::Stream {
                turn_id: 10,
                frame: StreamFrame::Reasoning {
                    text: "Checking ".to_owned(),
                },
            })
            .is_empty()
    );
    assert!(renderer.is_turn_active());

    let lines = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::Reasoning {
            text: "bots...\nStill thinking".to_owned(),
        },
    });
    assert_eq!(lines, vec!["  │ Checking bots...".to_owned()]);

    // Non-send tool call flushes pending reasoning tail and emits compact tool badge.
    let tool_lines = renderer.handle_frame(DataServerFrame::Stream {
        turn_id: 10,
        frame: StreamFrame::CapabilityCall {
            call_id: "c1".to_owned(),
            name: "query_bots".to_owned(),
            args: json!({ "limit": 5 }),
        },
    });
    assert_eq!(tool_lines.len(), 2);
    assert_eq!(tool_lines[0], "  │ Still thinking");
    assert!(tool_lines[1].contains("query_bots"));

    // Successful `send` wrapper call & result stay silent because Event renders the reply cleanly.
    assert!(
        renderer
            .handle_frame(DataServerFrame::Stream {
                turn_id: 10,
                frame: StreamFrame::CapabilityCall {
                    call_id: "c2".to_owned(),
                    name: "send".to_owned(),
                    args: json!({ "target": "cli", "text": "Hello!" }),
                },
            })
            .is_empty()
    );
    assert!(
        renderer
            .handle_frame(DataServerFrame::Stream {
                turn_id: 10,
                frame: StreamFrame::CapabilityResult {
                    call_id: "c2".to_owned(),
                    name: "send".to_owned(),
                    parts: vec![Part::text("sent")],
                    is_error: false,
                },
            })
            .is_empty()
    );

    // Authoritative assistant Event with both text and Blob renders cleanly.
    let blob_id =
        BlobId::new("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")?;
    let reply_lines = renderer.handle_frame(DataServerFrame::Event {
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
            created_at: 2,
        },
    });
    assert_eq!(reply_lines.len(), 1);
    assert!(reply_lines[0].contains("◆ O-Machine"));
    assert!(reply_lines[0].contains("All clear!"));
    assert!(reply_lines[0].contains("[attachment: chart.png · image/png"));

    // Duplicate Sync containing already-rendered event #2 is skipped.
    assert!(
        renderer
            .handle_frame(DataServerFrame::Sync {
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
                    created_at: 2,
                }],
                has_more: false,
            })
            .is_empty()
    );

    // StreamFrame::End clears turn_active.
    assert!(
        renderer
            .handle_frame(DataServerFrame::Stream {
                turn_id: 10,
                frame: StreamFrame::End { event_id: Some(2) },
            })
            .is_empty()
    );
    assert!(!renderer.is_turn_active());

    // Disabling thinking hides subsequent reasoning deltas.
    renderer.set_show_thinking(false);
    assert!(
        renderer
            .handle_frame(DataServerFrame::Stream {
                turn_id: 11,
                frame: StreamFrame::Reasoning {
                    text: "hidden thought\n".to_owned(),
                },
            })
            .is_empty()
    );
    Ok(())
}
