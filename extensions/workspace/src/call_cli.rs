// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Synchronous zero-Tokio multicall CLI (`om-call`) invoked from inside Bot `exec` processes.
//!
//! Dispatched directly from `oms-ext-workspace`'s `main()` when `argv[0]` basename is `om-call`
//! (`om-call.exe`), keeping cold-start latency under a few milliseconds with zero async runtime
//! initialization and zero `std::env` access outside [`crate::env`].

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use proto::Value;
use proto::capability::{KERNEL_GROUP_NAME, format_capability_error};
use proto::event::{Part, Priority};
use serde_json::Map;

use crate::call_bridge::{
    BridgeBlobFileArg, BridgeCapabilityItem, BridgeErrorBody, BridgeInvokeRequest,
    BridgeInvokeResponse, BridgeListResponse, BridgeNotifyRequest,
};
use crate::env::{load_om_call_env, om_call_cli_args, om_call_current_dir};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const READ_WRITE_TIMEOUT: Duration = Duration::from_secs(300);

/// Entrypoint invoked by `oms-ext-workspace` when `argv[0]` basename is `om-call`.
#[must_use]
pub fn run_from_env_and_args() -> ExitCode {
    let args = om_call_cli_args();
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    let mut stdin = std::io::stdin().lock();
    run_with_io(&args, None, &mut stdin, &mut stdout, &mut stderr)
}

/// Testable core CLI runner accepting explicit `(url, token)` override and custom I/O streams.
#[must_use]
pub fn run_with_io(
    args: &[String],
    env_override: Option<(&str, &str)>,
    stdin: &mut dyn std::io::Read,
    stdout: &mut dyn std::io::Write,
    stderr: &mut dyn std::io::Write,
) -> ExitCode {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        let _ = writeln!(stdout, "{}", top_level_usage());
        return ExitCode::SUCCESS;
    }

    let (url, token) = match env_override {
        Some((u, t)) => (u.to_owned(), t.to_owned()),
        None => match load_om_call_env() {
            Ok((u, t)) => (u, t.as_str().to_owned()),
            Err(msg) => {
                let _ = writeln!(stderr, "{}", format_capability_error("environment", &msg));
                return ExitCode::FAILURE;
            }
        },
    };

    let cwd = if env_override.is_none() {
        om_call_current_dir()
    } else {
        None
    };
    let client = LoopbackClient { url, token };
    let res = match args[0].as_str() {
        "list" => run_list(&client, &args[1..], stdout),
        "notify" => run_notify(&client, &args[1..], cwd.as_deref(), stdout),
        _ => run_invoke(&client, args, cwd.as_deref(), stdin, stdout),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err_msg) => {
            let _ = writeln!(stderr, "{err_msg}");
            ExitCode::FAILURE
        }
    }
}

fn top_level_usage() -> &'static str {
    "Usage:\n  om-call list [--json]\n  om-call <group> <tool> --help | --schema\n  om-call <group> <tool> [--flag value ...] [--json '{...}'] [--stdin]\n                         [--blob-file field=path ...] [--save-blobs dir] [--data-only]\n  om-call notify <text> [--priority low|normal|high|urgent] [--blob-file path ...]\n\nNotes:\n  - Run `om-call list` to discover all mounted commands for this Bot.\n  - Run `om-call <group> <tool> --help` for flags, or `--schema` for the full JSON parameter schema.\n  - Built-in commands (such as `talk`, `read_blob`, `query_bots`) use bare names: `om-call talk --help`."
}

fn run_list(
    client: &LoopbackClient,
    rest: &[String],
    stdout: &mut dyn std::io::Write,
) -> std::result::Result<(), String> {
    let mut json_mode = false;
    for arg in rest {
        match arg.as_str() {
            "--json" => json_mode = true,
            "-h" | "--help" => {
                let _ = writeln!(stdout, "Usage: om-call list [--json]");
                return Ok(());
            }
            other => {
                return Err(format_capability_error(
                    "invalid_arguments",
                    &format!("unknown option '{other}' for 'om-call list'"),
                ));
            }
        }
    }

    let list: BridgeListResponse = client.get_json("/v1/list")?;
    if json_mode {
        let rendered = serde_json::to_string_pretty(&list.capabilities)
            .map_err(|e| format_capability_error("internal", &e.to_string()))?;
        let _ = writeln!(stdout, "{rendered}");
        return Ok(());
    }

    if list.capabilities.is_empty() {
        let _ = writeln!(stdout, "(no capabilities mounted)");
        return Ok(());
    }
    let width = list
        .capabilities
        .iter()
        .map(|c| c.command.len())
        .max()
        .unwrap_or(12)
        .min(36);
    for item in &list.capabilities {
        let summary = first_sentence(&item.description, 110);
        let _ = writeln!(stdout, "{:<width$}  {summary}", item.command);
    }
    Ok(())
}

