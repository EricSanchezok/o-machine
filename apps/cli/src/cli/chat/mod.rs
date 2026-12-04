// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full-duplex streaming terminal REPL (`o-machine chat`) preserving native terminal scrollback
//! and mouse selection via `rustyline`'s `ExternalPrinter` and `ResilientDataConnection`.

pub mod commands;
pub mod stream;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use clap::Args;
use gateway::{DataEvent, ResilientDataConnection};
use host::fs::write_secret_0600_atomic;
use host::theme::{
    ColorMode, error_badge, is_interactive_tty, muted, render_header, running_badge, warning_badge,
};
use proto::event::{Part, Priority, Source};
use rand::RngExt as _;
use rustyline::error::ReadlineError;
use rustyline::{DefaultEditor, ExternalPrinter};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::sync::mpsc;

use crate::cli::attach::upload_attachment;
use crate::cli::chat::commands::{SlashCommand, parse_slash_command, slash_help_text};
use crate::cli::chat::stream::StreamRenderer;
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
    CancelTurn,
    Exit,
}

trait ChatOutput: Send {
    fn print_line(&mut self, line: String);
}

struct ChatIo {
    output: Box<dyn ChatOutput>,
    reader_handle: Option<tokio::task::JoinHandle<()>>,
}

struct RustylineOutput<P: ExternalPrinter + Send>(P);

impl<P: ExternalPrinter + Send> ChatOutput for RustylineOutput<P> {
    fn print_line(&mut self, mut line: String) {
        if !line.ends_with('\n') {
            line.push('\n');
        }
        let _ = self.0.print(line);
    }
}

struct StdoutOutput;

impl ChatOutput for StdoutOutput {
    fn print_line(&mut self, line: String) {
        println!("{line}");
    }
}

/// Runs the interactive (or piped) full-duplex streaming `o-machine chat` session.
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
    let turn_active = Arc::new(AtomicBool::new(false));
    let (action_tx, mut action_rx) = mpsc::channel::<ReplAction>(32);

    let ChatIo {
        mut output,
        reader_handle,
    } = spawn_chat_io(&layout, mode, Arc::clone(&turn_active), action_tx)?;

    let mut renderer = StreamRenderer::new(mode, !args.hide_thinking);
    let initial_history = args.history;

    loop {
        tokio::select! {
            maybe_event = conn.recv() => {
                let keep_going = handle_data_event(
                    maybe_event,
                    &target,
                    &conn,
                    initial_history,
                    &mut renderer,
                    &turn_active,
                    output.as_mut(),
                    mode,
                )
                .await;
                if !keep_going {
                    break;
                }
            }
            maybe_action = action_rx.recv() => {
                match maybe_action {
                    Some(ReplAction::CancelTurn) => {
                        output.print_line(muted("Cancelling active turn...", mode));
                        let _ = conn.cancel().await;
                    }
                    Some(ReplAction::Exit) | None => {
                        conn.close();
                        break;
                    }
                    Some(ReplAction::Line(line)) => {
                        let should_exit = handle_user_line(
                            &line,
                            &target,
                            &conn,
                            &mut renderer,
                            &turn_active,
                            output.as_mut(),
                            mode,
                        )
                        .await;
                        if should_exit {
                            conn.close();
                            break;
                        }
                    }
                }
            }
        }
    }

    if let Some(handle) = reader_handle {
        handle.abort();
    }
    Ok(())
}

