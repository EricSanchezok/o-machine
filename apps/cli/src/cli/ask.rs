// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Scriptable one-shot query command (`om ask`) supporting piped `stdin`, zero-Base64
//! multimodal `--attach`, `--urgent` barge-in, `--show-thinking` to `stderr`, and `--json`.

use std::collections::{HashMap, HashSet};
use std::io::IsTerminal as _;
use std::path::PathBuf;
use std::time::Duration;

use clap::Args;
use host::theme::{ColorMode, error_badge};
use proto::event::{Event, EventKind, Part, Priority, StreamFrame};
use proto::wire::DataServerFrame;
use serde::Serialize;
use tokio::io::AsyncReadExt as _;

use crate::cli::attach::upload_attachment;
use crate::cli::chat::next_idempotency_key;
use crate::cli::chat::stream::{StreamRenderer, TrajectoryTracker, write_stream_outputs};
use crate::cli::ui::{format_parts_text, print_json};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// CLI arguments for `om ask`.
#[derive(Debug, Args)]
pub struct AskArgs {
    /// Prompt text to send (optional when piping `stdin` or passing `--attach`).
    pub prompt: Option<String>,
    /// Local file(s) to upload via `POST /v1/blobs` and attach as `Part::Blob` (repeatable).
    #[arg(short = 'a', long = "attach")]
    pub attachments: Vec<PathBuf>,
    /// Send with `Priority::Urgent` (preempts Foreground's active step).
    #[arg(long)]
    pub urgent: bool,
    /// Explicitly reply to a specific same-channel message `Event::id` (`>= 1`).
    #[arg(long)]
    pub reply_to: Option<u64>,
    /// Emit Foreground's live thinking and capability stream to `stderr` (keeps `stdout` clean).
    #[arg(long)]
    pub show_thinking: bool,
    /// Maximum end-to-end wait timeout in seconds.
    #[arg(long, default_value_t = 120)]
    pub timeout_secs: u64,
}

/// Request parameters for a single [`execute_ask`] Data Plane turn.
#[derive(Debug, Clone)]
pub struct AskRequest<'a> {
    /// Optional text prompt sent to Foreground.
    pub prompt: Option<&'a str>,
    /// Local files uploaded via `POST /v1/blobs` and attached as `Part::Blob`.
    pub attachments: &'a [PathBuf],
    /// Scheduling priority (`High` or `Urgent`).
    pub priority: Priority,
    /// Optional same-channel `Event::id` to explicitly reply to (`>= 1`).
    pub reply_to: Option<u64>,
    /// Maximum end-to-end wait timeout.
    pub timeout: Duration,
    /// Emit Foreground's live thinking stream to `stderr`.
    pub show_thinking_stderr: bool,
    /// Terminal color mode for `stderr` streaming output.
    pub mode: ColorMode,
}

/// Structured outcome returned by [`execute_ask`] (also serialized under `--json`).
#[derive(Debug, Clone, Serialize)]
pub struct AskOutcome {
    /// Persisted `Event::id` acknowledged for the user's input message.
    pub ack_event_id: u64,
    /// Explicit assistant reply events delivered by Foreground via `send(...)`.
    pub replies: Vec<Event>,
    /// Combined human-readable text extracted from `replies`.
    pub text: String,
}

/// Runs `om ask` from CLI arguments and optional piped `stdin`.
pub async fn run_ask(target_opts: &TargetOptions, args: &AskArgs, json_out: bool) -> Result<()> {
    if args.timeout_secs == 0 {
        return Err(CliError::InvalidArgument(
            "--timeout-secs must be >= 1".to_owned(),
        ));
    }
    if args.reply_to == Some(0) {
        return Err(CliError::InvalidArgument(
            "--reply-to must be >= 1".to_owned(),
        ));
    }

    let stdin_text = if std::io::stdin().is_terminal() {
        None
    } else {
        let mut buf = String::new();
        tokio::io::stdin().read_to_string(&mut buf).await?;
        let trimmed = buf.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };

    let prompt = match (
        args.prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        stdin_text.as_deref(),
    ) {
        (Some(p), Some(s)) => Some(format!("{p}\n\n{s}")),
        (Some(p), None) => Some(p.to_owned()),
        (None, Some(s)) => Some(s.to_owned()),
        (None, None) => None,
    };

    if prompt.is_none() && args.attachments.is_empty() {
        return Err(CliError::InvalidArgument(
            "ask requires a prompt argument, piped stdin, or at least one --attach file".to_owned(),
        ));
    }

    let target = ConnectionTarget::resolve(target_opts)?;
    let priority = if args.urgent {
        Priority::Urgent
    } else {
        Priority::High
    };
    let mode = detect_color_mode();
    let outcome = execute_ask(
        &target,
        &AskRequest {
            prompt: prompt.as_deref(),
            attachments: &args.attachments,
            priority,
            reply_to: args.reply_to,
            timeout: Duration::from_secs(args.timeout_secs),
            show_thinking_stderr: args.show_thinking && !json_out,
            mode,
        },
    )
    .await?;

    if json_out {
        print_json(&outcome)?;
    } else if !outcome.text.is_empty() {
        println!("{}", outcome.text);
    }
    Ok(())
}

