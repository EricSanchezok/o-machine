// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full-duplex streaming terminal REPL (`om chat`) combining true token-by-token
//! `stdout` streaming during active turns with a persistent `rustyline` prompt (`ExternalPrinter`
//! + `0600` history) when idle, preserving native terminal scrollback and mouse text selection.

pub mod commands;
pub mod stream;

use std::io::stdout;
use std::path::Path;
use std::time::Duration;

use clap::Args;
use host::fs::write_secret_0600_atomic;
use host::theme::{
    ColorMode, error_badge, is_interactive_tty, muted, render_header, running_badge, warning_badge,
};
use proto::event::{Part, Priority};
use rand::RngExt as _;
use rustyline::{DefaultEditor, ExternalPrinter};
use sdk::{DataEvent, ResilientDataConnection};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::sync::mpsc;

use crate::cli::attach::upload_attachment;
use crate::cli::chat::commands::{SlashCommand, parse_slash_command, slash_help_text};
use crate::cli::chat::stream::{
    StreamOutput, StreamRenderer, TrajectoryTracker, write_stream_outputs,
};
use crate::cli::ui::{
    format_bytes, render_bots_table_string, render_status_string, render_usage_summary_string,
};
use crate::env::detect_color_mode;
use crate::error::Result;
use crate::layout::ClientLayout;
use crate::target::{ConnectionTarget, TargetOptions};

/// CLI arguments for `om chat`.
#[derive(Debug, Args)]
pub struct ChatArgs {
    /// Number of recent channel events to sync on connect (`0` skips initial replay).
    #[arg(long, default_value_t = 20)]
    pub history: u32,
    /// Hide live reasoning and internal monologue telemetry by default (toggleable via `/think`).
    #[arg(long)]
    pub hide_thinking: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnPhase {
    Idle,
    Streaming { cancel_requested: bool },
}

impl TurnPhase {
    #[inline]
    const fn is_streaming(self) -> bool {
        matches!(self, Self::Streaming { .. })
    }
}

enum ReplAction {
    Line(String),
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
    is_tty: bool,
    idle_printer: Option<Box<dyn IdlePrinter>>,
    prompt_req_tx: Option<mpsc::Sender<()>>,
    reader_handle: Option<tokio::task::JoinHandle<()>>,
}

impl ChatIo {
    async fn request_next_prompt(&self) {
        if let Some(tx) = &self.prompt_req_tx {
            let _ = tx.send(()).await;
        }
    }

    fn print_idle_line(&mut self, line: String) {
        if let Some(printer) = self.idle_printer.as_mut() {
            printer.print_block(line);
        } else {
            println!("{line}");
        }
    }

    async fn shutdown(mut self, wait_for_reader: bool) {
        drop(self.prompt_req_tx.take());
        let Some(handle) = self.reader_handle.take() else {
            return;
        };
        if !self.is_tty {
            if !wait_for_reader {
                handle.abort();
            }
            let _ = tokio::time::timeout(Duration::from_millis(100), handle).await;
            return;
        }
        let budget = if wait_for_reader {
            Duration::from_millis(250)
        } else {
            Duration::from_millis(50)
        };
        // Avoid hanging forever on a blocking TTY `editor.readline()` after remote disconnect.
        let _ = tokio::time::timeout(budget, handle).await;
    }
}

struct ChatSession {
    target: ConnectionTarget,
    conn: ResilientDataConnection,
    initial_history: u32,
    renderer: StreamRenderer,
    tracker: TrajectoryTracker,
    phase: TurnPhase,
    prompt_started: bool,
    idle_token_buf: String,
    io: ChatIo,
    mode: ColorMode,
}

impl ChatSession {
    async fn run(mut self, mut action_rx: mpsc::Receiver<ReplAction>) {
        let mut user_initiated_exit = false;
        loop {
            let streaming = self.phase.is_streaming();
            let ready_for_input = !streaming && self.prompt_started;
            tokio::select! {
                maybe_event = self.conn.recv() => {
                    if !self.handle_data_event(maybe_event).await {
                        break;
                    }
                }
                maybe_action = action_rx.recv(), if ready_for_input => {
                    match maybe_action {
                        Some(ReplAction::Exit) | None => {
                            user_initiated_exit = true;
                            self.conn.close();
                            break;
                        }
                        Some(ReplAction::Line(line)) => {
                            if !self.handle_user_line(&line).await {
                                user_initiated_exit = true;
                                self.conn.close();
                                break;
                            }
                        }
                    }
                }
                _ = tokio::signal::ctrl_c(), if streaming => {
                    self.handle_streaming_ctrl_c().await;
                }
            }
        }
        self.io.shutdown(user_initiated_exit).await;
    }

