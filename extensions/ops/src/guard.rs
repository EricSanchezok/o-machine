// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fail-closed argument validation for `ext_ops_control__om`.
//!
//! Enforces three invariants without an approval state machine:
//! 1. Disallow interactive, infinite-streaming, client-only, or self-updating `om` commands.
//! 2. Disallow connection/auth override flags so every call stays pinned to the supervising server's
//!    `PlaneAccess::CONTROL_ONLY` token and private `OMACHINE_CLI_DIR`.
//! 3. Disallow host-filesystem path I/O subcommands and flags so a Bot running under the server OS
//!    user cannot read host secrets (`identity/signing.key`, `vault.key`, `secrets.env`) or overwrite
//!    host files.

use crate::contract::{MAX_ARGS, OpsError, Result};

/// Top-level `om` subcommands disallowed in headless self-administration.
const BLOCKED_TOP_COMMANDS: &[&str] = &[
    "chat",
    "ask",
    "pair",
    "machine",
    "machines",
    "update",
    "agent-skills",
];

/// Two-level `(cmd, subcmd)` pairs disallowed because they stream forever or access host files.
const BLOCKED_SUBCOMMANDS: &[(&str, &str, &str)] = &[
    (
        "bot",
        "watch",
        "'bot watch' streams indefinitely; inspect a bot snapshot with [\"bot\", \"inspect\", \"<bot_id>\", \"--json\"] instead",
    ),
    (
        "signal",
        "watch",
        "'signal watch' streams indefinitely; use [\"signal\", \"list\", \"--json\"] to inspect registered signals",
    ),
    (
        "blob",
        "upload",
        "'blob upload' reads arbitrary host paths; transfer files through a mounted workspace (`push_blob`) instead",
    ),
    (
        "blob",
        "download",
        "'blob download' writes arbitrary host paths; inspect blobs with `read_blob` or transfer through a mounted workspace (`pull_blob`) instead",
    ),
    (
        "skill",
        "install",
        "'skill install' reads local host directories; author or update skills via a mounted workspace (`install_skill`) or inspect existing skills with [\"skill\", \"list\", \"--json\"]",
    ),
    (
        "mcp",
        "import",
        "'mcp import' reads local host configuration files; register MCP servers individually with [\"mcp\", \"add\", \"<name>\", ...] instead",
    ),
    (
        "mcp",
        "auth",
        "'mcp auth' requires an interactive browser OAuth flow on the user's device; ask the user to authorize the MCP server from their terminal or desktop app",
    ),
    (
        "embodied",
        "events",
        "'embodied events' streams indefinitely; inspect current state with [\"embodied\", \"status\", \"--json\"] or [\"embodied\", \"session\", \"list\", \"--json\"] instead",
    ),
    (
        "embodied",
        "watch",
        "'embodied watch' streams indefinitely; inspect live sessions with [\"embodied\", \"session\", \"list\", \"--json\"] or [\"embodied\", \"body\", \"list\", \"--json\"] instead",
    ),
];

/// Global targeting flags disallowed because endpoint, token, and client directory are host-bound.
const BLOCKED_TARGET_FLAGS: &[&str] = &[
    "--cli-dir",
    "--machine",
    "--endpoint",
    "--token",
    "--allow-insecure-http",
];

/// File-path I/O flags disallowed to protect host files and server secrets.
const BLOCKED_FILE_FLAGS: &[&str] = &[
    "--file",
    "--output",
    "--out",
    "--attach",
    "--api-key-file",
    "--secret-file",
    "--token-file",
    "--key-file",
    "--config-file",
    "--from-file",
    "--profiles-file",
    "--cert-file",
    "--signing-key-file",
    "--recovery-key-file",
];