/// Executes a single Data Plane turn against `target`, uploading `attachments`, waiting for the
/// turn to complete, and returning all explicit assistant replies.
pub async fn execute_ask(target: &ConnectionTarget, req: &AskRequest<'_>) -> Result<AskOutcome> {
    if req.reply_to == Some(0) {
        return Err(CliError::InvalidArgument(
            "--reply-to must be >= 1".to_owned(),
        ));
    }
    let mut parts = Vec::with_capacity(req.attachments.len() + usize::from(req.prompt.is_some()));
    for path in req.attachments {
        let (blob_part, _receipt) = upload_attachment(&target.client, path).await?;
        parts.push(blob_part);
    }
    if let Some(text) = req.prompt
        && !text.is_empty()
    {
        parts.push(Part::text(text));
    }

    let mut conn = target.client.connect_data("cli").await?;
    let idempotency_key = next_idempotency_key();
    match req.reply_to {
        Some(reply_id) => {
            conn.send_reply(idempotency_key.clone(), parts, req.priority, reply_id)
                .await?;
        }
        None => {
            conn.send(idempotency_key.clone(), parts, req.priority)
                .await?;
        }
    }

    let collected = tokio::time::timeout(
        req.timeout,
        collect_ask_turn(
            &mut conn,
            &idempotency_key,
            req.show_thinking_stderr,
            req.mode,
        ),
    )
    .await;
    conn.close().await;

    let (ack_event_id, replies, stream_err) = match collected {
        Ok(res) => res?,
        Err(_) => {
            return Err(CliError::Gateway(sdk::GatewayError::Timeout(format!(
                "timed out after {}s waiting for assistant reply",
                req.timeout.as_secs()
            ))));
        }
    };

    if let Some(err_msg) = stream_err {
        return Err(CliError::Gateway(sdk::GatewayError::Http {
            status: 500,
            message: err_msg,
        }));
    }

    let text = join_reply_text(&replies);
    Ok(AskOutcome {
        ack_event_id,
        replies,
        text,
    })
}

async fn collect_ask_turn(
    conn: &mut sdk::DataConnection,
    idempotency_key: &str,
    show_thinking_stderr: bool,
    mode: ColorMode,
) -> Result<(u64, Vec<Event>, Option<String>)> {
    let mut renderer = StreamRenderer::new(mode, show_thinking_stderr);
    let mut tracker = TrajectoryTracker::new();
    tracker.track_submission(idempotency_key);
    let mut candidate_replies: Vec<Event> = Vec::new();
    let mut sent_events_by_turn: HashMap<u64, HashSet<u64>> = HashMap::new();

    while let Some(frame_res) = conn.recv().await {
        let frame = frame_res?;
        let was_tracked_stream = matches!(
            &frame,
            DataServerFrame::Stream { turn_id, .. } if tracker.is_tracked_turn(*turn_id)
        );
        tracker.observe(&frame);

        if let DataServerFrame::Stream {
            turn_id,
            frame:
                StreamFrame::CapabilityResult {
                    name,
                    parts,
                    is_error: false,
                    staged: false,
                    ..
                },
        } = &frame
            && *turn_id > 0
            && name == "send"
            && let Some(event_id) = extract_send_event_id(parts)
        {
            sent_events_by_turn
                .entry(*turn_id)
                .or_default()
                .insert(event_id);
        }

        match &frame {
            DataServerFrame::Event { event } if matches!(event.kind, EventKind::Assistant(_)) => {
                candidate_replies.push(event.clone());
            }
            DataServerFrame::Stream {
                turn_id,
                frame: StreamFrame::Error { code, message, .. },
            } if *turn_id == 0 || was_tracked_stream || tracker.is_tracked_turn(*turn_id) => {
                if show_thinking_stderr {
                    eprintln!("{}", error_badge(&format!("{code}: {message}"), mode));
                }
            }
            DataServerFrame::Stream { turn_id, .. }
                if show_thinking_stderr
                    && (was_tracked_stream || tracker.is_tracked_turn(*turn_id)) =>
            {
                let out = renderer.handle_frame(frame);
                write_stream_outputs(&mut std::io::stderr().lock(), &out);
            }
            _ => {}
        }

        if tracker.is_settled() {
            break;
        }
    }

    let stream_err = tracker.error().map(str::to_owned);
    if stream_err.is_none() && !tracker.is_settled() {
        return Err(CliError::Gateway(sdk::GatewayError::WebSocket(
            "data plane connection closed before turn completed".to_owned(),
        )));
    }
    let ack_event_id = tracker.ack_event_id().unwrap_or(0);
    let owned_event_ids = tracker
        .bound_turn_id()
        .and_then(|turn_id| sent_events_by_turn.remove(&turn_id));
    let replies = candidate_replies
        .into_iter()
        .filter(|ev| {
            owned_event_ids
                .as_ref()
                .is_some_and(|ids| ids.contains(&ev.id))
        })
        .collect();
    Ok((ack_event_id, replies, stream_err))
}

fn extract_send_event_id(parts: &[Part]) -> Option<u64> {
    parts.iter().find_map(|part| match part {
        Part::Text { text } => serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .and_then(|val| val.get("event_id").and_then(serde_json::Value::as_u64))
            .filter(|id| *id > 0),
        _ => None,
    })
}

fn join_reply_text(replies: &[Event]) -> String {
    replies
        .iter()
        .filter_map(|ev| match &ev.kind {
            EventKind::Assistant(turn) => {
                let s = format_parts_text(&turn.parts);
                (!s.is_empty()).then_some(s)
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}