fn spawn_chat_io(
    layout: &ClientLayout,
    mode: ColorMode,
    turn_active: Arc<AtomicBool>,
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
        let handle = tokio::task::spawn_blocking(move || {
            run_tty_editor_loop(editor, &prompt, &history_path, &turn_active, &action_tx);
        });
        Ok(ChatIo {
            output: Box::new(RustylineOutput(printer)),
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
            output: Box::new(StdoutOutput),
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
    turn_active: &AtomicBool,
    output: &mut dyn ChatOutput,
    mode: ColorMode,
) -> bool {
    match maybe_event {
        Some(DataEvent::Connected { reconnected }) => {
            let status = if reconnected {
                "Reconnected"
            } else {
                "Connected"
            };
            output.print_line(running_badge(
                status,
                &target.client.active_endpoint(),
                mode,
            ));
            if !reconnected && initial_history > 0 {
                let _ = conn.sync(0, initial_history).await;
            }
            true
        }
        Some(DataEvent::Frame(frame)) => {
            for rendered in renderer.handle_frame(frame) {
                output.print_line(rendered);
            }
            turn_active.store(renderer.is_turn_active(), Ordering::Release);
            true
        }
        Some(DataEvent::Disconnected { error, will_retry }) => {
            turn_active.store(false, Ordering::Release);
            let msg = if will_retry {
                format!("Connection lost ({error}); reconnecting...")
            } else {
                format!("Disconnected: {error}")
            };
            output.print_line(warning_badge(&msg, mode));
            true
        }
        Some(DataEvent::Closed) | None => {
            turn_active.store(false, Ordering::Release);
            false
        }
    }
}

async fn handle_user_line(
    raw_line: &str,
    target: &ConnectionTarget,
    conn: &ResilientDataConnection,
    renderer: &mut StreamRenderer,
    turn_active: &AtomicBool,
    output: &mut dyn ChatOutput,
    mode: ColorMode,
) -> bool {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() {
        return false;
    }

    if let Some(cmd) = parse_slash_command(trimmed) {
        return handle_slash_command(cmd, target, conn, renderer, turn_active, output, mode).await;
    }

    send_chat_parts(
        conn,
        target,
        vec![Part::text(trimmed)],
        Priority::High,
        turn_active,
        output,
        mode,
    )
    .await;
    false
}

async fn handle_slash_command(
    cmd: SlashCommand,
    target: &ConnectionTarget,
    conn: &ResilientDataConnection,
    renderer: &mut StreamRenderer,
    turn_active: &AtomicBool,
    output: &mut dyn ChatOutput,
    mode: ColorMode,
) -> bool {
    match cmd {
        SlashCommand::Exit => return true,
        SlashCommand::Help => output.print_line(slash_help_text().to_owned()),
        SlashCommand::Cancel => {
            output.print_line(muted("Cancelling active turn...", mode));
            if let Err(err) = conn.cancel().await {
                output.print_line(error_badge(&err.to_string(), mode));
            }
        }
        SlashCommand::Think(explicit) => {
            let next = explicit.unwrap_or(!renderer.show_thinking());
            for flushed in renderer.set_show_thinking(next) {
                output.print_line(flushed);
            }
            let state = if next { "on" } else { "off" };
            output.print_line(muted(&format!("Live thinking stream: {state}"), mode));
        }
        SlashCommand::Urgent(msg) => {
            if msg.is_empty() {
                output.print_line(warning_badge("Usage: /urgent <message>", mode));
            } else {
                send_chat_parts(
                    conn,
                    target,
                    vec![Part::text(msg)],
                    Priority::Urgent,
                    turn_active,
                    output,
                    mode,
                )
                .await;
            }
        }
        SlashCommand::Attach { path, caption } => {
            if path.as_os_str().is_empty() {
                output.print_line(warning_badge("Usage: /attach <path> [caption]", mode));
                return false;
            }
            match upload_attachment(&target.client, &path).await {
                Ok((blob_part, receipt)) => {
                    output.print_line(muted(
                        &format!(
                            "Uploaded {} ({}, {})",
                            receipt.name.as_deref().unwrap_or("file"),
                            receipt.mime,
                            format_bytes(receipt.size_bytes)
                        ),
                        mode,
                    ));
                    let mut parts = vec![blob_part];
                    if let Some(text) = caption {
                        parts.push(Part::text(text));
                    }
                    send_chat_parts(
                        conn,
                        target,
                        parts,
                        Priority::High,
                        turn_active,
                        output,
                        mode,
                    )
                    .await;
                }
                Err(err) => output.print_line(error_badge(&err.to_string(), mode)),
            }
        }
        SlashCommand::Bots => match target.client.roster_bots().await {
            Ok(bots) => output.print_line(render_bots_table_string(&bots, mode)),
            Err(err) => output.print_line(error_badge(&err.to_string(), mode)),
        },
        SlashCommand::Status => match target.client.status().await {
            Ok(snap) => output.print_line(render_status_string(
                &target.label,
                &target.client.active_endpoint(),
                &snap,
                mode,
            )),
            Err(err) => output.print_line(error_badge(&err.to_string(), mode)),
        },
        SlashCommand::Usage => match target.client.usage_summary(None, None, None).await {
            Ok(summary) => output.print_line(render_usage_summary_string(&summary, mode)),
            Err(err) => output.print_line(error_badge(&err.to_string(), mode)),
        },
        SlashCommand::Unknown(token) => {
            output.print_line(warning_badge(
                &format!("Unknown command '{token}'. Type /help for available commands."),
                mode,
            ));
        }
    }
    false
}

async fn send_chat_parts(
    conn: &ResilientDataConnection,
    target: &ConnectionTarget,
    parts: Vec<Part>,
    priority: Priority,
    turn_active: &AtomicBool,
    output: &mut dyn ChatOutput,
    mode: ColorMode,
) {
    let source = Source::new(target.source_id.clone(), "cli");
    let key = next_idempotency_key();
    turn_active.store(true, Ordering::Release);
    if let Err(err) = conn.send(key, source, parts, priority).await {
        turn_active.store(false, Ordering::Release);
        output.print_line(error_badge(&err.to_string(), mode));
    }
}

fn run_tty_editor_loop(
    mut editor: DefaultEditor,
    prompt: &str,
    history_path: &std::path::Path,
    turn_active: &AtomicBool,
    tx: &mpsc::Sender<ReplAction>,
) {
    loop {
        match editor.readline(prompt) {
            Ok(line) => {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    let _ = editor.add_history_entry(trimmed);
                }
                if tx.blocking_send(ReplAction::Line(line)).is_err() {
                    break;
                }
            }
            Err(ReadlineError::Interrupted) => {
                if turn_active.load(Ordering::Acquire) {
                    if tx.blocking_send(ReplAction::CancelTurn).is_err() {
                        break;
                    }
                } else {
                    let _ = tx.blocking_send(ReplAction::Exit);
                    break;
                }
            }
            Err(ReadlineError::Eof | _) => {
                let _ = tx.blocking_send(ReplAction::Exit);
                break;
            }
        }
    }
    persist_history_0600(&mut editor, history_path);
}

fn persist_history_0600(editor: &mut DefaultEditor, history_path: &std::path::Path) {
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
