// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Synchronous zero-Tokio multicall CLI (`om-call`) invoked from inside Bot `exec` processes.
//!
//! Dispatched directly from `oms-ext-workspace`'s `main()` when `argv[0]` basename is `om-call`
//! (`om-call.exe`), keeping cold-start latency under a few milliseconds with zero async runtime
//! initialization, single-connection `List` + `Invoke` reuse over per-process UDS (Unix) or
//! auth-first loopback TCP (Windows), and unified `--output json|text` formatting.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use proto::Value;
use proto::capability::{KERNEL_GROUP_NAME, format_capability_error};
use proto::event::{Part, Priority};
use serde_json::{Map, json};

use crate::call_bridge::{
    BridgeBlobFileArg, BridgeCapabilityItem, BridgeInvokeRequest, BridgeInvokeResponse,
    BridgeListResponse, BridgeNotifyBlobArg, BridgeNotifyRequest, BridgeRequest, BridgeResponse,
    MAX_REQUEST_FRAME_BYTES, MAX_RESPONSE_FRAME_BYTES, read_frame_sync, write_frame_sync,
};
use crate::env::{OmCallEndpoint, load_om_call_endpoint, om_call_cli_args, om_call_current_dir};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const READ_WRITE_TIMEOUT: Duration = Duration::from_secs(255);
const MAX_SCHEMA_DEPTH: usize = 4;

/// Output formatting mode for `om-call`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Text,
    Json,
}

#[derive(Debug, Clone)]
struct CliError {
    code: String,
    message: String,
    formatted_text: Option<String>,
}

impl CliError {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            formatted_text: None,
        }
    }

    fn raw_capability_error(text: String) -> Self {
        Self {
            code: "capability_error".to_owned(),
            message: text.clone(),
            formatted_text: Some(text),
        }
    }

    fn write(&self, format: OutputFormat, stderr: &mut dyn Write) {
        match format {
            OutputFormat::Json => {
                let payload = json!({
                    "ok": false,
                    "error": {
                        "code": self.code,
                        "message": self.message,
                    }
                });
                let _ = writeln!(stderr, "{payload}");
            }
            OutputFormat::Text => {
                if let Some(ref raw) = self.formatted_text {
                    let _ = writeln!(stderr, "{raw}");
                } else {
                    let _ = writeln!(
                        stderr,
                        "{}",
                        format_capability_error(&self.code, &self.message)
                    );
                }
            }
        }
    }
}

/// Entrypoint invoked by `oms-ext-workspace` when `argv[0]` basename is `om-call`.
#[must_use]
pub fn run_from_env_and_args() -> ExitCode {
    let args = om_call_cli_args();
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    let mut stdin = std::io::stdin().lock();
    run_with_io(&args, None, None, &mut stdin, &mut stdout, &mut stderr)
}

/// Testable core CLI runner accepting explicit endpoint/cwd overrides and custom I/O streams.
#[must_use]
pub fn run_with_io(
    args: &[String],
    endpoint_override: Option<&OmCallEndpoint>,
    cwd_override: Option<&Path>,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let (global_format, rest) = match parse_leading_global_flags(args) {
        Ok(pair) => pair,
        Err(err) => {
            err.write(OutputFormat::Text, stderr);
            return ExitCode::FAILURE;
        }
    };
    let output_format = global_format.unwrap_or(OutputFormat::Text);

    if rest.is_empty() || matches!(rest[0].as_str(), "-h" | "--help" | "help") {
        let _ = writeln!(stdout, "{}", top_level_usage());
        return ExitCode::SUCCESS;
    }

    let endpoint = match endpoint_override {
        Some(ep) => ep.clone(),
        None => match load_om_call_endpoint() {
            Ok(ep) => ep,
            Err(msg) => {
                CliError::new("environment", msg).write(output_format, stderr);
                return ExitCode::FAILURE;
            }
        },
    };

    let owned_cwd = if cwd_override.is_none() && endpoint_override.is_none() {
        om_call_current_dir()
    } else {
        None
    };
    let cwd = cwd_override.or(owned_cwd.as_deref());

    // Buffer `--stdin` / `--json -` completely before opening the bridge connection so slow piped
    // producers cannot trigger the bridge's 5s inter-frame read timeout.
    let prebuffered_stdin = if !matches!(rest[0].as_str(), "list" | "notify")
        && invoke_args_need_stdin(rest)
    {
        let mut raw = String::new();
        if let Err(err) = stdin.read_to_string(&mut raw) {
            CliError::new("io_error", format!("read stdin: {err}")).write(output_format, stderr);
            return ExitCode::FAILURE;
        }
        Some(raw)
    } else {
        None
    };

    let mut client = match BridgeClient::connect(&endpoint) {
        Ok(c) => c,
        Err(err) => {
            err.write(output_format, stderr);
            return ExitCode::FAILURE;
        }
    };

    let (res, final_format) = match rest[0].as_str() {
        "list" => run_list(&mut client, &rest[1..], global_format, stdout),
        "notify" => run_notify(&mut client, &rest[1..], global_format, cwd, stdout),
        _ => run_invoke(
            &mut client,
            rest,
            global_format,
            cwd,
            prebuffered_stdin,
            stdin,
            stdout,
        ),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            err.write(final_format, stderr);
            ExitCode::FAILURE
        }
    }
}

fn parse_leading_global_flags(
    args: &[String],
) -> std::result::Result<(Option<OutputFormat>, &[String]), CliError> {
    let mut format = None;
    let mut idx = 0_usize;
    while idx < args.len() {
        match args[idx].as_str() {
            "-o" | "--output" => {
                let val = args.get(idx + 1).ok_or_else(|| {
                    CliError::new(
                        "invalid_arguments",
                        "missing value for '--output' (expected 'text' or 'json')",
                    )
                })?;
                format = Some(parse_output_format(val)?);
                idx += 2;
            }
            other if other.starts_with("--output=") => {
                let val = &other["--output=".len()..];
                format = Some(parse_output_format(val)?);
                idx += 1;
            }
            other if other.starts_with("-o=") => {
                let val = &other["-o=".len()..];
                format = Some(parse_output_format(val)?);
                idx += 1;
            }
            _ => break,
        }
    }
    Ok((format, &args[idx..]))
}

fn parse_output_format(raw: &str) -> std::result::Result<OutputFormat, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "text" => Ok(OutputFormat::Text),
        "json" => Ok(OutputFormat::Json),
        other => Err(CliError::new(
            "invalid_arguments",
            format!("invalid output format '{other}'; allowed: text, json"),
        )),
    }
}

fn top_level_usage() -> &'static str {
    "Usage:\n  om-call [-o json|text] list\n  om-call [-o json|text] <group> [--help]\n  om-call <group> <tool> --help | --schema\n  om-call [-o json|text] <group> <tool> [--flag value ...] [--json '{...}'|@file.json] [--stdin]\n                         [--blob-file field=path[;mime=type][;name=file] ...] [--save-blobs dir]\n  om-call [-o json|text] notify <text> [--priority low|normal|high|urgent]\n                         [--blob-file path[;mime=type][;name=file] ...]\n\nNotes:\n  - Run `om-call list` to discover all mounted commands, or `om-call <group>` to list one group.\n  - Pass `-o json` (or `--output json`) for stable machine-readable JSON (`{ok, data, text, blobs}`).\n  - Pass `--json @args.json` (or `@file.json` on object/array flags) to load JSON from a file.\n  - Coordinate objects (`{x,y,z}`) and numeric arrays accept compact `x,y,z` syntax (e.g. `--origin 10,64,-20`).\n  - Built-in commands (such as `read_blob`, `query_bots`) use bare names: `om-call read_blob --help`."
}