/// Validates `args` before spawning `om`.
pub fn validate_om_args(args: &[String]) -> Result<()> {
    if args.is_empty() {
        return Err(OpsError::InvalidArgument(
            "args must be non-empty; pass an om subcommand such as [\"status\", \"--json\"]"
                .to_owned(),
        ));
    }
    if args.len() > MAX_ARGS {
        return Err(OpsError::InvalidArgument(format!(
            "args exceeds maximum length of {MAX_ARGS} arguments"
        )));
    }
    for (idx, arg) in args.iter().enumerate() {
        if arg.contains('\0') {
            return Err(OpsError::InvalidArgument(format!(
                "args[{idx}] contains an illegal NUL byte"
            )));
        }
    }

    // Catch the most common LLM mistake early with an exact, non-looping fix.
    if args[0].eq_ignore_ascii_case("om") {
        return Err(OpsError::InvalidArgument(
            "omit the leading 'om' in args; pass subcommand arguments directly (for example [\"status\", \"--json\"])"
                .to_owned(),
        ));
    }

    // 1. Scan all tokens for forbidden targeting, host-filesystem, or streaming flags,
    //    and ensure any `--registry` override points strictly to an HTTP(S) URL.
    for arg in args {
        check_disallowed_flag(arg)?;
    }
    validate_registry_flag_values(args)?;

    // 2. Collect positional command tokens (skipping leading flags and `--` separator).
    let positionals = extract_leading_positionals(args);
    let Some(&cmd) = positionals.first() else {
        // Pure global meta invocation such as `["--help"]` or `["--version"]`.
        return Ok(());
    };
    let cmd_lower = cmd.to_ascii_lowercase();

    if BLOCKED_TOP_COMMANDS.contains(&cmd_lower.as_str()) {
        return Err(OpsError::BlockedCommand(blocked_top_command_reason(
            &cmd_lower,
        )));
    }

    if let Some(&sub) = positionals.get(1) {
        let sub_lower = sub.to_ascii_lowercase();
        for &(blocked_cmd, blocked_sub, reason) in BLOCKED_SUBCOMMANDS {
            if cmd_lower == blocked_cmd && sub_lower == blocked_sub {
                return Err(OpsError::BlockedCommand(reason.to_owned()));
            }
        }
        // `ext lock sync <file>` reads a host lockfile; `ext lock export` is fine because `--output`/`-o` is blocked.
        if is_ext_alias(&cmd_lower)
            && sub_lower == "lock"
            && positionals
                .get(2)
                .is_some_and(|action| action.eq_ignore_ascii_case("sync"))
        {
            return Err(OpsError::BlockedCommand(
                "'ext lock sync' reads a local host lockfile path; install extensions individually with [\"ext\", \"install\", \"<package>\", \"--json\"]"
                    .to_owned(),
            ));
        }
        // `ext install <target>` must use a registry slug, canonical `owner/name` PackageId, or HTTP(S) URL.
        if is_ext_alias(&cmd_lower) && sub_lower == "install" {
            validate_ext_install_targets(args)?;
        }
    }

    Ok(())
}

fn is_ext_alias(cmd: &str) -> bool {
    matches!(cmd, "ext" | "extension" | "extensions")
}

fn check_disallowed_flag(arg: &str) -> Result<()> {
    let flag_name = arg.split_once('=').map_or(arg, |(name, _)| name);

    if BLOCKED_TARGET_FLAGS.contains(&flag_name) || short_flag_cluster_contains(flag_name, 'm') {
        return Err(OpsError::BlockedCommand(format!(
            "flag '{flag_name}' is disallowed because server targeting and authentication are already bound to this host; remove it and retry"
        )));
    }

    if BLOCKED_FILE_FLAGS.contains(&flag_name)
        || short_flag_cluster_contains(flag_name, 'o')
        || short_flag_cluster_contains(flag_name, 'a')
        || (flag_name.starts_with("--") && flag_name.ends_with("-file"))
    {
        return Err(OpsError::BlockedCommand(format!(
            "host filesystem flag '{flag_name}' is disallowed; pass secrets via the `stdin` parameter with `--api-key-stdin` / `--secret-stdin` or inline content arguments instead"
        )));
    }

    if flag_name == "--follow" || short_flag_cluster_contains(flag_name, 'f') {
        return Err(OpsError::BlockedCommand(format!(
            "streaming flag '{flag_name}' is disallowed because follow mode runs indefinitely; fetch a bounded snapshot without '--follow' instead"
        )));
    }

    Ok(())
}

/// Returns `true` when `flag_name` is a single-dash short option or short-flag cluster
/// (for example `-a`, `-a/etc/passwd`, `-fa`, `-ja`) containing `needle`.
fn short_flag_cluster_contains(flag_name: &str, needle: char) -> bool {
    let Some(cluster) = flag_name.strip_prefix('-') else {
        return false;
    };
    if cluster.is_empty() || cluster.starts_with('-') {
        return false;
    }
    cluster.starts_with(needle)
        || cluster
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .any(|ch| ch == needle)
}

