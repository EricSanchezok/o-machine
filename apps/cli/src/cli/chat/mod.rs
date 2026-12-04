// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full-duplex streaming terminal REPL (`o-machine chat`) combining true token-by-token
//! `stdout` streaming during active turns with a persistent `rustyline` prompt (`ExternalPrinter`
//! + `0600` history) when idle, preserving native terminal scrollback and mouse text selection.

pub mod commands;
pub mod stream;

use std::io::{Write as _, stdout};
use std::path::Path;

use clap::Args;
use gateway::{DataEvent, ResilientDataConnection};
use host::fs::write_secret_0600_atomic;
use host::theme::{
    ColorMode, error_badge, is_interactive_tty, muted, render_header, running_badge, warning_badge,
};
use proto::event::{Part, Priority, Source};
use proto::wire::{DataServerFrame, StreamFrame};
use rand::RngExt as _;
use rustyline::{DefaultEditor, ExternalPrinter};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::sync::mpsc;

use crate::cli::attach::upload_attachment;
use crate::cli::chat::commands::{SlashCommand, parse_slash_command, slash_help_text};
use crate::cli::chat::stream::{StreamOutput, StreamRenderer};
use crate::cli::ui::{
    format_bytes, render_bots_table_string, render_status_string, render_usage_summary_string,
};
use crate::env::detect_color_mode;
use crate::error::Result;
use crate::layout::ClientLayout;
use crate::target::{ConnectionTarget, TargetOptions};

/// CLI arguments for `o-machine chat`.
#[derive(Debug, Args)]
pub struct ChatArgs {
    /// Number of recent channel events to sync on connect (`0` skips initial replay).
    #[arg(long, default_value_t = 20)]
    pub history: u32,
    /// Hide live reasoning and internal monologue telemetry by default (toggleable via `/think`).
    #[arg(long)]
    pub hide_thinking: bool,
}

enum ReplAction {
    Line(String),
    Exit,
}

enum LineDisposition {
    /// Local command or empty input completed immediately; re-show `› ` prompt.
    ReadyForPrompt,
    /// Sent input to Foreground; stay in streaming mode until `StreamFrame::End`.
    AwaitingTurn,
    /// User requested clean exit (`/exit` or `/quit`).
    Exit,
}

trait IdlePrinter: Send {
    fn print_block(&mut self, line: String);
}

struct RustylineIdlePrinter<P: ExternalPrinter + Send>(P);

impl<P: ExternalPrinter + Send> IdlePrinter for RustylineIdlePrinter<P> {
    fn print_block(&mut self, mut line: String) {
        if !line.ends_with('\n') {
            line.push('\n');
        }
        let _ = self.0.print(line);
    }
}

struct ChatIo {
    idle_printer: Option<Box<dyn IdlePrinter>>,
    prompt_req_tx: Option<mpsc::Sender<()>>,
    reader_handle: Option<tokio::task::JoinHandle<()>>,
}