fn run_list(
    client: &mut BridgeClient,
    rest: &[String],
    global_format: Option<OutputFormat>,
    stdout: &mut dyn Write,
) -> (std::result::Result<(), CliError>, OutputFormat) {
    let mut format = global_format.unwrap_or(OutputFormat::Text);
    let mut idx = 0_usize;
    while idx < rest.len() {
        match rest[idx].as_str() {
            "-o" | "--output" => {
                let Some(val) = rest.get(idx + 1) else {
                    return (
                        Err(CliError::new(
                            "invalid_arguments",
                            "missing value for '--output' (expected 'text' or 'json')",
                        )),
                        format,
                    );
                };
                match parse_output_format(val) {
                    Ok(f) => format = f,
                    Err(e) => return (Err(e), format),
                }
                idx += 2;
            }
            other if other.starts_with("--output=") => {
                match parse_output_format(&other["--output=".len()..]) {
                    Ok(f) => format = f,
                    Err(e) => return (Err(e), format),
                }
                idx += 1;
            }
            "-h" | "--help" => {
                let _ = writeln!(stdout, "Usage: om-call [-o json|text] list");
                return (Ok(()), format);
            }
            other => {
                return (
                    Err(CliError::new(
                        "invalid_arguments",
                        format!(
                            "unknown option '{other}' for 'om-call list' (use `-o json` for JSON output)"
                        ),
                    )),
                    format,
                );
            }
        }
    }

    let list = match client.list(true) {
        Ok(l) => l,
        Err(err) => return (Err(err), format),
    };
    write_capability_list(list.bot_id.as_ref(), &list.capabilities, format, stdout);
    (Ok(()), format)
}

fn write_capability_list(
    bot_id: &str,
    items: &[BridgeCapabilityItem],
    format: OutputFormat,
    stdout: &mut dyn Write,
) {
    if format == OutputFormat::Json {
        let payload = json!({
            "ok": true,
            "bot_id": bot_id,
            "capabilities": items,
        });
        if let Ok(rendered) = serde_json::to_string_pretty(&payload) {
            let _ = writeln!(stdout, "{rendered}");
        }
        return;
    }
    if items.is_empty() {
        let _ = writeln!(stdout, "(no capabilities mounted)");
        return;
    }
    let width = items
        .iter()
        .map(|c| c.command.len())
        .max()
        .unwrap_or(12)
        .min(36);
    for item in items {
        let summary = first_sentence(&item.description, 110);
        let _ = writeln!(stdout, "{:<width$}  {summary}", item.command);
    }
}

#[allow(clippy::too_many_lines)]
fn run_notify(
    client: &mut BridgeClient,
    rest: &[String],
    global_format: Option<OutputFormat>,
    cwd: Option<&Path>,
    stdout: &mut dyn Write,
) -> (std::result::Result<(), CliError>, OutputFormat) {
    let mut format = global_format.unwrap_or(OutputFormat::Text);
    if rest.is_empty() {
        let _ = writeln!(
            stdout,
            "Usage: om-call [-o json|text] notify <text> [--priority low|normal|high|urgent] [--blob-file path[;mime=type][;name=file] ...]\n\nSends an alert directly to this Bot's inbox without terminating your running script."
        );
        return (Ok(()), format);
    }

    let mut text_parts: Vec<String> = Vec::new();
    let mut priority: Option<Priority> = None;
    let mut blob_files: Vec<BridgeNotifyBlobArg> = Vec::new();
    let mut after_double_dash = false;
    let mut idx = 0_usize;
    while idx < rest.len() {
        let arg = &rest[idx];
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            idx += 1;
            continue;
        }
        if !after_double_dash {
            if arg == "-h" || arg == "--help" {
                let _ = writeln!(
                    stdout,
                    "Usage: om-call [-o json|text] notify <text> [--priority low|normal|high|urgent] [--blob-file path[;mime=type][;name=file] ...]"
                );
                return (Ok(()), format);
            }
            if arg == "-o" || arg == "--output" {
                let Some(val) = rest.get(idx + 1) else {
                    return (
                        Err(CliError::new(
                            "invalid_arguments",
                            "missing value for '--output'",
                        )),
                        format,
                    );
                };
                match parse_output_format(val) {
                    Ok(f) => format = f,
                    Err(e) => return (Err(e), format),
                }
                idx += 2;
                continue;
            }
            if let Some(val) = arg.strip_prefix("--output=") {
                match parse_output_format(val) {
                    Ok(f) => format = f,
                    Err(e) => return (Err(e), format),
                }
                idx += 1;
                continue;
            }
            if arg == "--priority" {
                let Some(val) = rest.get(idx + 1) else {
                    return (
                        Err(CliError::new(
                            "invalid_arguments",
                            "missing value for '--priority'",
                        )),
                        format,
                    );
                };
                match parse_priority(val) {
                    Ok(p) => priority = Some(p),
                    Err(e) => return (Err(e), format),
                }
                idx += 2;
                continue;
            }
            if let Some(val) = arg.strip_prefix("--priority=") {
                match parse_priority(val) {
                    Ok(p) => priority = Some(p),
                    Err(e) => return (Err(e), format),
                }
                idx += 1;
                continue;
            }
            if arg == "--blob-file" {
                let Some(val) = rest.get(idx + 1) else {
                    return (
                        Err(CliError::new(
                            "invalid_arguments",
                            "missing path for '--blob-file'",
                        )),
                        format,
                    );
                };
                match parse_notify_blob_arg(val, cwd) {
                    Ok(b) => blob_files.push(b),
                    Err(e) => return (Err(e), format),
                }
                idx += 2;
                continue;
            }
            if let Some(val) = arg.strip_prefix("--blob-file=") {
                match parse_notify_blob_arg(val, cwd) {
                    Ok(b) => blob_files.push(b),
                    Err(e) => return (Err(e), format),
                }
                idx += 1;
                continue;
            }
            if arg.starts_with("--") {
                return (
                    Err(CliError::new(
                        "invalid_arguments",
                        format!("unknown option '{arg}' for 'om-call notify'"),
                    )),
                    format,
                );
            }
        }
        text_parts.push(arg.clone());
        idx += 1;
    }

    let req = BridgeNotifyRequest {
        text: text_parts.join(" "),
        priority,
        blob_files,
    };
    let receipt = match client.notify(req) {
        Ok(r) => r,
        Err(err) => return (Err(err), format),
    };
    if format == OutputFormat::Json {
        let _ = writeln!(
            stdout,
            "{}",
            json!({ "ok": true, "delivered": receipt.delivered })
        );
    }
    (Ok(()), format)
}

fn parse_priority(raw: &str) -> std::result::Result<Priority, CliError> {
    serde_json::from_value(Value::String(raw.trim().to_ascii_lowercase())).map_err(|_| {
        CliError::new(
            "invalid_arguments",
            format!("invalid priority '{raw}'; allowed: low, normal, high, urgent"),
        )
    })
}

enum ResolvedCommand<'a> {
    Capability(&'a BridgeCapabilityItem, &'a [String]),
    GroupListing(&'a str, Vec<&'a BridgeCapabilityItem>, &'a [String]),
}

fn invoke_args_need_stdin(rest: &[String]) -> bool {
    let mut idx = 1_usize;
    while idx < rest.len() {
        let token = rest[idx].as_str();
        if token == "--" {
            break;
        }
        match token {
            "--stdin" => return true,
            "--json" => {
                if rest
                    .get(idx + 1)
                    .is_some_and(|v| matches!(v.as_str(), "-" | "@-"))
                {
                    return true;
                }
                idx += 2;
            }
            "-o" | "--output" | "--blob-file" | "--save-blobs" => {
                idx += 2;
            }
            other => {
                if let Some(val) = other.strip_prefix("--json=")
                    && matches!(val, "-" | "@-")
                {
                    return true;
                }
                idx += 1;
            }
        }
    }
    false
}

