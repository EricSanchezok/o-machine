// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Scriptable one-shot query command (`o-machine ask`) supporting piped `stdin`, zero-Base64
//! multimodal `--attach`, `--urgent` barge-in, `--show-thinking` to `stderr`, and `--json`.

use std::io::{IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::time::Duration;

use clap::Args;
use host::theme::{ColorMode, error_badge};
use proto::event::{Event, EventKind, Part, Priority, Source};
use proto::wire::{DataServerFrame, StreamFrame};
use serde::Serialize;
use tokio::io::AsyncReadExt as _;

use crate::cli::attach::upload_attachment;
use crate::cli::chat::next_idempotency_key;
use crate::cli::chat::stream::{StreamOutput, StreamRenderer};
use crate::cli::ui::{format_parts_text, print_json};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// CLI arguments for `o-machine ask`.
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
    /// Emit Foreground's live thinking and capability stream to `stderr` (keeps `stdout` clean).
    #[arg(long)]
    pub show_thinking: bool,
    /// Maximum end-to-end wait timeout in seconds.
    #[arg(long, default_value_t = 120)]
    pub timeout_secs: u64,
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

/// Runs `o-machine ask` from CLI arguments and optional piped `stdin`.
pub async fn run_ask(target_opts: &TargetOptions, args: &AskArgs, json_out: bool) -> Result<()> {
    if args.timeout_secs == 0 {
        return Err(CliError::InvalidArgument(
            "--timeout-secs must be >= 1".to_owned(),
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
        prompt.as_deref(),
        &args.attachments,
        priority,
        Duration::from_secs(args.timeout_secs),
        args.show_thinking && !json_out,
        mode,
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
pub async fn execute_ask(
    target: &ConnectionTarget,
    prompt: Option<&str>,
    attachments: &[PathBuf],
    priority: Priority,
    timeout: Duration,
    show_thinking_stderr: bool,
    mode: ColorMode,
) -> Result<AskOutcome> {
    let mut parts = Vec::with_capacity(attachments.len() + usize::from(prompt.is_some()));
    for path in attachments {
        let (blob_part, _receipt) = upload_attachment(&target.client, path).await?;
        parts.push(blob_part);
    }
    if let Some(text) = prompt
        && !text.is_empty()
    {
        parts.push(Part::text(text));
    }

    let mut conn = target.client.connect_data("cli").await?;
    let idempotency_key = next_idempotency_key();
    let source = Source::new(target.source_id.clone(), "cli");
    conn.send(idempotency_key.clone(), source, parts, priority)
        .await?;

    let collected = tokio::time::timeout(
        timeout,
        collect_ask_turn(&mut conn, &idempotency_key, show_thinking_stderr, mode),
    )
    .await;
    conn.close().await;

    let (ack_event_id, replies, stream_err) = match collected {
        Ok(res) => res?,
        Err(_) => {
            return Err(CliError::Gateway(gateway::GatewayError::Timeout(format!(
                "timed out after {}s waiting for assistant reply",
                timeout.as_secs()
            ))));
        }
    };

    if let Some(err_msg) = stream_err {
        return Err(CliError::Gateway(gateway::GatewayError::Http {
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
    conn: &mut gateway::DataConnection,
    idempotency_key: &str,
    show_thinking_stderr: bool,
    mode: ColorMode,
) -> Result<(u64, Vec<Event>, Option<String>)> {
    let mut renderer = StreamRenderer::new(mode, show_thinking_stderr);
    let mut ack_event_id: Option<u64> = None;
    let mut replies: Vec<Event> = Vec::new();
    let mut stream_err: Option<String> = None;

    while let Some(frame_res) = conn.recv().await {
        let frame = frame_res?;
        match &frame {
            DataServerFrame::Ack {
                idempotency_key: key,
                event_id,
            } if key == idempotency_key => {
                ack_event_id = Some(*event_id);
            }
            DataServerFrame::Event { event }
                if matches!(event.kind, EventKind::Assistant(_)) && ack_event_id.is_some() =>
            {
                replies.push(event.clone());
            }
            DataServerFrame::Stream {
                frame: StreamFrame::Error { code, message, .. },
                ..
            } => {
                stream_err = Some(format!("{code}: {message}"));
                if show_thinking_stderr {
                    eprintln!("{}", error_badge(&format!("{code}: {message}"), mode));
                }
            }
            DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            } => {
                if show_thinking_stderr {
                    write_stderr_outputs(renderer.handle_frame(frame));
                }
                if ack_event_id.is_some() {
                    break;
                }
                continue;
            }
            _ => {}
        }

        if show_thinking_stderr && matches!(frame, DataServerFrame::Stream { .. }) {
            write_stderr_outputs(renderer.handle_frame(frame));
        }
    }
    Ok((ack_event_id.unwrap_or(0), replies, stream_err))
}

fn write_stderr_outputs(outputs: Vec<StreamOutput>) {
    let mut stderr = std::io::stderr();
    for item in outputs {
        match item {
            StreamOutput::Token(chunk) => {
                let _ = write!(stderr, "{chunk}");
                let _ = stderr.flush();
            }
            StreamOutput::Block(block) => {
                let _ = writeln!(stderr, "{block}");
            }
        }
    }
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