/// Runs the interactive (or piped) token-streaming `o-machine chat` session.
pub async fn run_chat(target_opts: &TargetOptions, args: &ChatArgs) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let mode = detect_color_mode();
    let layout = ClientLayout::new(&target_opts.cli_dir);

    println!(
        "{}",
        render_header(&format!("Chat · {}", target.label), mode)
    );
    println!(
        "{}",
        muted(
            "Type a message, /help for commands, or Ctrl+C to cancel a turn / exit.",
            mode
        )
    );

    let mut conn = target.client.connect_data_resilient("cli", 0);
    let (action_tx, mut action_rx) = mpsc::channel::<ReplAction>(32);
    let mut io = spawn_chat_io(&layout, mode, action_tx)?;

    let mut renderer = StreamRenderer::new(mode, !args.hide_thinking);
    let mut awaiting_turn = false;
    let mut cancel_requested = false;
    let mut prompt_started = false;
    let mut idle_token_buf = String::new();

    loop {
        tokio::select! {
            maybe_event = conn.recv() => {
                let keep_going = handle_data_event(
                    maybe_event,
                    &target,
                    &conn,
                    args.history,
                    &mut renderer,
                    &mut awaiting_turn,
                    &mut cancel_requested,
                    &mut prompt_started,
                    &mut idle_token_buf,
                    &mut io,
                    mode,
                )
                .await;
                if !keep_going {
                    break;
                }
            }
            maybe_action = action_rx.recv(), if !awaiting_turn => {
                match maybe_action {
                    Some(ReplAction::Exit) | None => {
                        conn.close();
                        break;
                    }
                    Some(ReplAction::Line(line)) => {
                        match handle_user_line(
                            &line,
                            &target,
                            &conn,
                            &mut renderer,
                            mode,
                        )
                        .await
                        {
                            LineDisposition::Exit => {
                                conn.close();
                                break;
                            }
                            LineDisposition::AwaitingTurn => {
                                awaiting_turn = true;
                                cancel_requested = false;
                            }
                            LineDisposition::ReadyForPrompt => {
                                request_next_prompt(io.prompt_req_tx.as_ref()).await;
                            }
                        }
                    }
                }
            }
            _ = tokio::signal::ctrl_c(), if awaiting_turn => {
                if cancel_requested {
                    emit_outputs_direct(&renderer.finish_turn());
                    awaiting_turn = false;
                    cancel_requested = false;
                    request_next_prompt(io.prompt_req_tx.as_ref()).await;
                } else {
                    cancel_requested = true;
                    emit_outputs_direct(&renderer.finish_turn());
                    println!("{}", muted("  (cancelling active turn...)", mode));
                    let _ = conn.cancel().await;
                }
            }
        }
    }

    drop(io.prompt_req_tx);
    if let Some(handle) = io.reader_handle {
        let _ = handle.await;
    }
    Ok(())
}

