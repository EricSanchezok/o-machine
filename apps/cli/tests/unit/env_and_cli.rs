// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::path::Path;

use clap::{CommandFactory as _, Parser as _};
use o_machine_cli::cli::attach::infer_mime_type;
use o_machine_cli::cli::blob::BlobCommand;
use o_machine_cli::cli::bot::{BotCommand, BotStatusFilter};
use o_machine_cli::cli::config::ConfigCommand;
use o_machine_cli::cli::identity::IdentityCommand;
use o_machine_cli::cli::machine::MachineCommand;
use o_machine_cli::cli::model::ModelCommand;
use o_machine_cli::cli::pair::{PairCommand, PlanePreset};
use o_machine_cli::cli::slot::SlotCommand;
use o_machine_cli::cli::token::TokenCommand;
use o_machine_cli::cli::{Cli, Command};
use o_machine_cli::{
    EnvVarStatus, OMACHINE_CLI_DIR, OMACHINE_DEVICE_LABEL, OMACHINE_TOKEN, env_status_snapshot_from,
};

use crate::TestResult;

#[test]
fn env_registry_redacts_omachine_token_and_mime_detector_maps_common_types() {
    let snap = env_status_snapshot_from(|k| match k {
        OMACHINE_CLI_DIR => Some("/tmp/my-cli".to_owned()),
        OMACHINE_TOKEN => Some("om_tok_top_secret".to_owned()),
        OMACHINE_DEVICE_LABEL => Some("Eric's MacBook".to_owned()),
        _ => None,
    });
    let token_entry = snap.iter().find(|(spec, _)| spec.name == OMACHINE_TOKEN);
    assert!(matches!(token_entry, Some((_, EnvVarStatus::SetRedacted))));

    let dir_entry = snap.iter().find(|(spec, _)| spec.name == OMACHINE_CLI_DIR);
    assert!(matches!(
        dir_entry,
        Some((_, EnvVarStatus::Set(v))) if v == "/tmp/my-cli"
    ));

    let label_entry = snap
        .iter()
        .find(|(spec, _)| spec.name == OMACHINE_DEVICE_LABEL);
    assert!(matches!(
        label_entry,
        Some((_, EnvVarStatus::Set(v))) if v == "Eric's MacBook"
    ));

    assert_eq!(infer_mime_type(Path::new("photo.PNG")), "image/png");
    assert_eq!(infer_mime_type(Path::new("report.pdf")), "application/pdf");
    assert_eq!(infer_mime_type(Path::new("main.rs")), "text/plain");
    assert_eq!(
        infer_mime_type(Path::new("data.bin")),
        "application/octet-stream"
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn cli_parser_covers_all_symmetrical_subcommands_and_rejects_conflicts() -> TestResult {
    // Verify zero global/local flag collisions across the entire clap command tree.
    Cli::command().debug_assert();

    let cli = Cli::try_parse_from(["om", "--json", "status"])?;
    assert!(cli.json);
    assert!(matches!(cli.command, Command::Status));

    let cli = Cli::try_parse_from([
        "om",
        "pair",
        "join",
        "om://p/test",
        "--name",
        "local",
        "--label",
        "MacBook",
        "--source",
        "cli:work-mac",
    ])?;
    assert!(matches!(
        cli.command,
        Command::Pair {
            command: PairCommand::Join(ref a)
        } if a.uri == "om://p/test"
            && a.name.as_deref() == Some("local")
            && a.label.as_deref() == Some("MacBook")
            && a.source.as_deref() == Some("cli:work-mac")
    ));

    // Bare `pair create` mints an open full-peer ticket (`source: None`, `planes: Full`).
    let cli = Cli::try_parse_from(["om", "pair", "create"])?;
    assert!(matches!(
        cli.command,
        Command::Pair {
            command: PairCommand::Create(ref a)
        } if a.source.is_none() && a.planes == PlanePreset::Full
    ));

    let cli = Cli::try_parse_from([
        "om",
        "pair",
        "create",
        "--source",
        "node:studio",
        "--planes",
        "capability",
        "--ttl-secs",
        "600",
    ])?;
    assert!(matches!(
        cli.command,
        Command::Pair {
            command: PairCommand::Create(ref a)
        } if a.source.as_deref() == Some("node:studio")
            && a.planes == PlanePreset::Capability
            && a.ttl_secs == Some(600)
    ));

    // Singular `machine` and alias `machines` both parse cleanly.
    let cli = Cli::try_parse_from(["om", "machines", "use", "local"])?;
    assert!(matches!(
        cli.command,
        Command::Machine {
            command: MachineCommand::Use(ref a)
        } if a.name == "local"
    ));

    let cli = Cli::try_parse_from(["om", "bot", "list", "--status", "running", "--limit", "10"])?;
    assert!(matches!(
        cli.command,
        Command::Bot {
            command: BotCommand::List(ref a)
        } if a.status == Some(BotStatusFilter::Running) && a.limit == 10
    ));

    let cli = Cli::try_parse_from(["om", "slot", "set", "persona", "Be direct."])?;
    assert!(matches!(
        cli.command,
        Command::Slot {
            command: SlotCommand::Set(ref a)
        } if a.slot_id == "persona" && a.content.as_deref() == Some("Be direct.")
    ));
    assert!(
        Cli::try_parse_from(["om", "slot", "set", "persona", "inline", "--file", "p.txt",])
            .is_err()
    );

    let cli = Cli::try_parse_from(["om", "model", "list"])?;
    assert!(matches!(
        cli.command,
        Command::Model {
            command: ModelCommand::List
        }
    ));

    let cli = Cli::try_parse_from([
        "om",
        "config",
        "patch",
        "--default-model",
        "smart",
        "--clear-bot-model",
    ])?;
    assert!(matches!(
        cli.command,
        Command::Config {
            command: ConfigCommand::Patch(ref a)
        } if a.default_model.as_deref() == Some("smart") && a.clear_bot_model
    ));
    assert!(
        Cli::try_parse_from([
            "om",
            "config",
            "patch",
            "--bot-model",
            "fast",
            "--clear-bot-model",
        ])
        .is_err()
    );

    let cli = Cli::try_parse_from(["om", "config", "show"])?;
    assert!(matches!(
        cli.command,
        Command::Config {
            command: ConfigCommand::Show
        }
    ));

    let cli = Cli::try_parse_from(["om", "identity", "update", "--name", "Studio"])?;
    assert!(matches!(
        cli.command,
        Command::Identity {
            command: IdentityCommand::Update(ref a)
        } if a.name.as_deref() == Some("Studio")
    ));
    assert!(
        Cli::try_parse_from([
            "om",
            "identity",
            "update",
            "--name",
            "Studio",
            "--clear-name",
        ])
        .is_err()
    );

    let cli = Cli::try_parse_from(["om", "token", "revoke", "tok_123"])?;
    assert!(matches!(
        cli.command,
        Command::Token {
            command: TokenCommand::Revoke(ref a)
        } if a.id == "tok_123"
    ));

    let cli = Cli::try_parse_from([
        "om",
        "blob",
        "download",
        "sha256:0000000000000000000000000000000000000000000000000000000000000000",
        "--out",
        "/tmp/out.bin",
    ])?;
    assert!(matches!(
        cli.command,
        Command::Blob {
            command: BlobCommand::Download(_)
        }
    ));

    let cli = Cli::try_parse_from([
        "om",
        "ask",
        "Summarize this",
        "--attach",
        "a.png",
        "--urgent",
        "--show-thinking",
    ])?;
    assert!(matches!(
        cli.command,
        Command::Ask(ref a) if a.urgent && a.show_thinking && a.attachments.len() == 1
    ));

    let cli = Cli::try_parse_from(["om", "chat", "--history", "0", "--hide-thinking"])?;
    assert!(matches!(
        cli.command,
        Command::Chat(ref a) if a.history == 0 && a.hide_thinking
    ));

    // Cli and TargetOptions Debug output must redact raw bearer tokens.
    let auth_cli = Cli::try_parse_from([
        "om",
        "--endpoint",
        "http://127.0.0.1:8080",
        "--token",
        "om_tok_super_secret_debug_check",
        "status",
    ])?;
    let cli_dbg = format!("{auth_cli:?}");
    let target_dbg = format!("{:?}", auth_cli.target_options());
    assert!(!cli_dbg.contains("om_tok_super_secret_debug_check"));
    assert!(!target_dbg.contains("om_tok_super_secret_debug_check"));
    assert!(cli_dbg.contains("[REDACTED]"));
    assert!(target_dbg.contains("[REDACTED]"));

    // MCP subcommands parse cleanly, reject `--url` + `--command`, and redact secrets in Debug.
    let mcp_add = Cli::try_parse_from([
        "om",
        "mcp",
        "add",
        "notion",
        "--url",
        "https://mcp.notion.com/mcp",
        "--secret-header",
        "Authorization: Bearer super_secret_hdr_val",
        "--oauth-client-id",
        "cid_1",
        "--oauth-client-secret",
        "cs_super_secret_val",
        "--pin-policy",
        "strict",
    ])?;
    let mcp_dbg = format!("{mcp_add:?}");
    assert!(!mcp_dbg.contains("super_secret_hdr_val"));
    assert!(!mcp_dbg.contains("cs_super_secret_val"));
    assert!(
        Cli::try_parse_from([
            "om",
            "mcp",
            "add",
            "both",
            "--url",
            "https://example.com/mcp",
            "--command",
            "npx",
        ])
        .is_err()
    );
    let _ = Cli::try_parse_from(["om", "mcp", "auth", "notion", "--manual", "--no-browser"])?;
    let _ = Cli::try_parse_from(["om", "mcp", "pin-accept", "notion"])?;
    let _ = Cli::try_parse_from(["om", "mcp", "logout", "notion"])?;
    // Hyphenated `--arg` flags (e.g. `-y`, `--stdio`) and trailing `--` args must parse cleanly.
    let stdio_hyphen = Cli::try_parse_from([
        "om",
        "mcp",
        "add",
        "everything",
        "--command",
        "npx",
        "--arg",
        "-y",
        "--arg",
        "--stdio",
        "--",
        "@modelcontextprotocol/server-everything",
        "--port",
        "0",
    ])?;
    assert!(matches!(
        stdio_hyphen.command,
        Command::Mcp {
            command: o_machine_cli::cli::mcp::McpCommand::Add(ref a)
        } if a.args == vec!["-y", "--stdio"]
            && a.trailing_args == vec!["@modelcontextprotocol/server-everything", "--port", "0"]
    ));
    Ok(())
}