#[allow(clippy::too_many_lines)]
fn run_invoke(
    client: &mut BridgeClient,
    args: &[String],
    global_format: Option<OutputFormat>,
    cwd: Option<&Path>,
    prebuffered_stdin: Option<String>,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
) -> (std::result::Result<(), CliError>, OutputFormat) {
    let default_format = global_format.unwrap_or(OutputFormat::Text);
    let mut list = match client.list(false) {
        Ok(l) => l,
        Err(err) => return (Err(err), default_format),
    };

    // On a target miss against the 5s cached list, refresh once automatically before failing.
    if resolve_command(&list.capabilities, args).is_err()
        && let Ok(fresh) = client.list(true)
    {
        list = fresh;
    }

    let resolved = match resolve_command(&list.capabilities, args) {
        Ok(r) => r,
        Err(err) => return (Err(err), default_format),
    };

    match resolved {
        ResolvedCommand::GroupListing(group_label, group_items, rest) => {
            let mut format = default_format;
            let mut idx = 0_usize;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "-h" | "--help" => idx += 1,
                    "-o" | "--output" => {
                        let Some(val) = rest.get(idx + 1) else {
                            return (
                                Err(CliError::new(
                                    "invalid_arguments",
                                    "missing value for '--output'",
                                )),
                                format,
                            );
                        };
                        match parse_output_format(val) {
                            Ok(f) => format = f,
                            Err(e) => return (Err(e), format),
                        }
                        idx += 2;
                    }
                    other if other.starts_with("--output=") => {
                        match parse_output_format(&other["--output=".len()..]) {
                            Ok(f) => format = f,
                            Err(e) => return (Err(e), format),
                        }
                        idx += 1;
                    }
                    other => {
                        let available: Vec<&str> =
                            group_items.iter().map(|i| i.command.as_str()).collect();
                        return (
                            Err(CliError::new(
                                "capability_not_found",
                                format!(
                                    "unknown command '{group_label} {other}'. Available commands: {}",
                                    available.join(", ")
                                ),
                            )),
                            format,
                        );
                    }
                }
            }
            let owned: Vec<BridgeCapabilityItem> = group_items.into_iter().cloned().collect();
            write_capability_list(list.bot_id.as_ref(), &owned, format, stdout);
            (Ok(()), format)
        }
        ResolvedCommand::Capability(item, rest) => {
            let parsed = match parse_capability_flags(
                item,
                rest,
                global_format,
                cwd,
                prebuffered_stdin,
                stdin,
            ) {
                Ok(p) => p,
                Err((err, fmt)) => return (Err(err), fmt),
            };
            let format = parsed.output_format;
            if parsed.show_help {
                let _ = write!(stdout, "{}", render_capability_help(item));
                return (Ok(()), format);
            }
            if parsed.show_schema {
                match serde_json::to_string_pretty(&item.params_schema) {
                    Ok(rendered) => {
                        let _ = writeln!(stdout, "{rendered}");
                        return (Ok(()), format);
                    }
                    Err(e) => return (Err(CliError::new("internal", e.to_string())), format),
                }
            }

            let req = BridgeInvokeRequest {
                capability: item.name.clone(),
                args: Value::Object(parsed.args),
                blob_files: parsed.blob_files,
                save_blobs_dir: parsed.save_blobs_dir,
            };
            let outcome = match client.invoke(req) {
                Ok(r) => r,
                Err(err) => return (Err(err), format),
            };
            if outcome.is_error {
                let err_text = render_parts_text(&outcome.parts);
                let err = if err_text.is_empty() {
                    CliError::new("capability_error", "capability returned an error")
                } else {
                    CliError::raw_capability_error(err_text)
                };
                return (Err(err), format);
            }

            write_success_output(&item.name, &outcome, format, stdout);
            (Ok(()), format)
        }
    }
}

fn resolve_command<'a>(
    items: &'a [BridgeCapabilityItem],
    args: &'a [String],
) -> std::result::Result<ResolvedCommand<'a>, CliError> {
    let first = &args[0];
    let first_snake = first.replace('-', "_");

    // 1. Exact encoded wire name or bare command (`read_blob`, `read-blob`, `ext_embodied_b_minecraft__query`).
    if let Some(found) = items.iter().find(|item| {
        item.name == *first
            || item.command == *first
            || (item.alias.is_none() && item.raw_name == first_snake)
    }) {
        return Ok(ResolvedCommand::Capability(found, &args[1..]));
    }

    // 2. Dot form (`minecraft.query`, `minecraft.design-blueprint`, `kernel.read_blob`).
    if let Some((prefix, tool)) = first.split_once('.')
        && let Some(found) = find_by_group_and_tool(items, prefix, tool)
    {
        return Ok(ResolvedCommand::Capability(found, &args[1..]));
    }

    // 3. Space form (`minecraft query`, `minecraft design-blueprint`, `kernel read_blob`).
    if args.len() >= 2
        && !args[1].starts_with('-')
        && let Some(found) = find_by_group_and_tool(items, first, &args[1])
    {
        return Ok(ResolvedCommand::Capability(found, &args[2..]));
    }

    // 4. Valid group prefix with no subcommand or `--help` / `-o json` -> list that group's tools.
    let group_matches: Vec<&BridgeCapabilityItem> = items
        .iter()
        .filter(|item| matches_group_prefix(item, first))
        .collect();
    if !group_matches.is_empty() {
        return Ok(ResolvedCommand::GroupListing(
            first.as_str(),
            group_matches,
            &args[1..],
        ));
    }

    let requested = if args.len() >= 2 && !args[1].starts_with('-') {
        format!("{first} {}", args[1])
    } else {
        first.clone()
    };
    Err(CliError::new(
        "capability_not_found",
        format!("unknown command '{requested}'. Run `om-call list` to see available commands."),
    ))
}

fn matches_group_prefix(item: &BridgeCapabilityItem, prefix: &str) -> bool {
    item.alias.as_deref() == Some(prefix)
        || item.group == prefix
        || (item.group == KERNEL_GROUP_NAME && prefix == KERNEL_GROUP_NAME)
}

fn find_by_group_and_tool<'a>(
    items: &'a [BridgeCapabilityItem],
    prefix: &str,
    tool: &str,
) -> Option<&'a BridgeCapabilityItem> {
    let tool_snake = tool.replace('-', "_");
    items.iter().find(|item| {
        matches_group_prefix(item, prefix) && (item.raw_name == tool || item.raw_name == tool_snake)
    })
}

struct ParsedFlags {
    args: Map<String, Value>,
    blob_files: Vec<BridgeBlobFileArg>,
    save_blobs_dir: Option<String>,
    output_format: OutputFormat,
    show_help: bool,
    show_schema: bool,
}

struct ScannedCliTokens {
    read_stdin: bool,
    json_override: Option<String>,
    blob_files: Vec<BridgeBlobFileArg>,
    save_blobs_dir: Option<String>,
    output_format: OutputFormat,
    show_help: bool,
    show_schema: bool,
    raw_flag_tokens: Vec<(String, Option<String>)>,
}