    async fn handle_data_event(&mut self, maybe_event: Option<DataEvent>) -> bool {
        match maybe_event {
            Some(DataEvent::Connected { reconnected }) => {
                let status = if reconnected {
                    "Reconnected"
                } else {
                    "Connected"
                };
                let badge = running_badge(status, &self.target.client.active_endpoint(), self.mode);
                if self.phase.is_streaming() || !self.prompt_started {
                    println!("{badge}");
                } else {
                    self.io.print_idle_line(badge);
                }
                if !reconnected && self.initial_history > 0 {
                    let _ = self.conn.sync(0, self.initial_history).await;
                }
                if !self.prompt_started {
                    self.prompt_started = true;
                    self.io.request_next_prompt().await;
                }
                true
            }
            Some(DataEvent::Frame(frame)) => {
                self.tracker.observe(&frame);
                let ended = self.phase.is_streaming() && self.tracker.is_settled();
                let outputs = self.renderer.handle_frame(frame);
                if self.phase.is_streaming() {
                    write_stream_outputs(&mut stdout().lock(), &outputs);
                    if ended {
                        self.tracker.reset_submission();
                        self.phase = TurnPhase::Idle;
                        self.io.request_next_prompt().await;
                    }
                } else {
                    self.emit_outputs_idle(&outputs);
                }
                true
            }
            Some(DataEvent::Disconnected { error, will_retry }) => {
                let msg = if will_retry {
                    format!("Connection lost ({error}); reconnecting...")
                } else {
                    format!("Disconnected: {error}")
                };
                if self.phase.is_streaming() {
                    write_stream_outputs(&mut stdout().lock(), &self.renderer.finish_turn());
                    println!("{}", warning_badge(&msg, self.mode));
                    self.tracker.reset_submission();
                    self.phase = TurnPhase::Idle;
                    self.io.request_next_prompt().await;
                } else {
                    self.io.print_idle_line(warning_badge(&msg, self.mode));
                }
                true
            }
            Some(DataEvent::Closed) | None => {
                if self.phase.is_streaming() {
                    write_stream_outputs(&mut stdout().lock(), &self.renderer.finish_turn());
                    self.tracker.reset_submission();
                    self.phase = TurnPhase::Idle;
                }
                false
            }
        }
    }

    async fn handle_user_line(&mut self, raw_line: &str) -> bool {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            self.io.request_next_prompt().await;
            return true;
        }
        if let Some(cmd) = parse_slash_command(trimmed) {
            return self.handle_slash_command(cmd).await;
        }
        self.send_parts(vec![Part::text(trimmed)], Priority::High, None)
            .await;
        true
    }