/// Ensures every `--registry <value>` or `--registry=<value>` points strictly to an `https://` or
/// `http://` URL, rejecting local host filesystem paths and `file://` URIs.
fn validate_registry_flag_values(args: &[String]) -> Result<()> {
    let mut idx = 0;
    while idx < args.len() {
        let arg = &args[idx];
        if arg == "--registry" {
            let Some(val) = args.get(idx + 1) else {
                return Err(OpsError::BlockedCommand(
                    "'--registry' requires an https:// or http:// URL; local filesystem registry paths are disallowed"
                        .to_owned(),
                ));
            };
            if !is_http_registry_url(val) {
                return Err(OpsError::BlockedCommand(format!(
                    "local or non-HTTP '--registry' value '{val}' is disallowed; pass an https:// or http:// registry URL"
                )));
            }
            idx += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--registry=")
            && !is_http_registry_url(val)
        {
            return Err(OpsError::BlockedCommand(format!(
                "local or non-HTTP '--registry' value '{val}' is disallowed; pass an https:// or http:// registry URL"
            )));
        }
        idx += 1;
    }
    Ok(())
}

fn is_http_registry_url(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .is_some_and(|rest| !rest.is_empty())
}

fn extract_leading_positionals(args: &[String]) -> Vec<&str> {
    let mut out = Vec::with_capacity(4);
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg.starts_with('-') {
            continue;
        }
        out.push(arg.as_str());
        if out.len() >= 4 {
            break;
        }
    }
    out
}

/// Validates every positional install target passed to `om ext install ...`, rejecting local host paths.
fn validate_ext_install_targets(args: &[String]) -> Result<()> {
    let mut saw_ext = false;
    let mut saw_install = false;
    let mut expect_flag_value = false;
    let mut after_double_dash = false;

    for arg in args {
        if expect_flag_value {
            expect_flag_value = false;
            continue;
        }
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            continue;
        }
        if !saw_ext {
            if !arg.starts_with('-') && is_ext_alias(&arg.to_ascii_lowercase()) {
                saw_ext = true;
            }
            continue;
        }
        if !saw_install {
            if !arg.starts_with('-') && arg.eq_ignore_ascii_case("install") {
                saw_install = true;
            }
            continue;
        }
        if !after_double_dash && arg.starts_with('-') {
            if !arg.contains('=') && ext_install_flag_takes_value(arg) {
                expect_flag_value = true;
            }
            continue;
        }
        if !is_safe_ext_install_target(arg) {
            return Err(OpsError::BlockedCommand(format!(
                "local filesystem extension path '{arg}' is disallowed; pass an official package name (e.g. 'memory' or 'omachine/memory') or an https:// release URL"
            )));
        }
    }
    Ok(())
}

fn ext_install_flag_takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "--as"
            | "--version"
            | "--registry"
            | "--sha256"
            | "--manifest-sha256"
            | "--signature"
            | "--key-id"
    )
}

fn is_safe_ext_install_target(target: &str) -> bool {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return true;
    }
    if trimmed.starts_with('/')
        || trimmed.starts_with('.')
        || trimmed.starts_with('~')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains(':')
    {
        return false;
    }
    if let Some((owner, pkg)) = trimmed.split_once('/') {
        !pkg.contains('/') && proto::PackageId::new(format!("{owner}/{pkg}")).is_ok()
    } else {
        proto::ExtensionId::new(trimmed).is_ok()
    }
}

fn blocked_top_command_reason(cmd: &str) -> String {
    match cmd {
        "chat" | "ask" => format!(
            "'{cmd}' is an interactive client command; communicate with the user or Foreground through your normal response/talk tools instead"
        ),
        "pair" => "'pair' requires a full-privilege human-owned device; ask the user to run pairing from their local terminal or desktop app".to_owned(),
        "machine" | "machines" => format!(
            "'{cmd}' manages local client machine profiles; this tool is already bound directly to the running server"
        ),
        "update" => "'update' replaces local host binaries and is managed by the host operator".to_owned(),
        "agent-skills" => "'agent-skills' syncs local workstation coding-agent directories; read mounted skills with `read_skill` or manage server skills with [\"skill\", \"list\", \"--json\"]".to_owned(),
        _ => format!("command '{cmd}' is not allowed in headless self-administration"),
    }
}