#[allow(clippy::too_many_lines)]
fn scan_capability_tokens(
    item: &BridgeCapabilityItem,
    props: Option<&Map<String, Value>>,
    rest: &[String],
    global_format: Option<OutputFormat>,
    cwd: Option<&Path>,
) -> std::result::Result<ScannedCliTokens, (CliError, OutputFormat)> {
    let schema_has_output = props.is_some_and(|p| p.contains_key("output"));
    let mut out = ScannedCliTokens {
        read_stdin: false,
        json_override: None,
        blob_files: Vec::new(),
        save_blobs_dir: None,
        output_format: global_format.unwrap_or(OutputFormat::Text),
        show_help: false,
        show_schema: false,
        raw_flag_tokens: Vec::new(),
    };
    let mut after_double_dash = false;
    let mut idx = 0_usize;
    while idx < rest.len() {
        let token = &rest[idx];
        if !after_double_dash && token == "--" {
            after_double_dash = true;
            idx += 1;
            continue;
        }
        if !after_double_dash {
            if token == "-h" || token == "--help" {
                out.show_help = true;
                return Ok(out);
            }
            if token == "--schema" {
                out.show_schema = true;
                return Ok(out);
            }
            if token == "--stdin" {
                out.read_stdin = true;
                idx += 1;
                continue;
            }
            if token == "-o" || (!schema_has_output && token == "--output") {
                let Some(val) = rest.get(idx + 1) else {
                    return Err((
                        CliError::new(
                            "invalid_arguments",
                            "missing value for '--output' (expected 'text' or 'json')",
                        ),
                        out.output_format,
                    ));
                };
                match parse_output_format(val) {
                    Ok(fmt) => out.output_format = fmt,
                    Err(e) => return Err((e, out.output_format)),
                }
                idx += 2;
                continue;
            }
            if !schema_has_output && let Some(val) = token.strip_prefix("--output=") {
                match parse_output_format(val) {
                    Ok(fmt) => out.output_format = fmt,
                    Err(e) => return Err((e, out.output_format)),
                }
                idx += 1;
                continue;
            }
            if token == "--json" {
                let Some(val) = rest.get(idx + 1) else {
                    return Err((
                        CliError::new(
                            "invalid_arguments",
                            "missing JSON object or @file after '--json'",
                        ),
                        out.output_format,
                    ));
                };
                out.json_override = Some(val.clone());
                idx += 2;
                continue;
            }
            if let Some(val) = token.strip_prefix("--json=") {
                out.json_override = Some(val.to_owned());
                idx += 1;
                continue;
            }
            if token == "--blob-file" {
                let Some(val) = rest.get(idx + 1) else {
                    return Err((
                        CliError::new(
                            "invalid_arguments",
                            "missing 'field=path' after '--blob-file'",
                        ),
                        out.output_format,
                    ));
                };
                match parse_blob_file_arg(val, props, cwd) {
                    Ok(bf) => out.blob_files.push(bf),
                    Err(e) => return Err((e, out.output_format)),
                }
                idx += 2;
                continue;
            }
            if let Some(val) = token.strip_prefix("--blob-file=") {
                match parse_blob_file_arg(val, props, cwd) {
                    Ok(bf) => out.blob_files.push(bf),
                    Err(e) => return Err((e, out.output_format)),
                }
                idx += 1;
                continue;
            }
            if token == "--save-blobs" {
                let Some(val) = rest.get(idx + 1) else {
                    return Err((
                        CliError::new(
                            "invalid_arguments",
                            "missing directory path after '--save-blobs'",
                        ),
                        out.output_format,
                    ));
                };
                out.save_blobs_dir = Some(resolve_cli_workspace_path(val, cwd));
                idx += 2;
                continue;
            }
            if let Some(val) = token.strip_prefix("--save-blobs=") {
                out.save_blobs_dir = Some(resolve_cli_workspace_path(val, cwd));
                idx += 1;
                continue;
            }
        }
        match consume_property_flag(item, props, rest, idx) {
            Ok((flag_pair, consumed)) => {
                out.raw_flag_tokens.push(flag_pair);
                idx += consumed;
            }
            Err(e) => return Err((e, out.output_format)),
        }
    }
    Ok(out)
}

fn consume_property_flag(
    item: &BridgeCapabilityItem,
    props: Option<&Map<String, Value>>,
    rest: &[String],
    idx: usize,
) -> std::result::Result<((String, Option<String>), usize), CliError> {
    let token = &rest[idx];
    let Some(flag_body) = token.strip_prefix("--") else {
        return Err(CliError::new(
            "invalid_arguments",
            format!(
                "unexpected positional argument '{token}'. Pass named `--flag value` options or `--json '{{...}}'` (run `om-call {} --help`).",
                item.command
            ),
        ));
    };
    if let Some((k, v)) = flag_body.split_once('=') {
        return Ok(((k.to_owned(), Some(v.to_owned())), 1));
    }
    let prop_schema = resolve_property_schema(props, flag_body).map(|(_, s)| s);
    let is_negated_bool = prop_schema.is_none()
        && flag_body
            .strip_prefix("no-")
            .and_then(|stripped| resolve_property_schema(props, stripped))
            .is_some_and(|(_, s)| schema_is_boolean(s));
    let is_bool = prop_schema.is_some_and(schema_is_boolean) || is_negated_bool;
    if is_bool {
        let next_is_bool_literal = rest
            .get(idx + 1)
            .is_some_and(|n| matches!(n.as_str(), "true" | "false"));
        if next_is_bool_literal {
            Ok(((flag_body.to_owned(), Some(rest[idx + 1].clone())), 2))
        } else {
            Ok(((flag_body.to_owned(), None), 1))
        }
    } else {
        let val = rest.get(idx + 1).ok_or_else(|| {
            CliError::new(
                "invalid_arguments",
                format!(
                    "missing value for '--{flag_body}' (run `om-call {} --help`).",
                    item.command
                ),
            )
        })?;
        Ok(((flag_body.to_owned(), Some(val.clone())), 2))
    }
}

fn parse_capability_flags(
    item: &BridgeCapabilityItem,
    rest: &[String],
    global_format: Option<OutputFormat>,
    cwd: Option<&Path>,
    mut prebuffered_stdin: Option<String>,
    stdin: &mut dyn Read,
) -> std::result::Result<ParsedFlags, (CliError, OutputFormat)> {
    let props = item
        .params_schema
        .get("properties")
        .and_then(Value::as_object);
    let scanned = scan_capability_tokens(item, props, rest, global_format, cwd)?;
    let fmt = scanned.output_format;
    if scanned.show_help || scanned.show_schema {
        return Ok(ParsedFlags {
            args: Map::new(),
            blob_files: Vec::new(),
            save_blobs_dir: None,
            output_format: fmt,
            show_help: scanned.show_help,
            show_schema: scanned.show_schema,
        });
    }

    let mut args = Map::new();
    if scanned.read_stdin {
        let raw = if let Some(buf) = prebuffered_stdin.take() {
            buf
        } else {
            let mut raw = String::new();
            stdin
                .read_to_string(&mut raw)
                .map_err(|e| (CliError::new("io_error", format!("read stdin: {e}")), fmt))?;
            raw
        };
        merge_json_object(&mut args, raw.trim(), "--stdin").map_err(|e| (e, fmt))?;
    }
    if let Some(raw_json) = scanned.json_override {
        let loaded = if matches!(raw_json.as_str(), "-" | "@-") {
            if let Some(buf) = prebuffered_stdin.take() {
                buf
            } else {
                let mut raw = String::new();
                stdin
                    .read_to_string(&mut raw)
                    .map_err(|e| (CliError::new("io_error", format!("read stdin: {e}")), fmt))?;
                raw
            }
        } else {
            load_possible_at_file(&raw_json, cwd).map_err(|e| (e, fmt))?
        };
        merge_json_object(&mut args, loaded.trim(), "--json").map_err(|e| (e, fmt))?;
    }

    for (raw_flag, maybe_val) in scanned.raw_flag_tokens {
        apply_typed_flag(
            &mut args,
            props,
            &item.command,
            &raw_flag,
            maybe_val.as_deref(),
            cwd,
        )
        .map_err(|e| (e, fmt))?;
    }

    Ok(ParsedFlags {
        args,
        blob_files: scanned.blob_files,
        save_blobs_dir: scanned.save_blobs_dir,
        output_format: fmt,
        show_help: false,
        show_schema: false,
    })
}