    async fn handle_slash_command(&mut self, cmd: SlashCommand) -> bool {
        match cmd {
            SlashCommand::Exit => return false,
            SlashCommand::Help => println!("{}", slash_help_text()),
            SlashCommand::Cancel(turn_id) => self.handle_cancel_slash(turn_id).await,
            SlashCommand::Think(explicit) => {
                let next = explicit.unwrap_or(!self.renderer.show_thinking());
                write_stream_outputs(&mut stdout().lock(), &self.renderer.set_show_thinking(next));
                let state = if next { "on" } else { "off" };
                println!(
                    "{}",
                    muted(&format!("Live thinking stream: {state}"), self.mode)
                );
            }
            SlashCommand::Urgent(msg) => {
                if msg.is_empty() {
                    println!("{}", warning_badge("Usage: /urgent <message>", self.mode));
                } else {
                    self.send_parts(vec![Part::text(msg)], Priority::Urgent, None)
                        .await;
                    return true;
                }
            }
            SlashCommand::Reply { event_id, message } => {
                if let (Some(reply_id), false) = (event_id, message.is_empty()) {
                    self.send_parts(vec![Part::text(message)], Priority::High, Some(reply_id))
                        .await;
                    return true;
                }
                println!(
                    "{}",
                    warning_badge("Usage: /reply <event_id> <message>", self.mode)
                );
            }
            SlashCommand::Attach { path, caption } => {
                if self.handle_attach_slash(&path, caption).await {
                    return true;
                }
            }
            SlashCommand::Bots => match self.target.client.bots().roster().await {
                Ok(bots) => println!("{}", render_bots_table_string(&bots, self.mode)),
                Err(err) => println!("{}", error_badge(&err.to_string(), self.mode)),
            },
            SlashCommand::Status => match self.target.client.status().await {
                Ok(snap) => println!(
                    "{}",
                    render_status_string(
                        &self.target.machine_label,
                        &self.target.client.active_endpoint(),
                        self.target.client.active_transport(),
                        &snap,
                        self.mode,
                    )
                ),
                Err(err) => println!("{}", error_badge(&err.to_string(), self.mode)),
            },
            SlashCommand::Usage => match self
                .target
                .client
                .telemetry()
                .usage_summary(None, None, None)
                .await
            {
                Ok(summary) => println!("{}", render_usage_summary_string(&summary, self.mode)),
                Err(err) => println!("{}", error_badge(&err.to_string(), self.mode)),
            },
            SlashCommand::Context => self.handle_context_slash().await,
            SlashCommand::Compact(instructions) => self.handle_compact_slash(instructions).await,
            SlashCommand::Surface => self.handle_surface_slash().await,
            SlashCommand::Unknown(token) => {
                println!(
                    "{}",
                    warning_badge(
                        &format!("Unknown command '{token}'. Type /help for available commands."),
                        self.mode,
                    )
                );
            }
        }
        self.io.request_next_prompt().await;
        true
    }

    async fn handle_cancel_slash(&self, turn_id: Option<u64>) {
        match turn_id {
            None => {
                println!("{}", muted("Cancelling active turn...", self.mode));
                if let Err(err) = self.conn.cancel().await {
                    println!("{}", error_badge(&err.to_string(), self.mode));
                }
            }
            Some(tid) => {
                println!(
                    "{}",
                    muted(&format!("Cancelling turn #{tid}..."), self.mode)
                );
                if let Err(err) = self.target.client.timeline().cancel(None, Some(tid)).await {
                    println!("{}", error_badge(&err.to_string(), self.mode));
                }
            }
        }
    }

