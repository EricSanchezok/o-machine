// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure slash-command parser and in-session handlers for `om chat`.

use std::path::PathBuf;

/// Structured slash command recognized inside `om chat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    /// `/urgent <message>` — preempts Foreground's active step (`Priority::Urgent`).
    Urgent(String),
    /// `/reply <event_id> <message>` — explicitly replies to a specific same-channel message `#<id>`.
    Reply {
        /// Parsed target event ID (`None` when omitted or non-numeric so caller prints usage).
        event_id: Option<u64>,
        /// Reply message text.
        message: String,
    },
    /// `/attach <path> [caption]` — uploads binary `BlobData` and sends `Part::Blob`.
    Attach {
        /// Local file path to upload.
        path: PathBuf,
        /// Optional companion text message sent alongside the uploaded blob.
        caption: Option<String>,
    },
    /// `/bots` — prints active specialist Bot roster inline.
    Bots,
    /// `/status` — prints live server status card inline.
    Status,
    /// `/usage` — prints cumulative usage & cost summary inline.
    Usage,
    /// `/context` — prints live Foreground context token occupancy and compaction status inline.
    Context,
    /// `/compact [instructions]` — runs synchronous Turn-boundary compaction on Foreground.
    Compact(Option<String>),
    /// `/surface` — prints Foreground's active static `TurnSurface` summary inline.
    Surface,
    /// `/think [on|off]` — toggles or explicitly sets live reasoning/monologue telemetry display.
    Think(Option<bool>),
    /// `/cancel [turn_id]` — cancels this channel's active turn or a specific Foreground `turn_id`.
    Cancel(Option<u64>),
    /// `/help` — prints concise in-session command guide.
    Help,
    /// `/exit` or `/quit` — disconnects cleanly and exits chat.
    Exit,
    /// Unknown slash command (carries the entered token so the user gets immediate feedback).
    Unknown(String),
}

/// Parses an input line starting with `/` into a [`SlashCommand`], returning `None` for normal messages.
#[must_use]
pub fn parse_slash_command(raw: &str) -> Option<SlashCommand> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let (cmd, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((c, r)) => (c, r.trim()),
        None => (trimmed, ""),
    };
    match cmd.to_ascii_lowercase().as_str() {
        "/urgent" => Some(SlashCommand::Urgent(rest.to_owned())),
        "/reply" => {
            let (event_id, message) = parse_reply_args(rest);
            Some(SlashCommand::Reply { event_id, message })
        }
        "/attach" => {
            let (path_str, caption) = parse_attach_args(rest);
            Some(SlashCommand::Attach {
                path: PathBuf::from(path_str),
                caption,
            })
        }
        "/bots" => Some(SlashCommand::Bots),
        "/status" => Some(SlashCommand::Status),
        "/usage" => Some(SlashCommand::Usage),
        "/context" => Some(SlashCommand::Context),
        "/compact" => Some(SlashCommand::Compact(
            (!rest.is_empty()).then(|| rest.to_owned()),
        )),
        "/surface" => Some(SlashCommand::Surface),
        "/think" => match rest.to_ascii_lowercase().as_str() {
            "" => Some(SlashCommand::Think(None)),
            "on" | "true" | "1" => Some(SlashCommand::Think(Some(true))),
            "off" | "false" | "0" => Some(SlashCommand::Think(Some(false))),
            _ => Some(SlashCommand::Unknown(trimmed.to_owned())),
        },
        "/cancel" => {
            if rest.is_empty() {
                Some(SlashCommand::Cancel(None))
            } else {
                let parsed = rest
                    .strip_prefix('#')
                    .unwrap_or(rest)
                    .parse::<u64>()
                    .ok()
                    .filter(|&id| id >= 1);
                match parsed {
                    Some(turn_id) => Some(SlashCommand::Cancel(Some(turn_id))),
                    None => Some(SlashCommand::Unknown(trimmed.to_owned())),
                }
            }
        }
        "/help" | "/?" => Some(SlashCommand::Help),
        "/exit" | "/quit" | "/q" => Some(SlashCommand::Exit),
        _ => Some(SlashCommand::Unknown(cmd.to_owned())),
    }
}

/// Returns concise in-session slash command help text.
#[must_use]
pub const fn slash_help_text() -> &'static str {
    "\
Commands:
  /urgent <msg>          Preempt active step urgently
  /reply <id> <msg>      Reply to channel message #<id>
  /attach <path> [note]  Upload a file to Foreground
  /bots                  Show active specialist bots
  /status                Show live server status
  /usage                 Show token and cost summary
  /context               Show Foreground context usage
  /compact [focus]       Compact Foreground context
  /surface               Show active Foreground surface
  /think [on|off]        Toggle live thinking stream
  /cancel [turn_id]      Cancel active turn (or #turn_id)
  /help                  Show this help
  /exit                  Disconnect and leave chat"
}

fn parse_reply_args(rest: &str) -> (Option<u64>, String) {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return (None, String::new());
    }
    let (raw_id, trailing) = match trimmed.split_once(char::is_whitespace) {
        Some((id, tail)) => (id, tail.trim()),
        None => (trimmed, ""),
    };
    let parsed = raw_id
        .strip_prefix('#')
        .unwrap_or(raw_id)
        .parse::<u64>()
        .ok()
        .filter(|&id| id >= 1);
    (parsed, trailing.to_owned())
}

fn parse_attach_args(rest: &str) -> (&str, Option<String>) {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return ("", None);
    }
    if let Some(after_quote) = trimmed.strip_prefix('"')
        && let Some((quoted_path, trailing)) = after_quote.split_once('"')
    {
        let cap = trailing.trim();
        return (quoted_path, (!cap.is_empty()).then(|| cap.to_owned()));
    }
    match trimmed.split_once(char::is_whitespace) {
        Some((path, trailing)) => {
            let cap = trailing.trim();
            (path, (!cap.is_empty()).then(|| cap.to_owned()))
        }
        None => (trimmed, None),
    }
}