fn load_possible_at_file(raw: &str, cwd: Option<&Path>) -> std::result::Result<String, CliError> {
    if let Some(escaped) = raw.strip_prefix("@@") {
        return Ok(format!("@{escaped}"));
    }
    let Some(file_arg) = raw.strip_prefix('@') else {
        return Ok(raw.to_owned());
    };
    let trimmed = file_arg.trim();
    if trimmed.is_empty() {
        return Err(CliError::new(
            "invalid_arguments",
            "empty file path after '@' (use '@@' for a literal '@')",
        ));
    }
    let resolved = resolve_local_read_path(trimmed, cwd);
    let meta = std::fs::metadata(&resolved)
        .map_err(|e| CliError::new("io_error", format!("cannot read '@{trimmed}': {e}")))?;
    if meta.len() > MAX_REQUEST_FRAME_BYTES as u64 {
        return Err(CliError::new(
            "limit_exceeded",
            format!(
                "'@{trimmed}' ({} bytes) exceeds maximum argument file size ({MAX_REQUEST_FRAME_BYTES} bytes)",
                meta.len()
            ),
        ));
    }
    std::fs::read_to_string(&resolved).map_err(|e| {
        CliError::new(
            "io_error",
            format!("cannot read '@{trimmed}' as UTF-8: {e}"),
        )
    })
}

fn resolve_local_read_path(raw: &str, cwd: Option<&Path>) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(base) = cwd {
        base.join(p)
    } else {
        p.to_path_buf()
    }
}

fn merge_json_object(
    target: &mut Map<String, Value>,
    raw: &str,
    source: &str,
) -> std::result::Result<(), CliError> {
    let val: Value = serde_json::from_str(raw).map_err(|e| {
        CliError::new(
            "invalid_arguments",
            format!("invalid JSON in {source}: {e}"),
        )
    })?;
    let Some(obj) = val.as_object() else {
        return Err(CliError::new(
            "invalid_arguments",
            format!("{source} must be a JSON object"),
        ));
    };
    for (k, v) in obj {
        target.insert(k.clone(), v.clone());
    }
    Ok(())
}

/// Parses `path[;mime=type][;name=filename]` into `(path, mime, name)`.
fn split_blob_path_and_meta(
    raw: &str,
) -> std::result::Result<(String, Option<String>, Option<String>), CliError> {
    let mut segments = raw.split(';');
    let path = segments.next().map_or("", str::trim);
    if path.is_empty() {
        return Err(CliError::new(
            "invalid_arguments",
            format!("invalid --blob-file '{raw}': path must be non-empty"),
        ));
    }
    let mut mime = None;
    let mut name = None;
    for seg in segments {
        let s = seg.trim();
        if s.is_empty() {
            continue;
        }
        let Some((k, v)) = s.split_once('=') else {
            return Err(CliError::new(
                "invalid_arguments",
                format!("invalid --blob-file modifier '{s}': expected 'mime=...' or 'name=...'"),
            ));
        };
        let key = k.trim();
        let val = v.trim();
        if val.is_empty() {
            return Err(CliError::new(
                "invalid_arguments",
                format!("empty value for --blob-file modifier '{key}'"),
            ));
        }
        match key {
            "mime" | "type" => mime = Some(val.to_owned()),
            "name" => name = Some(val.to_owned()),
            other => {
                return Err(CliError::new(
                    "invalid_arguments",
                    format!("unknown --blob-file modifier '{other}'; allowed: mime, name"),
                ));
            }
        }
    }
    Ok((path.to_owned(), mime, name))
}

fn parse_notify_blob_arg(
    raw: &str,
    cwd: Option<&Path>,
) -> std::result::Result<BridgeNotifyBlobArg, CliError> {
    let (path, mime, name) = split_blob_path_and_meta(raw)?;
    Ok(BridgeNotifyBlobArg {
        path: resolve_cli_workspace_path(&path, cwd),
        mime,
        name,
    })
}

fn parse_blob_file_arg(
    raw: &str,
    props: Option<&Map<String, Value>>,
    cwd: Option<&Path>,
) -> std::result::Result<BridgeBlobFileArg, CliError> {
    let Some((raw_field, rest_path)) = raw.split_once('=') else {
        return Err(CliError::new(
            "invalid_arguments",
            format!("invalid --blob-file '{raw}': expected 'field=path[;mime=type][;name=file]'"),
        ));
    };
    let clean_field = raw_field.trim();
    if clean_field.is_empty() {
        return Err(CliError::new(
            "invalid_arguments",
            format!("invalid --blob-file '{raw}': field must be non-empty"),
        ));
    }
    let (path, mime, name) = split_blob_path_and_meta(rest_path)?;
    let resolved_name = resolve_property_schema(props, clean_field)
        .map_or_else(|| clean_field.to_owned(), |(n, _)| n.to_owned());
    let as_array = resolve_property_schema(props, &resolved_name)
        .is_some_and(|(_, schema)| schema_allows_type(schema, "array"));
    Ok(BridgeBlobFileArg {
        field: resolved_name,
        path: resolve_cli_workspace_path(&path, cwd),
        as_array,
        mime,
        name,
    })
}