fn run_notify(
    client: &LoopbackClient,
    rest: &[String],
    cwd: Option<&Path>,
    stdout: &mut dyn std::io::Write,
) -> std::result::Result<(), String> {
    if rest.is_empty() || matches!(rest[0].as_str(), "-h" | "--help") {
        let _ = writeln!(
            stdout,
            "Usage: om-call notify <text> [--priority low|normal|high|urgent] [--blob-file path ...]\n\nSends an alert directly to this Bot's inbox without terminating your running script."
        );
        return Ok(());
    }

    let mut text_parts: Vec<String> = Vec::new();
    let mut priority: Option<Priority> = None;
    let mut blob_files: Vec<String> = Vec::new();
    let mut idx = 0_usize;
    while idx < rest.len() {
        let arg = &rest[idx];
        if arg == "--priority" {
            idx += 1;
            let val = rest.get(idx).ok_or_else(|| {
                format_capability_error("invalid_arguments", "missing value for '--priority'")
            })?;
            priority = Some(parse_priority(val)?);
        } else if let Some(val) = arg.strip_prefix("--priority=") {
            priority = Some(parse_priority(val)?);
        } else if arg == "--blob-file" {
            idx += 1;
            let val = rest.get(idx).ok_or_else(|| {
                format_capability_error("invalid_arguments", "missing path for '--blob-file'")
            })?;
            blob_files.push(val.clone());
        } else if let Some(val) = arg.strip_prefix("--blob-file=") {
            blob_files.push(val.to_owned());
        } else if arg == "-h" || arg == "--help" {
            let _ = writeln!(
                stdout,
                "Usage: om-call notify <text> [--priority low|normal|high|urgent] [--blob-file path ...]"
            );
            return Ok(());
        } else if arg.starts_with("--") {
            return Err(format_capability_error(
                "invalid_arguments",
                &format!("unknown option '{arg}' for 'om-call notify'"),
            ));
        } else {
            text_parts.push(arg.clone());
        }
        idx += 1;
    }

    let resolved_blob_files = blob_files
        .into_iter()
        .map(|p| resolve_cli_workspace_path(&p, cwd))
        .collect();
    let req = BridgeNotifyRequest {
        text: text_parts.join(" "),
        priority,
        blob_files: resolved_blob_files,
    };
    let _: serde_json::Value = client.post_json("/v1/notify", &req)?;
    Ok(())
}

fn parse_priority(raw: &str) -> std::result::Result<Priority, String> {
    serde_json::from_value(Value::String(raw.trim().to_ascii_lowercase())).map_err(|_| {
        format_capability_error(
            "invalid_arguments",
            &format!("invalid priority '{raw}'; allowed: low, normal, high, urgent"),
        )
    })
}

fn run_invoke(
    client: &LoopbackClient,
    args: &[String],
    cwd: Option<&Path>,
    stdin: &mut dyn std::io::Read,
    stdout: &mut dyn std::io::Write,
) -> std::result::Result<(), String> {
    let list: BridgeListResponse = client.get_json("/v1/list")?;
    let (item, rest) = resolve_target(&list.capabilities, args)?;

    if rest.iter().any(|a| a == "--help" || a == "-h") {
        let _ = write!(stdout, "{}", render_capability_help(item));
        return Ok(());
    }
    if rest.iter().any(|a| a == "--schema") {
        let rendered = serde_json::to_string_pretty(&item.params_schema)
            .map_err(|e| format_capability_error("internal", &e.to_string()))?;
        let _ = writeln!(stdout, "{rendered}");
        return Ok(());
    }

    let mut parsed = parse_capability_flags(item, rest, stdin)?;
    for bf in &mut parsed.blob_files {
        bf.path = resolve_cli_workspace_path(&bf.path, cwd);
    }
    if let Some(dir) = parsed.save_blobs_dir.as_mut() {
        *dir = resolve_cli_workspace_path(dir, cwd);
    }
    let req = BridgeInvokeRequest {
        capability: item.name.clone(),
        args: Value::Object(parsed.args),
        blob_files: parsed.blob_files,
        save_blobs_dir: parsed.save_blobs_dir,
    };
    let outcome: BridgeInvokeResponse = client.post_json("/v1/invoke", &req)?;
    if outcome.is_error {
        let err_text = render_parts_text(&outcome.parts);
        return Err(if err_text.is_empty() {
            format_capability_error("capability_error", "capability returned an error")
        } else {
            err_text
        });
    }

    write_success_output(&outcome, parsed.data_only, stdout);
    Ok(())
}