fn spawn_chat_io(
    layout: &ClientLayout,
    mode: ColorMode,
    action_tx: mpsc::Sender<ReplAction>,
) -> Result<ChatIo> {
    if is_interactive_tty() {
        let mut editor = DefaultEditor::new().map_err(|err| {
            crate::error::CliError::Io(std::io::Error::other(format!(
                "failed to initialize terminal editor: {err}"
            )))
        })?;
        let history_path = layout.history_path();
        if history_path.exists() {
            let _ = editor.load_history(&history_path);
        }
        let printer = editor.create_external_printer().map_err(|err| {
            crate::error::CliError::Io(std::io::Error::other(format!(
                "failed to initialize terminal printer: {err}"
            )))
        })?;
        let prompt = match mode {
            ColorMode::Enabled => "\x1b[36m›\x1b[0m ".to_owned(),
            ColorMode::Plain => "> ".to_owned(),
        };
        let (prompt_req_tx, prompt_req_rx) = mpsc::channel::<()>(4);
        let handle = tokio::task::spawn_blocking(move || {
            run_tty_editor_loop(editor, &prompt, &history_path, prompt_req_rx, &action_tx);
        });
        Ok(ChatIo {
            idle_printer: Some(Box::new(RustylineIdlePrinter(printer))),
            prompt_req_tx: Some(prompt_req_tx),
            reader_handle: Some(handle),
        })
    } else {
        let handle = tokio::spawn(async move {
            let mut lines = BufReader::new(tokio::io::stdin()).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if action_tx.send(ReplAction::Line(line)).await.is_err() {
                    break;
                }
            }
            let _ = action_tx.send(ReplAction::Exit).await;
        });
        Ok(ChatIo {
            idle_printer: None,
            prompt_req_tx: None,
            reader_handle: Some(handle),
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_data_event(
    maybe_event: Option<DataEvent>,
    target: &ConnectionTarget,
    conn: &ResilientDataConnection,
    initial_history: u32,
    renderer: &mut StreamRenderer,
    awaiting_turn: &mut bool,
    cancel_requested: &mut bool,
    prompt_started: &mut bool,
    idle_token_buf: &mut String,
    io: &mut ChatIo,
    mode: ColorMode,
) -> bool {
    match maybe_event {
        Some(DataEvent::Connected { reconnected }) => {
            let status = if reconnected {
                "Reconnected"
            } else {
                "Connected"
            };
            let badge = running_badge(status, &target.client.active_endpoint(), mode);
            if *awaiting_turn || !*prompt_started {
                println!("{badge}");
            } else {
                emit_idle_line(io, badge);
            }
            if !reconnected && initial_history > 0 {
                let _ = conn.sync(0, initial_history).await;
            }
            if !*prompt_started {
                *prompt_started = true;
                request_next_prompt(io.prompt_req_tx.as_ref()).await;
            }
            true
        }
        Some(DataEvent::Frame(frame)) => {
            let ended = matches!(
                frame,
                DataServerFrame::Stream {
                    frame: StreamFrame::End { .. },
                    ..
                }
            );
            let outputs = renderer.handle_frame(frame);
            if *awaiting_turn {
                emit_outputs_direct(&outputs);
                if ended {
                    *awaiting_turn = false;
                    *cancel_requested = false;
                    request_next_prompt(io.prompt_req_tx.as_ref()).await;
                }
            } else {
                emit_outputs_idle(io, &outputs, idle_token_buf);
            }
            true
        }
        Some(DataEvent::Disconnected { error, will_retry }) => {
            let msg = if will_retry {
                format!("Connection lost ({error}); reconnecting...")
            } else {
                format!("Disconnected: {error}")
            };
            if *awaiting_turn {
                emit_outputs_direct(&renderer.finish_turn());
                println!("{}", warning_badge(&msg, mode));
                *awaiting_turn = false;
                *cancel_requested = false;
                request_next_prompt(io.prompt_req_tx.as_ref()).await;
            } else {
                emit_idle_line(io, warning_badge(&msg, mode));
            }
            true
        }
        Some(DataEvent::Closed) | None => {
            if *awaiting_turn {
                emit_outputs_direct(&renderer.finish_turn());
                *awaiting_turn = false;
            }
            false
        }
    }
}

async fn handle_user_line(
    raw_line: &str,
    target: &ConnectionTarget,
    conn: &ResilientDataConnection,
    renderer: &mut StreamRenderer,
    mode: ColorMode,
) -> LineDisposition {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() {
        return LineDisposition::ReadyForPrompt;
    }

    if let Some(cmd) = parse_slash_command(trimmed) {
        return handle_slash_command(cmd, target, conn, renderer, mode).await;
    }

    send_chat_parts(
        conn,
        target,
        vec![Part::text(trimmed)],
        Priority::High,
        mode,
    )
    .await
}

async fn handle_slash_command(
    cmd: SlashCommand,
    target: &ConnectionTarget,
    conn: &ResilientDataConnection,
    renderer: &mut StreamRenderer,
    mode: ColorMode,
) -> LineDisposition {
    match cmd {
        SlashCommand::Exit => return LineDisposition::Exit,
        SlashCommand::Help => println!("{}", slash_help_text()),
        SlashCommand::Cancel => {
            println!("{}", muted("Cancelling active turn...", mode));
            if let Err(err) = conn.cancel().await {
                println!("{}", error_badge(&err.to_string(), mode));
            }
        }
        SlashCommand::Think(explicit) => {
            let next = explicit.unwrap_or(!renderer.show_thinking());
            emit_outputs_direct(&renderer.set_show_thinking(next));
            let state = if next { "on" } else { "off" };
            println!("{}", muted(&format!("Live thinking stream: {state}"), mode));
        }
        SlashCommand::Urgent(msg) => {
            if msg.is_empty() {
                println!("{}", warning_badge("Usage: /urgent <message>", mode));
            } else {
                return send_chat_parts(
                    conn,
                    target,
                    vec![Part::text(msg)],
                    Priority::Urgent,
                    mode,
                )
                .await;
            }
        }
        SlashCommand::Attach { path, caption } => {
            if path.as_os_str().is_empty() {
                println!("{}", warning_badge("Usage: /attach <path> [caption]", mode));
                return LineDisposition::ReadyForPrompt;
            }
            match upload_attachment(&target.client, &path).await {
                Ok((blob_part, receipt)) => {
                    println!(
                        "{}",
                        muted(
                            &format!(
                                "Uploaded {} ({}, {})",
                                receipt.name.as_deref().unwrap_or("file"),
                                receipt.mime,
                                format_bytes(receipt.size_bytes)
                            ),
                            mode,
                        )
                    );
                    let mut parts = vec![blob_part];
                    if let Some(text) = caption {
                        parts.push(Part::text(text));
                    }
                    return send_chat_parts(conn, target, parts, Priority::High, mode).await;
                }
                Err(err) => println!("{}", error_badge(&err.to_string(), mode)),
            }
        }
        SlashCommand::Bots => match target.client.roster_bots().await {
            Ok(bots) => println!("{}", render_bots_table_string(&bots, mode)),
            Err(err) => println!("{}", error_badge(&err.to_string(), mode)),
        },
        SlashCommand::Status => match target.client.status().await {
            Ok(snap) => println!(
                "{}",
                render_status_string(&target.label, &target.client.active_endpoint(), &snap, mode,)
            ),
            Err(err) => println!("{}", error_badge(&err.to_string(), mode)),
        },
        SlashCommand::Usage => match target.client.usage_summary(None, None, None).await {
            Ok(summary) => println!("{}", render_usage_summary_string(&summary, mode)),
            Err(err) => println!("{}", error_badge(&err.to_string(), mode)),
        },
        SlashCommand::Unknown(token) => {
            println!(
                "{}",
                warning_badge(
                    &format!("Unknown command '{token}'. Type /help for available commands."),
                    mode,
                )
            );
        }
    }
    LineDisposition::ReadyForPrompt
}

async fn send_chat_parts(
    conn: &ResilientDataConnection,
    target: &ConnectionTarget,
    parts: Vec<Part>,
    priority: Priority,
    mode: ColorMode,
) -> LineDisposition {
    let source = Source::new(target.source_id.clone(), "cli");
    let key = next_idempotency_key();
    if let Err(err) = conn.send(key, source, parts, priority).await {
        println!("{}", error_badge(&err.to_string(), mode));
        LineDisposition::ReadyForPrompt
    } else {
        LineDisposition::AwaitingTurn
    }
}

fn emit_outputs_direct(outputs: &[StreamOutput]) {
    if outputs.is_empty() {
        return;
    }
    let mut out = stdout().lock();
    for item in outputs {
        match item {
            StreamOutput::Token(chunk) => {
                let _ = write!(out, "{chunk}");
            }
            StreamOutput::Block(block) => {
                let _ = writeln!(out, "{block}");
            }
        }
    }
    let _ = out.flush();
}

fn emit_outputs_idle(io: &mut ChatIo, outputs: &[StreamOutput], token_buf: &mut String) {
    for item in outputs {
        match item {
            StreamOutput::Token(chunk) => {
                token_buf.push_str(chunk);
                while let Some(pos) = token_buf.find('\n') {
                    let line: String = token_buf.drain(..=pos).collect();
                    let trimmed = line.trim_end_matches('\n').to_owned();
                    emit_idle_line(io, trimmed);
                }
            }
            StreamOutput::Block(block) => {
                if !token_buf.is_empty() {
                    let tail = std::mem::take(token_buf);
                    emit_idle_line(io, tail);
                }
                emit_idle_line(io, block.clone());
            }
        }
    }
}

fn emit_idle_line(io: &mut ChatIo, line: String) {
    if let Some(printer) = io.idle_printer.as_mut() {
        printer.print_block(line);
    } else {
        println!("{line}");
    }
}

async fn request_next_prompt(prompt_req_tx: Option<&mpsc::Sender<()>>) {
    if let Some(tx) = prompt_req_tx {
        let _ = tx.send(()).await;
    }
}

fn run_tty_editor_loop(
    mut editor: DefaultEditor,
    prompt: &str,
    history_path: &Path,
    mut prompt_req_rx: mpsc::Receiver<()>,
    tx: &mpsc::Sender<ReplAction>,
) {
    while prompt_req_rx.blocking_recv().is_some() {
        if let Ok(line) = editor.readline(prompt) {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                let _ = editor.add_history_entry(trimmed);
            }
            if tx.blocking_send(ReplAction::Line(line)).is_err() {
                break;
            }
        } else {
            let _ = tx.blocking_send(ReplAction::Exit);
            break;
        }
    }
    persist_history_0600(&mut editor, history_path);
}

fn persist_history_0600(editor: &mut DefaultEditor, history_path: &Path) {
    if !history_path.exists() {
        let _ = write_secret_0600_atomic(history_path, b"");
    }
    let _ = editor.save_history(history_path);
}

pub(crate) fn next_idempotency_key() -> String {
    let mut bytes = [0_u8; 12];
    rand::rng().fill(&mut bytes);
    let mut hex = String::with_capacity(28);
    hex.push_str("cli_");
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}