fn kebab_to_camel(flag: &str) -> String {
    let mut out = String::with_capacity(flag.len());
    let mut upper_next = false;
    for ch in flag.chars() {
        if ch == '-' || ch == '_' {
            upper_next = true;
        } else if upper_next {
            for uc in ch.to_uppercase() {
                out.push(uc);
            }
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn resolve_property_schema<'a>(
    props: Option<&'a Map<String, Value>>,
    flag: &str,
) -> Option<(&'a str, &'a Value)> {
    let map = props?;
    if let Some((k, v)) = map.get_key_value(flag) {
        return Some((k.as_str(), v));
    }
    let snake = flag.replace('-', "_");
    if let Some((k, v)) = map.get_key_value(&snake) {
        return Some((k.as_str(), v));
    }
    let camel = kebab_to_camel(flag);
    if let Some((k, v)) = map.get_key_value(&camel) {
        return Some((k.as_str(), v));
    }
    None
}

fn apply_typed_flag(
    args: &mut Map<String, Value>,
    props: Option<&Map<String, Value>>,
    command: &str,
    raw_flag: &str,
    maybe_val: Option<&str>,
    cwd: Option<&Path>,
) -> std::result::Result<(), CliError> {
    let Some((prop_name, schema)) = resolve_property_schema(props, raw_flag) else {
        if maybe_val.is_none()
            && let Some(stripped) = raw_flag.strip_prefix("no-")
            && let Some((prop_name, schema)) = resolve_property_schema(props, stripped)
            && schema_is_boolean(schema)
        {
            args.insert(prop_name.to_owned(), Value::Bool(false));
            return Ok(());
        }
        return Err(CliError::new(
            "invalid_arguments",
            format!(
                "unknown option '--{raw_flag}'. Run `om-call {command} --help` to see valid options."
            ),
        ));
    };

    if schema_is_boolean(schema) {
        let b = match maybe_val {
            None | Some("true") => true,
            Some("false") => false,
            Some(other) => {
                return Err(CliError::new(
                    "invalid_arguments",
                    format!(
                        "invalid boolean for '--{raw_flag}': '{other}' (expected true or false)"
                    ),
                ));
            }
        };
        args.insert(prop_name.to_owned(), Value::Bool(b));
        return Ok(());
    }

    let raw_val = maybe_val.ok_or_else(|| {
        CliError::new(
            "invalid_arguments",
            format!("missing value for '--{raw_flag}'"),
        )
    })?;

    if schema_allows_type(schema, "array") && !schema_allows_type(schema, "string") {
        let effective = load_possible_at_file(raw_val, cwd)?;
        let trimmed = effective.trim();
        let item_schema = schema_array_items(schema, 0);
        let mut new_items = if trimmed.starts_with('[') {
            let parsed: Value = serde_json::from_str(trimmed).map_err(|e| {
                CliError::new(
                    "invalid_arguments",
                    format!("invalid JSON array for '--{raw_flag}': {e}"),
                )
            })?;
            let Some(arr) = parsed.as_array() else {
                return Err(CliError::new(
                    "invalid_arguments",
                    format!("expected JSON array for '--{raw_flag}'"),
                ));
            };
            arr.clone()
        } else if let Some(nums) = try_parse_compact_numeric_array(trimmed, item_schema) {
            nums
        } else {
            vec![coerce_scalar_or_json(raw_flag, trimmed, item_schema, cwd)?]
        };
        match args.get_mut(prop_name) {
            Some(Value::Array(existing)) => existing.append(&mut new_items),
            _ => {
                args.insert(prop_name.to_owned(), Value::Array(new_items));
            }
        }
        return Ok(());
    }

    let coerced = coerce_scalar_or_json(raw_flag, raw_val, Some(schema), cwd)?;
    args.insert(prop_name.to_owned(), coerced);
    Ok(())
}

fn coerce_scalar_or_json(
    flag: &str,
    raw: &str,
    schema: Option<&Value>,
    cwd: Option<&Path>,
) -> std::result::Result<Value, CliError> {
    let Some(s) = schema else {
        return Ok(Value::String(raw.to_owned()));
    };
    if raw == "null" && schema_allows_type(s, "null") {
        return Ok(Value::Null);
    }
    if schema_allows_type(s, "integer") && !schema_allows_type(s, "string") {
        let n = raw.parse::<i64>().map_err(|_| {
            CliError::new(
                "invalid_arguments",
                format!("expected integer for '--{flag}', got '{raw}'"),
            )
        })?;
        return Ok(Value::Number(n.into()));
    }
    if schema_allows_type(s, "number") && !schema_allows_type(s, "string") {
        let f = raw.parse::<f64>().map_err(|_| {
            CliError::new(
                "invalid_arguments",
                format!("expected number for '--{flag}', got '{raw}'"),
            )
        })?;
        let Some(num) = serde_json::Number::from_f64(f) else {
            return Err(CliError::new(
                "invalid_arguments",
                format!("non-finite number for '--{flag}': '{raw}'"),
            ));
        };
        return Ok(Value::Number(num));
    }
    if schema_allows_type(s, "boolean") && !schema_allows_type(s, "string") {
        return match raw {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(CliError::new(
                "invalid_arguments",
                format!("expected boolean for '--{flag}', got '{raw}'"),
            )),
        };
    }
    let allows_obj = schema_allows_type(s, "object");
    let allows_arr = schema_allows_type(s, "array");
    let allows_str = schema_allows_type(s, "string");
    if (allows_obj || allows_arr) && !allows_str {
        let loaded = load_possible_at_file(raw, cwd)?;
        let trimmed = loaded.trim();
        if allows_obj
            && !trimmed.starts_with('{')
            && let Some(coord_obj) = try_parse_compact_coord_object(trimmed, s)
        {
            return Ok(coord_obj);
        }
        return serde_json::from_str(trimmed).map_err(|e| {
            CliError::new(
                "invalid_arguments",
                format!("invalid JSON for '--{flag}': {e}"),
            )
        });
    }
    if allows_obj || allows_arr {
        let trimmed = raw.trim();
        let looks_like_json_container =
            (allows_obj && trimmed.starts_with('{')) || (allows_arr && trimmed.starts_with('['));
        if looks_like_json_container
            && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
            && ((allows_obj && parsed.is_object()) || (allows_arr && parsed.is_array()))
        {
            return Ok(parsed);
        }
    }
    Ok(Value::String(raw.to_owned()))
}

fn try_parse_compact_numeric_array(raw: &str, item_schema: Option<&Value>) -> Option<Vec<Value>> {
    if !raw.contains(',') {
        return None;
    }
    let item = item_schema?;
    let wants_int = schema_allows_type(item, "integer") && !schema_allows_type(item, "number");
    let wants_num = schema_allows_type(item, "number") || wants_int;
    if !wants_num || schema_allows_type(item, "string") {
        return None;
    }
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() < 2 {
        return None;
    }
    let mut out = Vec::with_capacity(parts.len());
    for p in parts {
        if wants_int {
            out.push(Value::Number(p.parse::<i64>().ok()?.into()));
        } else if let Ok(i) = p.parse::<i64>() {
            out.push(Value::Number(i.into()));
        } else {
            let f = p.parse::<f64>().ok()?;
            out.push(Value::Number(serde_json::Number::from_f64(f)?));
        }
    }
    Some(out)
}

fn try_parse_compact_coord_object(raw: &str, schema: &Value) -> Option<Value> {
    let obj_schema = find_object_schema(schema, 0)?;
    let props = obj_schema.get("properties")?.as_object()?;
    let has_xyz = props.len() == 3
        && props.contains_key("x")
        && props.contains_key("y")
        && props.contains_key("z");
    let has_xy = props.len() == 2 && props.contains_key("x") && props.contains_key("y");
    if !has_xyz && !has_xy {
        return None;
    }
    let keys: &[&str] = if has_xyz {
        &["x", "y", "z"]
    } else {
        &["x", "y"]
    };
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != keys.len() {
        return None;
    }
    let mut map = Map::new();
    for (&k, &p) in keys.iter().zip(parts.iter()) {
        let field_schema = props.get(k)?;
        let wants_int = schema_allows_type(field_schema, "integer")
            && !schema_allows_type(field_schema, "number");
        let wants_num = schema_allows_type(field_schema, "number") || wants_int;
        if !wants_num {
            return None;
        }
        let val = if wants_int {
            Value::Number(p.parse::<i64>().ok()?.into())
        } else if let Ok(i) = p.parse::<i64>() {
            Value::Number(i.into())
        } else {
            let f = p.parse::<f64>().ok()?;
            Value::Number(serde_json::Number::from_f64(f)?)
        };
        map.insert(k.to_owned(), val);
    }
    Some(Value::Object(map))
}

fn find_object_schema(schema: &Value, depth: usize) -> Option<&Value> {
    if depth > MAX_SCHEMA_DEPTH {
        return None;
    }
    if schema
        .get("properties")
        .and_then(Value::as_object)
        .is_some()
    {
        return Some(schema);
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(branches) = schema.get(key).and_then(Value::as_array) {
            for branch in branches {
                if let Some(found) = find_object_schema(branch, depth + 1) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn schema_is_boolean(schema: &Value) -> bool {
    schema_allows_type(schema, "boolean") && !schema_allows_type(schema, "string")
}

fn schema_allows_type(schema: &Value, wanted: &str) -> bool {
    schema_allows_type_depth(schema, wanted, 0)
}

fn schema_allows_type_depth(schema: &Value, wanted: &str, depth: usize) -> bool {
    if depth > MAX_SCHEMA_DEPTH {
        return false;
    }
    match schema.get("type") {
        Some(Value::String(t)) if t == wanted => return true,
        Some(Value::Array(arr)) if arr.iter().any(|v| v.as_str() == Some(wanted)) => return true,
        _ => {}
    }
    if wanted == "object"
        && (schema.get("properties").is_some_and(Value::is_object)
            || schema
                .get("additionalProperties")
                .is_some_and(Value::is_object))
    {
        return true;
    }
    if wanted == "array" && (schema.get("items").is_some() || schema.get("prefixItems").is_some()) {
        return true;
    }
    if wanted == "string" && schema.get("const").is_some_and(Value::is_string) {
        return true;
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(branches) = schema.get(key).and_then(Value::as_array)
            && branches
                .iter()
                .any(|b| schema_allows_type_depth(b, wanted, depth + 1))
        {
            return true;
        }
    }
    false
}

fn schema_array_items(schema: &Value, depth: usize) -> Option<&Value> {
    if depth > MAX_SCHEMA_DEPTH {
        return None;
    }
    if let Some(items) = schema.get("items") {
        return Some(items);
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(branches) = schema.get(key).and_then(Value::as_array) {
            for branch in branches {
                if let Some(items) = schema_array_items(branch, depth + 1) {
                    return Some(items);
                }
            }
        }
    }
    None
}

fn format_enum_scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn schema_enum_values(schema: &Value, depth: usize) -> Vec<String> {
    if depth > MAX_SCHEMA_DEPTH {
        return Vec::new();
    }
    if let Some(const_val) = schema.get("const").and_then(format_enum_scalar) {
        return vec![const_val];
    }
    if let Some(enums) = schema.get("enum").and_then(Value::as_array) {
        return enums.iter().filter_map(format_enum_scalar).collect();
    }
    let mut out = Vec::new();
    for key in ["anyOf", "oneOf"] {
        if let Some(branches) = schema.get(key).and_then(Value::as_array) {
            for branch in branches {
                for val in schema_enum_values(branch, depth + 1) {
                    if !out.contains(&val) {
                        out.push(val);
                    }
                }
            }
        }
    }
    out
}

fn describe_schema_type(schema: &Value) -> String {
    describe_schema_type_depth(schema, 0)
}

fn describe_schema_type_depth(schema: &Value, depth: usize) -> String {
    if depth > MAX_SCHEMA_DEPTH {
        return "json".to_owned();
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(branches) = schema.get(key).and_then(Value::as_array) {
            let mut names = Vec::new();
            for b in branches {
                if b.get("type").and_then(Value::as_str) == Some("null") {
                    continue;
                }
                let ty = describe_schema_type_depth(b, depth + 1);
                if !names.contains(&ty) {
                    names.push(ty);
                }
            }
            if !names.is_empty() {
                return names.join("|");
            }
        }
    }
    if let Some(obj_schema) = find_object_schema(schema, depth)
        && let Some(props) = obj_schema.get("properties").and_then(Value::as_object)
        && !props.is_empty()
        && props.len() <= 4
    {
        let mut keys: Vec<&str> = props.keys().map(String::as_str).collect();
        keys.sort_unstable();
        return format!("{{{}}}", keys.join(","));
    }
    match schema.get("type") {
        Some(Value::String(t)) if t == "array" => schema.get("items").map_or_else(
            || "array".to_owned(),
            |i| format!("{}[]", describe_schema_type_depth(i, depth + 1)),
        ),
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(arr)) => {
            let names: Vec<&str> = arr
                .iter()
                .filter_map(Value::as_str)
                .filter(|t| *t != "null")
                .collect();
            if names.is_empty() {
                "json".to_owned()
            } else {
                names.join("|")
            }
        }
        _ => "json".to_owned(),
    }
}

fn render_capability_help(item: &BridgeCapabilityItem) -> String {
    let mut out = format!("Usage: om-call [-o json|text] {} [OPTIONS]\n", item.command);
    let desc = item.description.trim();
    if !desc.is_empty() {
        let _ = writeln!(out, "\n{desc}");
    }
    let required: std::collections::HashSet<&str> = item
        .params_schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    out.push_str("\nOptions:\n");
    if let Some(props) = item
        .params_schema
        .get("properties")
        .and_then(Value::as_object)
    {
        let mut keys: Vec<&String> = props.keys().collect();
        keys.sort();
        for key in keys {
            let prop = &props[key];
            let flag = format!("--{}", key.replace('_', "-"));
            let ty = describe_schema_type(prop);
            let req_tag = if required.contains(key.as_str()) {
                " (required)"
            } else {
                ""
            };
            let mut detail = prop
                .get("description")
                .and_then(Value::as_str)
                .map_or("", str::trim)
                .to_owned();
            let enums = schema_enum_values(prop, 0);
            if !enums.is_empty() {
                if !detail.is_empty() {
                    detail.push(' ');
                }
                let _ = write!(detail, "[values: {}]", enums.join(" | "));
            }
            let _ = writeln!(out, "  {flag} <{ty}>{req_tag}  {detail}");
        }
    }
    out.push_str(
        "  --schema                                        Print full raw JSON parameter schema\n  --json <object|@file.json>                      Pass JSON object arguments (or read from @file)\n  --stdin                                         Read JSON object arguments from stdin\n  --blob-file <field=path[;mime=...][;name=...]>  Upload workspace file as blob into <field>\n  --save-blobs <dir>                              Save returned media/file blobs into workspace <dir>\n  -o, --output <text|json>                        Output format (`json` returns `{ok,data,text,blobs}`)\n",
    );
    out
}

/// Resolves relative `--blob-file` / `--save-blobs` arguments against the caller's shell working
/// directory so `cd subdir && om-call ... --blob-file f=./plan.json` works naturally while leaving
/// boundary enforcement strictly to `WorkspaceDirs` confinement on the bridge.
fn resolve_cli_workspace_path(raw: &str, cwd: Option<&Path>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return raw.to_owned();
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return trimmed.to_owned();
    }
    let Some(base) = cwd else {
        return trimmed.to_owned();
    };
    let joined = base.join(path);
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(comp);
                }
            }
            other => normalized.push(other),
        }
    }
    normalized.to_string_lossy().into_owned()
}