    async fn handle_attach_slash(
        &mut self,
        path: &std::path::Path,
        caption: Option<String>,
    ) -> bool {
        if path.as_os_str().is_empty() {
            println!(
                "{}",
                warning_badge("Usage: /attach <path> [caption]", self.mode)
            );
            return false;
        }
        match upload_attachment(&self.target.client, path).await {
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
                        self.mode,
                    )
                );
                let mut parts = vec![blob_part];
                if let Some(text) = caption {
                    parts.push(Part::text(text));
                }
                self.send_parts(parts, Priority::High, None).await;
                true
            }
            Err(err) => {
                println!("{}", error_badge(&err.to_string(), self.mode));
                false
            }
        }
    }

    async fn handle_context_slash(&self) {
        match self
            .target
            .client
            .timeline()
            .context("foreground", false)
            .await
        {
            Ok(snap) => println!(
                "{}",
                crate::cli::ui::render_timeline_context_string(&snap, self.mode)
            ),
            Err(err) => println!("{}", error_badge(&err.to_string(), self.mode)),
        }
    }

    async fn handle_compact_slash(&self, instructions: Option<String>) {
        println!("{}", muted("Compacting Foreground context...", self.mode));
        let req = sdk::TimelineCompactRequest {
            timeline: "foreground".to_owned(),
            keep_recent: None,
            instructions,
        };
        match self.target.client.timeline().compact(&req).await {
            Ok(receipt) => println!(
                "{}",
                crate::cli::ui::render_timeline_compact_string(&receipt, self.mode)
            ),
            Err(err) => println!("{}", error_badge(&err.to_string(), self.mode)),
        }
    }

    async fn handle_surface_slash(&self) {
        match self
            .target
            .client
            .timeline()
            .surface("foreground", false)
            .await
        {
            Ok(snap) => println!(
                "{}",
                crate::cli::ui::render_timeline_surface_string(&snap, self.mode)
            ),
            Err(err) => println!("{}", error_badge(&err.to_string(), self.mode)),
        }
    }

    async fn send_parts(&mut self, parts: Vec<Part>, priority: Priority, reply_to: Option<u64>) {
        let key = next_idempotency_key();
        self.tracker.track_submission(key.clone());
        let res = match reply_to {
            Some(reply_id) => self.conn.send_reply(key, parts, priority, reply_id).await,
            None => self.conn.send(key, parts, priority).await,
        };
        if let Err(err) = res {
            self.tracker.reset_submission();
            println!("{}", error_badge(&err.to_string(), self.mode));
            self.io.request_next_prompt().await;
        } else {
            self.phase = TurnPhase::Streaming {
                cancel_requested: false,
            };
        }
    }

    async fn handle_streaming_ctrl_c(&mut self) {
        match self.phase {
            TurnPhase::Streaming {
                cancel_requested: false,
            } => {
                self.phase = TurnPhase::Streaming {
                    cancel_requested: true,
                };
                write_stream_outputs(&mut stdout().lock(), &self.renderer.finish_turn());
                println!("{}", muted("  (cancelling active turn...)", self.mode));
                let _ = self.conn.cancel().await;
            }
            TurnPhase::Streaming {
                cancel_requested: true,
            } => {
                write_stream_outputs(&mut stdout().lock(), &self.renderer.finish_turn());
                self.tracker.reset_submission();
                self.phase = TurnPhase::Idle;
                self.io.request_next_prompt().await;
            }
            TurnPhase::Idle => {}
        }
    }

    fn emit_outputs_idle(&mut self, outputs: &[StreamOutput]) {
        for item in outputs {
            match item {
                StreamOutput::Token(chunk) => {
                    self.idle_token_buf.push_str(chunk);
                    while let Some(pos) = self.idle_token_buf.find('\n') {
                        let line: String = self.idle_token_buf.drain(..=pos).collect();
                        let trimmed = line.trim_end_matches('\n').to_owned();
                        self.io.print_idle_line(trimmed);
                    }
                }
                StreamOutput::Block(block) => {
                    if !self.idle_token_buf.is_empty() {
                        let tail = std::mem::take(&mut self.idle_token_buf);
                        self.io.print_idle_line(tail);
                    }
                    self.io.print_idle_line(block.clone());
                }
            }
        }
    }
}

/// Runs the interactive (or piped) token-streaming `om chat` session.
pub async fn run_chat(target_opts: &TargetOptions, args: &ChatArgs) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let mode = detect_color_mode();
    let layout = ClientLayout::new(&target_opts.cli_dir);

    println!(
        "{}",
        render_header(&format!("Chat · {}", target.machine_label), mode)
    );
    println!(
        "{}",
        muted(
            "Type a message, /help for commands, or Ctrl+C to cancel a turn / exit.",
            mode
        )
    );

    let conn = target.client.connect_data_resilient("cli", 0);
    let (action_tx, action_rx) = mpsc::channel::<ReplAction>(32);
    let io = spawn_chat_io(&layout, mode, action_tx)?;

    let session = ChatSession {
        target,
        conn,
        initial_history: args.history,
        renderer: StreamRenderer::new(mode, !args.hide_thinking),
        tracker: TrajectoryTracker::new(),
        phase: TurnPhase::Idle,
        prompt_started: false,
        idle_token_buf: String::new(),
        io,
        mode,
    };
    session.run(action_rx).await;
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
            is_tty: true,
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
            is_tty: false,
            idle_printer: None,
            prompt_req_tx: None,
            reader_handle: Some(handle),
        })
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