fn resolve_target<'a>(
    items: &'a [BridgeCapabilityItem],
    args: &'a [String],
) -> std::result::Result<(&'a BridgeCapabilityItem, &'a [String]), String> {
    let first = &args[0];

    // 1. Exact encoded wire name or bare command (`talk`, `ext_embodied_b_minecraft__query`).
    if let Some(found) = items
        .iter()
        .find(|item| item.name == *first || item.command == *first)
    {
        return Ok((found, &args[1..]));
    }

    // 2. Dot form (`minecraft.query`, `ext_embodied_b_minecraft.query`, `kernel.talk`).
    if let Some((prefix, tool)) = first.split_once('.')
        && let Some(found) = find_by_group_and_tool(items, prefix, tool)
    {
        return Ok((found, &args[1..]));
    }

    // 3. Space form (`minecraft query`, `ext_embodied_b_minecraft query`, `kernel talk`).
    if args.len() >= 2
        && !args[1].starts_with('-')
        && let Some(found) = find_by_group_and_tool(items, first, &args[1])
    {
        return Ok((found, &args[2..]));
    }

    // Check if the first token is a valid group/alias and the user asked for `--help` or missed tool.
    let group_matches: Vec<&str> = items
        .iter()
        .filter(|item| matches_group_prefix(item, first))
        .map(|item| item.command.as_str())
        .collect();
    if !group_matches.is_empty() {
        return Err(format_capability_error(
            "capability_not_found",
            &format!(
                "incomplete or unknown command under '{first}'. Available commands: {}",
                group_matches.join(", ")
            ),
        ));
    }

    let requested = if args.len() >= 2 && !args[1].starts_with('-') {
        format!("{first} {}", args[1])
    } else {
        first.clone()
    };
    Err(format_capability_error(
        "capability_not_found",
        &format!("unknown command '{requested}'. Run `om-call list` to see available commands."),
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
    items
        .iter()
        .find(|item| matches_group_prefix(item, prefix) && item.raw_name == tool)
}

struct ParsedFlags {
    args: Map<String, Value>,
    blob_files: Vec<BridgeBlobFileArg>,
    save_blobs_dir: Option<String>,
    data_only: bool,
}

struct ScannedCliTokens {
    read_stdin: bool,
    json_override: Option<String>,
    blob_files: Vec<BridgeBlobFileArg>,
    save_blobs_dir: Option<String>,
    data_only: bool,
    raw_flag_tokens: Vec<(String, Option<String>)>,
}

fn scan_capability_tokens(
    item: &BridgeCapabilityItem,
    props: Option<&Map<String, Value>>,
    rest: &[String],
) -> std::result::Result<ScannedCliTokens, String> {
    let mut out = ScannedCliTokens {
        read_stdin: false,
        json_override: None,
        blob_files: Vec::new(),
        save_blobs_dir: None,
        data_only: false,
        raw_flag_tokens: Vec::new(),
    };
    let mut idx = 0_usize;
    while idx < rest.len() {
        let token = &rest[idx];
        if token == "--stdin" {
            out.read_stdin = true;
            idx += 1;
        } else if token == "--data-only" {
            out.data_only = true;
            idx += 1;
        } else if token == "--json" {
            idx += 1;
            let val = rest.get(idx).ok_or_else(|| {
                format_capability_error("invalid_arguments", "missing JSON object after '--json'")
            })?;
            out.json_override = Some(val.clone());
            idx += 1;
        } else if let Some(val) = token.strip_prefix("--json=") {
            out.json_override = Some(val.to_owned());
            idx += 1;
        } else if token == "--blob-file" {
            idx += 1;
            let val = rest.get(idx).ok_or_else(|| {
                format_capability_error(
                    "invalid_arguments",
                    "missing 'field=path' after '--blob-file'",
                )
            })?;
            out.blob_files.push(parse_blob_file_arg(val, props)?);
            idx += 1;
        } else if let Some(val) = token.strip_prefix("--blob-file=") {
            out.blob_files.push(parse_blob_file_arg(val, props)?);
            idx += 1;
        } else if token == "--save-blobs" {
            idx += 1;
            let val = rest.get(idx).ok_or_else(|| {
                format_capability_error(
                    "invalid_arguments",
                    "missing directory path after '--save-blobs'",
                )
            })?;
            out.save_blobs_dir = Some(val.clone());
            idx += 1;
        } else if let Some(val) = token.strip_prefix("--save-blobs=") {
            out.save_blobs_dir = Some(val.to_owned());
            idx += 1;
        } else {
            let (flag_pair, consumed) = consume_property_flag(item, props, rest, idx)?;
            out.raw_flag_tokens.push(flag_pair);
            idx += consumed;
        }
    }
    Ok(out)
}

fn consume_property_flag(
    item: &BridgeCapabilityItem,
    props: Option<&Map<String, Value>>,
    rest: &[String],
    idx: usize,
) -> std::result::Result<((String, Option<String>), usize), String> {
    let token = &rest[idx];
    let Some(flag_body) = token.strip_prefix("--") else {
        return Err(format_capability_error(
            "invalid_arguments",
            &format!(
                "unexpected positional argument '{token}'. Pass named `--flag value` options or `--json '{{...}}'` (run `om-call {} --help`).",
                item.command
            ),
        ));
    };
    if let Some((k, v)) = flag_body.split_once('=') {
        return Ok(((k.to_owned(), Some(v.to_owned())), 1));
    }
    let prop_schema = resolve_property_schema(props, flag_body).map(|(_, s)| s);
    let is_bool = prop_schema.is_some_and(schema_is_boolean) || flag_body.starts_with("no-");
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
            format_capability_error(
                "invalid_arguments",
                &format!(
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
    stdin: &mut dyn std::io::Read,
) -> std::result::Result<ParsedFlags, String> {
    let props = item
        .params_schema
        .get("properties")
        .and_then(Value::as_object);
    let scanned = scan_capability_tokens(item, props, rest)?;
    let mut args = Map::new();

    if scanned.read_stdin {
        let mut raw = String::new();
        stdin
            .read_to_string(&mut raw)
            .map_err(|e| format_capability_error("io_error", &format!("read stdin: {e}")))?;
        merge_json_object(&mut args, raw.trim(), "--stdin")?;
    }
    if let Some(raw_json) = scanned.json_override {
        merge_json_object(&mut args, raw_json.trim(), "--json")?;
    }

    for (raw_flag, maybe_val) in scanned.raw_flag_tokens {
        apply_typed_flag(
            &mut args,
            props,
            &item.command,
            &raw_flag,
            maybe_val.as_deref(),
        )?;
    }

    Ok(ParsedFlags {
        args,
        blob_files: scanned.blob_files,
        save_blobs_dir: scanned.save_blobs_dir,
        data_only: scanned.data_only,
    })
}

fn merge_json_object(
    target: &mut Map<String, Value>,
    raw: &str,
    source: &str,
) -> std::result::Result<(), String> {
    let val: Value = serde_json::from_str(raw).map_err(|e| {
        format_capability_error(
            "invalid_arguments",
            &format!("invalid JSON in {source}: {e}"),
        )
    })?;
    let Some(obj) = val.as_object() else {
        return Err(format_capability_error(
            "invalid_arguments",
            &format!("{source} must be a JSON object"),
        ));
    };
    for (k, v) in obj {
        target.insert(k.clone(), v.clone());
    }
    Ok(())
}

fn parse_blob_file_arg(
    raw: &str,
    props: Option<&Map<String, Value>>,
) -> std::result::Result<BridgeBlobFileArg, String> {
    let Some((raw_field, path)) = raw.split_once('=') else {
        return Err(format_capability_error(
            "invalid_arguments",
            &format!("invalid --blob-file '{raw}': expected 'field=path'"),
        ));
    };
    let clean_field = raw_field.trim();
    let clean_path = path.trim();
    if clean_field.is_empty() || clean_path.is_empty() {
        return Err(format_capability_error(
            "invalid_arguments",
            &format!("invalid --blob-file '{raw}': both field and path must be non-empty"),
        ));
    }
    let resolved_name = resolve_property_schema(props, clean_field)
        .map_or_else(|| clean_field.to_owned(), |(name, _)| name.to_owned());
    let as_array = resolve_property_schema(props, &resolved_name)
        .is_some_and(|(_, schema)| schema_allows_type(schema, "array"));
    Ok(BridgeBlobFileArg {
        field: resolved_name,
        path: clean_path.to_owned(),
        as_array,
        mime: None,
        name: None,
    })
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
    None
}

fn apply_typed_flag(
    args: &mut Map<String, Value>,
    props: Option<&Map<String, Value>>,
    command: &str,
    raw_flag: &str,
    maybe_val: Option<&str>,
) -> std::result::Result<(), String> {
    // Support `--no-<bool-flag>` negation cleanly.
    if maybe_val.is_none()
        && let Some(stripped) = raw_flag.strip_prefix("no-")
        && let Some((prop_name, schema)) = resolve_property_schema(props, stripped)
        && schema_is_boolean(schema)
    {
        args.insert(prop_name.to_owned(), Value::Bool(false));
        return Ok(());
    }

    let Some((prop_name, schema)) = resolve_property_schema(props, raw_flag) else {
        return Err(format_capability_error(
            "invalid_arguments",
            &format!(
                "unknown option '--{raw_flag}'. Run `om-call {command} --help` to see valid options."
            ),
        ));
    };

    if schema_is_boolean(schema) {
        let b = match maybe_val {
            None | Some("true") => true,
            Some("false") => false,
            Some(other) => {
                return Err(format_capability_error(
                    "invalid_arguments",
                    &format!(
                        "invalid boolean for '--{raw_flag}': '{other}' (expected true or false)"
                    ),
                ));
            }
        };
        args.insert(prop_name.to_owned(), Value::Bool(b));
        return Ok(());
    }

    let raw_val = maybe_val.ok_or_else(|| {
        format_capability_error(
            "invalid_arguments",
            &format!("missing value for '--{raw_flag}'"),
        )
    })?;

    if schema_allows_type(schema, "array") && !schema_allows_type(schema, "string") {
        let item_schema = schema.get("items");
        let mut new_items = if raw_val.trim_start().starts_with('[') {
            let parsed: Value = serde_json::from_str(raw_val).map_err(|e| {
                format_capability_error(
                    "invalid_arguments",
                    &format!("invalid JSON array for '--{raw_flag}': {e}"),
                )
            })?;
            let Some(arr) = parsed.as_array() else {
                return Err(format_capability_error(
                    "invalid_arguments",
                    &format!("expected JSON array for '--{raw_flag}'"),
                ));
            };
            arr.clone()
        } else {
            vec![coerce_scalar_or_json(raw_flag, raw_val, item_schema)?]
        };
        match args.get_mut(prop_name) {
            Some(Value::Array(existing)) => existing.append(&mut new_items),
            _ => {
                args.insert(prop_name.to_owned(), Value::Array(new_items));
            }
        }
        return Ok(());
    }

    let coerced = coerce_scalar_or_json(raw_flag, raw_val, Some(schema))?;
    args.insert(prop_name.to_owned(), coerced);
    Ok(())
}

fn coerce_scalar_or_json(
    flag: &str,
    raw: &str,
    schema: Option<&Value>,
) -> std::result::Result<Value, String> {
    let Some(s) = schema else {
        return Ok(Value::String(raw.to_owned()));
    };
    if raw == "null" && schema_allows_type(s, "null") {
        return Ok(Value::Null);
    }
    if schema_allows_type(s, "integer") && !schema_allows_type(s, "string") {
        let n = raw.parse::<i64>().map_err(|_| {
            format_capability_error(
                "invalid_arguments",
                &format!("expected integer for '--{flag}', got '{raw}'"),
            )
        })?;
        return Ok(Value::Number(n.into()));
    }
    if schema_allows_type(s, "number") && !schema_allows_type(s, "string") {
        let f = raw.parse::<f64>().map_err(|_| {
            format_capability_error(
                "invalid_arguments",
                &format!("expected number for '--{flag}', got '{raw}'"),
            )
        })?;
        let Some(num) = serde_json::Number::from_f64(f) else {
            return Err(format_capability_error(
                "invalid_arguments",
                &format!("non-finite number for '--{flag}': '{raw}'"),
            ));
        };
        return Ok(Value::Number(num));
    }
    if schema_allows_type(s, "boolean") && !schema_allows_type(s, "string") {
        return match raw {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(format_capability_error(
                "invalid_arguments",
                &format!("expected boolean for '--{flag}', got '{raw}'"),
            )),
        };
    }
    if (schema_allows_type(s, "object") || schema_allows_type(s, "array"))
        && !schema_allows_type(s, "string")
    {
        return serde_json::from_str(raw).map_err(|e| {
            format_capability_error(
                "invalid_arguments",
                &format!("invalid JSON for '--{flag}': {e}"),
            )
        });
    }
    Ok(Value::String(raw.to_owned()))
}

fn schema_is_boolean(schema: &Value) -> bool {
    schema_allows_type(schema, "boolean") && !schema_allows_type(schema, "string")
}

fn schema_allows_type(schema: &Value, wanted: &str) -> bool {
    match schema.get("type") {
        Some(Value::String(t)) => t == wanted,
        Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(wanted)),
        _ => false,
    }
}

fn render_capability_help(item: &BridgeCapabilityItem) -> String {
    let mut out = format!("Usage: om-call {} [OPTIONS]\n", item.command);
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
            if let Some(enums) = prop.get("enum").and_then(Value::as_array) {
                let vals: Vec<String> = enums
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                if !vals.is_empty() {
                    if !detail.is_empty() {
                        detail.push(' ');
                    }
                    let _ = write!(detail, "[values: {}]", vals.join(" | "));
                }
            }
            let _ = writeln!(out, "  {flag} <{ty}>{req_tag}  {detail}");
        }
    }
    out.push_str(
        "  --schema                    Print full raw JSON parameter schema (including nested object/array fields)\n  --json <object>             Pass raw JSON object arguments\n  --stdin                     Read JSON object arguments from stdin\n  --blob-file <field=path>    Upload workspace file as blob into <field> (repeatable; relative to cwd)\n  --save-blobs <dir>          Save returned media/file blobs into workspace <dir> (relative to cwd)\n  --data-only                 Print structured JSON payload only (omit surrounding prose)\n",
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
                    normalized.push(comp.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized.to_string_lossy().into_owned()
}

fn describe_schema_type(prop: &Value) -> String {
    match prop.get("type") {
        Some(Value::String(t)) if t == "array" => {
            let item_ty = prop
                .get("items")
                .and_then(|i| i.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("value");
            format!("{item_ty}... (repeatable or JSON array)")
        }
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| *s != "null")
            .collect::<Vec<_>>()
            .join("|"),
        _ => "json".to_owned(),
    }
}

fn first_sentence(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let clipped: String = line.chars().take(max_chars).collect();
    if line.chars().count() > max_chars {
        format!("{}...", clipped.trim_end())
    } else {
        clipped
    }
}

fn render_parts_text(parts: &[Part]) -> String {
    let mut lines = Vec::new();
    for part in parts {
        match part {
            Part::Text { text } => lines.push(text.clone()),
            Part::Data { payload, .. } => {
                if let Ok(s) = serde_json::to_string(payload) {
                    lines.push(s);
                }
            }
            Part::Blob { id, mime, name } => {
                if let Some(n) = name {
                    lines.push(format!("[attachment blob_id={id} mime={mime} name={n}]"));
                } else {
                    lines.push(format!("[attachment blob_id={id} mime={mime}]"));
                }
            }
        }
    }
    lines.join("\n")
}

fn write_success_output(
    resp: &BridgeInvokeResponse,
    data_only: bool,
    stdout: &mut dyn std::io::Write,
) {
    let has_data = resp.parts.iter().any(|p| matches!(p, Part::Data { .. }));
    if data_only && has_data {
        for part in &resp.parts {
            if let Part::Data { payload, .. } = part
                && let Ok(s) = serde_json::to_string(payload)
            {
                let _ = writeln!(stdout, "{s}");
            }
        }
        return;
    }
    let saved_map: std::collections::HashMap<&str, &str> = resp
        .saved_blobs
        .iter()
        .map(|s| (s.blob_id.as_str(), s.saved_path.as_str()))
        .collect();
    for part in &resp.parts {
        match part {
            Part::Text { text } => {
                let _ = write!(stdout, "{text}");
                if !text.ends_with('\n') {
                    let _ = writeln!(stdout);
                }
            }
            Part::Data { payload, .. } => {
                if let Ok(s) = serde_json::to_string(payload) {
                    let _ = writeln!(stdout, "{s}");
                }
            }
            Part::Blob { id, mime, name } => {
                let id_str = id.as_str();
                if let Some(saved_path) = saved_map.get(id_str) {
                    let _ = writeln!(
                        stdout,
                        "[attachment blob_id={id_str} mime={mime} path={saved_path}]"
                    );
                } else if let Some(n) = name {
                    let _ = writeln!(stdout, "[attachment blob_id={id_str} mime={mime} name={n}]");
                } else {
                    let _ = writeln!(stdout, "[attachment blob_id={id_str} mime={mime}]");
                }
            }
        }
    }
}

struct LoopbackClient {
    url: String,
    token: String,
}

impl LoopbackClient {
    fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> std::result::Result<T, String> {
        self.request_json("GET", path, None)
    }

    fn post_json<B: serde::Serialize, T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> std::result::Result<T, String> {
        let payload = serde_json::to_vec(body)
            .map_err(|e| format_capability_error("internal", &format!("encode request: {e}")))?;
        self.request_json("POST", path, Some(&payload))
    }

    fn request_json<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> std::result::Result<T, String> {
        let host_port = self
            .url
            .strip_prefix("http://")
            .unwrap_or(&self.url)
            .trim_end_matches('/');
        let addr: std::net::SocketAddr = host_port.parse().map_err(|e| {
            format_capability_error(
                "environment",
                &format!("invalid OMACHINE_CALL_URL '{}': {e}", self.url),
            )
        })?;
        let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| {
            format_capability_error(
                "bridge_unavailable",
                &format!("failed to connect to om-call bridge: {e}"),
            )
        })?;
        let _ = stream.set_read_timeout(Some(READ_WRITE_TIMEOUT));
        let _ = stream.set_write_timeout(Some(READ_WRITE_TIMEOUT));

        let payload = body.unwrap_or(&[]);
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host_port}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.token,
            payload.len()
        );
        stream.write_all(head.as_bytes()).map_err(|e| {
            format_capability_error("bridge_io", &format!("write bridge headers: {e}"))
        })?;
        if !payload.is_empty() {
            stream.write_all(payload).map_err(|e| {
                format_capability_error("bridge_io", &format!("write bridge body: {e}"))
            })?;
        }
        stream.flush().map_err(|e| {
            format_capability_error("bridge_io", &format!("flush bridge request: {e}"))
        })?;

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).map_err(|e| {
            format_capability_error("bridge_io", &format!("read bridge response: {e}"))
        })?;
        let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            return Err(format_capability_error(
                "bridge_protocol",
                "malformed HTTP response from om-call bridge",
            ));
        };
        let header_str = std::str::from_utf8(&raw[..sep]).map_err(|_| {
            format_capability_error("bridge_protocol", "non-UTF-8 response headers from bridge")
        })?;
        let status_code = header_str
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(500);
        let resp_body = &raw[sep + 4..];

        if !(200..300).contains(&status_code) {
            if let Ok(err) = serde_json::from_slice::<BridgeErrorBody>(resp_body) {
                return Err(format_capability_error(&err.code, &err.message));
            }
            let snippet = String::from_utf8_lossy(resp_body);
            return Err(format_capability_error(
                "bridge_error",
                &format!("HTTP {status_code}: {}", snippet.trim()),
            ));
        }

        serde_json::from_slice(resp_body).map_err(|e| {
            format_capability_error("bridge_protocol", &format!("decode bridge response: {e}"))
        })
    }
}