fn first_sentence(raw: &str, max_chars: usize) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped = compact
        .split_once(". ")
        .map_or(compact.as_str(), |(first, _)| first);
    if clipped.chars().count() <= max_chars {
        clipped.to_owned()
    } else {
        let mut out: String = clipped.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

fn render_parts_text(parts: &[Part]) -> String {
    let mut lines = Vec::new();
    for part in parts {
        match part {
            Part::Text { text } => {
                if !text.is_empty() {
                    lines.push(text.clone());
                }
            }
            Part::Data { payload, .. } => {
                if let Ok(rendered) = serde_json::to_string_pretty(payload) {
                    lines.push(rendered);
                }
            }
            Part::Blob { id, mime, name } => {
                let mut header = format!("[attachment blob_id={id} mime={mime}");
                if let Some(n) = name.as_deref().filter(|s| !s.trim().is_empty()) {
                    let _ = write!(header, " name={n}");
                }
                header.push(']');
                lines.push(header);
            }
        }
    }
    lines.join("\n")
}

fn write_success_output(
    capability_name: &str,
    outcome: &BridgeInvokeResponse,
    format: OutputFormat,
    stdout: &mut dyn Write,
) {
    let saved_map: HashMap<&str, &str> = outcome
        .saved_blobs
        .iter()
        .map(|b| (b.blob_id.as_str(), b.saved_path.as_str()))
        .collect();

    if format == OutputFormat::Json {
        let mut data_items: Vec<&Value> = Vec::new();
        let mut text_items: Vec<&str> = Vec::new();
        let mut blob_items: Vec<Value> = Vec::new();
        for part in &outcome.parts {
            match part {
                Part::Data { payload, .. } => data_items.push(payload),
                Part::Text { text } if !text.is_empty() => text_items.push(text.as_str()),
                Part::Blob { id, mime, name } => {
                    let id_str = id.to_string();
                    let mut obj = Map::new();
                    obj.insert("blob_id".to_owned(), Value::String(id_str.clone()));
                    obj.insert("mime".to_owned(), Value::String(mime.clone()));
                    if let Some(n) = name.as_deref().filter(|s| !s.trim().is_empty()) {
                        obj.insert("name".to_owned(), Value::String(n.to_owned()));
                    }
                    if let Some(saved_path) = saved_map.get(id_str.as_str()) {
                        obj.insert(
                            "saved_path".to_owned(),
                            Value::String((*saved_path).to_owned()),
                        );
                    }
                    blob_items.push(Value::Object(obj));
                }
                Part::Text { .. } => {}
            }
        }
        let data_val = match data_items.len() {
            0 => text_items
                .first()
                .filter(|_| text_items.len() == 1)
                .map(|raw| raw.trim())
                .filter(|s| s.starts_with('{') || s.starts_with('['))
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .filter(|v| v.is_object() || v.is_array())
                .unwrap_or(Value::Null),
            1 => data_items[0].clone(),
            _ => Value::Array(data_items.into_iter().cloned().collect()),
        };
        let envelope = json!({
            "ok": true,
            "capability": capability_name,
            "data": data_val,
            "text": text_items.join("\n"),
            "blobs": blob_items,
        });
        if let Ok(rendered) = serde_json::to_string_pretty(&envelope) {
            let _ = writeln!(stdout, "{rendered}");
        }
        return;
    }

    for part in &outcome.parts {
        match part {
            Part::Text { text } => {
                if !text.is_empty() {
                    let _ = writeln!(stdout, "{text}");
                }
            }
            Part::Data { payload, .. } => {
                if let Ok(rendered) = serde_json::to_string_pretty(payload) {
                    let _ = writeln!(stdout, "{rendered}");
                }
            }
            Part::Blob { id, mime, name } => {
                let id_str = id.to_string();
                let mut line = format!("[attachment blob_id={id_str} mime={mime}");
                if let Some(n) = name.as_deref().filter(|s| !s.trim().is_empty()) {
                    let _ = write!(line, " name={n}");
                }
                if let Some(saved_path) = saved_map.get(id_str.as_str()) {
                    let _ = write!(line, " path={saved_path}");
                }
                line.push(']');
                let _ = writeln!(stdout, "{line}");
            }
        }
    }
}

enum BridgeStream {
    #[cfg(unix)]
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Read for BridgeStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            #[cfg(unix)]
            Self::Unix(s) => s.read(buf),
            Self::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for BridgeStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            #[cfg(unix)]
            Self::Unix(s) => s.write(buf),
            Self::Tcp(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            #[cfg(unix)]
            Self::Unix(s) => s.flush(),
            Self::Tcp(s) => s.flush(),
        }
    }
}

