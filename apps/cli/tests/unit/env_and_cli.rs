// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::path::Path;

use clap::{CommandFactory as _, Parser as _};
use o_machine_cli::cli::attach::infer_mime_type;
use o_machine_cli::cli::blob::BlobCommand;
use o_machine_cli::cli::bot::{BotCommand, BotPriorityArg, BotStatusFilter};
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
        "extension",
        "--ttl-secs",
        "600",
    ])?;
    assert!(matches!(
        cli.command,
        Command::Pair {
            command: PairCommand::Create(ref a)
        } if a.source.as_deref() == Some("node:studio")
            && a.planes == PlanePreset::Extension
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

    let cli = Cli::try_parse_from([
        "om", "bot", "list", "--status", "running", "--owner", "ext:p2p", "--limit", "10",
    ])?;
    assert!(matches!(
        cli.command,
        Command::Bot {
            command: BotCommand::List(ref a)
        } if a.status == Some(BotStatusFilter::Running)
            && a.owner.as_deref() == Some("ext:p2p")
            && a.limit == 10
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

    // Bot spawn / talk and bidirectional events flags parse cleanly and reject conflicts.
    let spawn_cli = Cli::try_parse_from([
        "om",
        "bot",
        "spawn",
        "code-auth",
        "--role",
        "Auth refactor specialist",
        "--instructions",
        "Keep tests green",
        "--prompt",
        "Audit auth module",
    ])?;
    assert!(matches!(
        spawn_cli.command,
        Command::Bot {
            command: BotCommand::Spawn(ref a)
        } if a.name == "code-auth"
            && a.role == "Auth refactor specialist"
            && a.instructions.as_deref() == Some("Keep tests green")
            && a.prompt.as_deref() == Some("Audit auth module")
    ));

    let talk_cli = Cli::try_parse_from([
        "om",
        "bot",
        "talk",
        "bot_1",
        "Check diff",
        "--priority",
        "urgent",
    ])?;
    assert!(matches!(
        talk_cli.command,
        Command::Bot {
            command: BotCommand::Talk(ref a)
        } if a.bot_id == "bot_1"
            && a.prompt.as_deref() == Some("Check diff")
            && a.priority == BotPriorityArg::Urgent
    ));

    let ev_before = Cli::try_parse_from([
        "om",
        "events",
        "--timeline",
        "bot:bot_1",
        "--before",
        "42",
        "--limit",
        "20",
    ])?;
    assert!(matches!(
        ev_before.command,
        Command::Events(ref a) if a.timeline == "bot:bot_1" && a.before == Some(42) && a.since.is_none() && a.limit == 20
    ));
    assert!(
        Cli::try_parse_from(["om", "events", "--since", "1", "--before", "10"]).is_err(),
        "--since and --before must be mutually exclusive"
    );

    // Extension management and external subcommand routing parse cleanly (`om ext ...` + `om <name>`).
    let _ = Cli::try_parse_from(["om", "ext", "list"])?;
    let _ = Cli::try_parse_from(["om", "ext", "inspect", "mcp"])?;
    let _ = Cli::try_parse_from(["om", "ext", "install", "/tmp/bundle", "--yes", "--replace"])?;
    let _ = Cli::try_parse_from(["om", "ext", "call", "mcp.list", "{}"])?;
    let ext_dispatch = Cli::try_parse_from(["om", "--json", "mcp", "list"])?;
    assert!(matches!(
        ext_dispatch.command,
        Command::External(ref argv) if argv.len() == 2 && argv[0] == "mcp" && argv[1] == "list"
    ));
    Ok(())
}

#[test]
fn extension_permission_card_displays_declarative_timeline_submit_and_read() -> TestResult {
    let manifest: proto::ExtensionManifest = toml::from_str(
        r#"
schema_version = 1

[extension]
id = "channel-feishu"
version = "0.2.0"
name = "Feishu Bridge"
protocol = "om-ext/0-alpha"

[runtime]
command = "bin/oms-ext-feishu"
cli_command = "bin/om-feishu"
pass_env = ["HTTPS_PROXY"]

[permissions]
upcalls = ["capability", "hook", "observe", "control"]
hook_points = ["before_input"]
control_namespaces = ["channel-feishu"]
syscalls = ["storage", "timeline_submit", "timeline_read", "bot_control", "identity_sign", "secrets"]
"#,
    )?;
    manifest.validate()?;

    let card = o_machine_cli::cli::ui::render_extension_permissions_card(
        &manifest,
        host::theme::ColorMode::Plain,
    );
    assert!(card.contains("channel-feishu"));
    assert!(card.contains("capability,hook,observe,control"));
    assert!(card.contains("before_input"));
    assert!(card.contains("timeline_submit"));
    assert!(card.contains("timeline_read"));
    assert!(card.contains("bot_control"));
    assert!(card.contains("identity_sign"));
    assert!(card.contains("storage"));
    assert!(card.contains("secrets"));
    assert!(card.contains("HTTPS_PROXY"));
    Ok(())
}

#[test]
fn bot_policy_cli_flags_parse_layers_and_reject_conflicts() -> TestResult {
    let spawn_cli = Cli::try_parse_from([
        "om",
        "bot",
        "spawn",
        "peer-bob",
        "--role",
        "External avatar",
        "--group",
        "ext_mcp_cal",
        "--layer",
        r#"privacy={"static_slots":{"mode":"allow_only","allow":[]}}"#,
        "--no-roster",
    ])?;
    assert!(matches!(
        spawn_cli.command,
        Command::Bot {
            command: BotCommand::Spawn(ref a)
        } if a.groups == vec!["ext_mcp_cal"] && a.layers.len() == 1 && a.no_roster
    ));

    let patch_cli = Cli::try_parse_from([
        "om",
        "bot",
        "patch",
        "bot_1",
        "--clear-groups",
        "--layer",
        r#"privacy={"before_infer_hooks":{"mode":"allow_only","allow":[]}}"#,
        "--clear-layer",
        "temp",
        "--in-roster",
        "true",
    ])?;
    assert!(matches!(
        patch_cli.command,
        Command::Bot {
            command: BotCommand::Patch(ref a)
        } if a.clear_groups
            && a.layers.len() == 1
            && a.clear_layers == vec!["temp"]
            && a.in_roster == Some(true)
    ));

    assert!(
        Cli::try_parse_from([
            "om",
            "bot",
            "patch",
            "bot_1",
            "--group",
            "repo_a",
            "--clear-groups",
        ])
        .is_err()
    );
    Ok(())
}