struct BridgeClient {
    stream: BridgeStream,
}

impl BridgeClient {
    fn connect(endpoint: &OmCallEndpoint) -> std::result::Result<Self, CliError> {
        match endpoint {
            #[cfg(unix)]
            OmCallEndpoint::UnixSocket(path) => {
                let stream = UnixStream::connect(path).map_err(|e| {
                    CliError::new(
                        "transport",
                        format!("connect to om-call bridge socket '{}': {e}", path.display()),
                    )
                })?;
                let _ = stream.set_read_timeout(Some(READ_WRITE_TIMEOUT));
                let _ = stream.set_write_timeout(Some(READ_WRITE_TIMEOUT));
                Ok(Self {
                    stream: BridgeStream::Unix(stream),
                })
            }
            OmCallEndpoint::Tcp { addr, token } => {
                let clean = addr
                    .trim()
                    .trim_start_matches("http://")
                    .trim_end_matches('/');
                let sock_addr: SocketAddr = clean.parse().map_err(|e| {
                    CliError::new(
                        "environment",
                        format!("invalid OMACHINE_CALL_URL '{addr}': {e}"),
                    )
                })?;
                let mut stream =
                    TcpStream::connect_timeout(&sock_addr, CONNECT_TIMEOUT).map_err(|e| {
                        CliError::new(
                            "transport",
                            format!("connect to om-call bridge {sock_addr}: {e}"),
                        )
                    })?;
                let _ = stream.set_read_timeout(Some(READ_WRITE_TIMEOUT));
                let _ = stream.set_write_timeout(Some(READ_WRITE_TIMEOUT));
                // Auth-first fixed 64-byte token prefix prior to any framed message.
                stream.write_all(token.as_bytes()).map_err(|e| {
                    CliError::new("transport", format!("write auth handshake: {e}"))
                })?;
                stream.flush().map_err(|e| {
                    CliError::new("transport", format!("flush auth handshake: {e}"))
                })?;
                Ok(Self {
                    stream: BridgeStream::Tcp(stream),
                })
            }
        }
    }

    fn roundtrip(&mut self, req: &BridgeRequest) -> std::result::Result<BridgeResponse, CliError> {
        let payload = serde_json::to_vec(req)
            .map_err(|e| CliError::new("internal", format!("serialize request: {e}")))?;
        if payload.len() > MAX_REQUEST_FRAME_BYTES {
            return Err(CliError::new(
                "limit_exceeded",
                format!(
                    "request payload ({} bytes) exceeds maximum ({MAX_REQUEST_FRAME_BYTES} bytes)",
                    payload.len()
                ),
            ));
        }
        write_frame_sync(&mut self.stream, &payload)
            .map_err(|e| CliError::new("transport", format!("send bridge request: {e}")))?;
        let raw = read_frame_sync(&mut self.stream, MAX_RESPONSE_FRAME_BYTES)
            .map_err(|e| CliError::new("transport", format!("read bridge response: {e}")))?;
        serde_json::from_slice::<BridgeResponse>(&raw)
            .map_err(|e| CliError::new("transport", format!("decode bridge response JSON: {e}")))
    }

    fn list(&mut self, refresh: bool) -> std::result::Result<BridgeListResponse, CliError> {
        match self.roundtrip(&BridgeRequest::List { refresh })? {
            BridgeResponse::List(resp) => Ok(resp),
            BridgeResponse::Error(err) => Err(CliError::new(err.code, err.message)),
            other => Err(CliError::new(
                "transport",
                format!("unexpected response to list: {other:?}"),
            )),
        }
    }

    fn invoke(
        &mut self,
        req: BridgeInvokeRequest,
    ) -> std::result::Result<BridgeInvokeResponse, CliError> {
        match self.roundtrip(&BridgeRequest::Invoke(req))? {
            BridgeResponse::Invoke(resp) => Ok(resp),
            BridgeResponse::Error(err) => Err(CliError::new(err.code, err.message)),
            other => Err(CliError::new(
                "transport",
                format!("unexpected response to invoke: {other:?}"),
            )),
        }
    }

    fn notify(
        &mut self,
        req: BridgeNotifyRequest,
    ) -> std::result::Result<crate::call_bridge::BridgeNotifyResponse, CliError> {
        match self.roundtrip(&BridgeRequest::Notify(req))? {
            BridgeResponse::Notify(resp) => Ok(resp),
            BridgeResponse::Error(err) => Err(CliError::new(err.code, err.message)),
            other => Err(CliError::new(
                "transport",
                format!("unexpected response to notify: {other:?}"),
            )),
        }
    }
}
