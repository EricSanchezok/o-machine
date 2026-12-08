// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::path::Path;

use clap::{CommandFactory as _, Parser as _};
use o_machine_cli::cli::attach::{detect_attachment_mime, infer_mime_type};
use o_machine_cli::cli::bot::BotCommand;
use o_machine_cli::cli::capability::CapabilityCommand;
use o_machine_cli::cli::machine::MachineCommand;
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
    assert_eq!(infer_mime_type(Path::new("scan.bmp")), "image/bmp");
    assert_eq!(infer_mime_type(Path::new("report.pdf")), "application/pdf");
    assert_eq!(infer_mime_type(Path::new("main.rs")), "text/plain");
    assert_eq!(
        infer_mime_type(Path::new("data.bin")),
        "application/octet-stream"
    );
    assert_eq!(
        detect_attachment_mime(
            Path::new("screenshot_no_ext"),
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
        ),
        "image/png"
    );
}

#[test]
fn cli_parser_enforces_conflicts_aliases_redaction_and_external_dispatch() -> TestResult {
    // Verify zero global/local flag collisions across the entire clap command tree.
    Cli::command().debug_assert();

    // Singular `machine` and alias `machines` both parse cleanly.
    let cli = Cli::try_parse_from(["om", "machines", "use", "local"])?;
    assert!(matches!(
        cli.command,
        Command::Machine {
            command: MachineCommand::Use(ref a)
        } if a.name == "local"
    ));

    // Mutually exclusive flag pairs fail fast.
    for conflicting in [
        &["om", "slot", "set", "persona", "inline", "--file", "p.txt"][..],
        &[
            "om",
            "config",
            "patch",
            "--bot-model",
            "fast",
            "--clear-bot-model",
        ][..],
        &[
            "om",
            "identity",
            "update",
            "--name",
            "Studio",
            "--clear-name",
        ][..],
        &["om", "events", "--since", "1", "--before", "10"][..],
        &[
            "om",
            "bot",
            "patch",
            "bot_1",
            "--group",
            "repo_a",
            "--clear-groups",
        ][..],
        &[
            "om",
            "model",
            "provider",
            "add",
            "openai",
            "--api-key",
            "sk-a",
            "--clear-api-key",
        ][..],
        &[
            "om",
            "model",
            "probe",
            "gpt-4o",
            "--api-key",
            "sk-a",
            "--api-key-stdin",
        ][..],
    ] {
        assert!(
            Cli::try_parse_from(conflicting).is_err(),
            "expected conflicting flags to be rejected: {conflicting:?}"
        );
    }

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

    // Unrecognized top-level subcommands dispatch as `Command::External` (`om <name> ...`).
    let ext_dispatch = Cli::try_parse_from(["om", "--json", "mcp", "list"])?;
    assert!(matches!(
        ext_dispatch.command,
        Command::External(ref argv) if argv.len() == 2 && argv[0] == "mcp" && argv[1] == "list"
    ));
    Ok(())
}

#[test]
fn cli_parser_supports_wave1_insecure_http_and_token_create_rotate() -> TestResult {
    // Wave 1 global `--allow-insecure-http` flag and `token create` / `token rotate` subcommands.
    let insecure_cli = Cli::try_parse_from(["om", "--allow-insecure-http", "status"])?;
    assert!(insecure_cli.allow_insecure_http);
    assert!(insecure_cli.target_options().allow_insecure_http);

    let tok_create = Cli::try_parse_from([
        "om",
        "token",
        "create",
        "--source",
        "cli:ci",
        "--planes",
        "control",
        "--ttl-secs",
        "3600",
    ])?;
    assert!(matches!(
        tok_create.command,
        Command::Token {
            command: TokenCommand::Create(ref a)
        } if a.source.as_deref() == Some("cli:ci") && a.ttl_secs == Some(3600)
    ));

    // Symmetrical extension permission flags work identically on `token create` and `pair create`.
    let ext_tok = Cli::try_parse_from([
        "om",
        "token",
        "create",
        "--extension-id",
        "robot",
        "--upcall",
        "capability",
        "--upcall",
        "signal",
        "--syscall",
        "storage",
        "--control-call",
        "realtime.*",
        "--signal-emit",
        "robot",
    ])?;
    let Command::Token {
        command: TokenCommand::Create(ref ext_args),
    } = ext_tok.command
    else {
        return Err("expected TokenCommand::Create".into());
    };
    let (preset, perms) = ext_args
        .extension
        .resolve_preset_and_permissions(ext_args.planes, None)?;
    assert_eq!(preset, o_machine_cli::cli::pair::PlanePreset::Extension);
    let perms = perms.ok_or("expected resolved ExtensionPermissions")?;
    assert_eq!(perms.extension_id.as_str(), "robot");
    assert!(perms.allows_upcall(proto::UpcallKind::Capability));
    assert!(perms.allows_syscall(proto::SyscallScope::Storage));
    assert!(perms.allows_control_call("realtime.session.open"));
    assert!(perms.allows_signal_emit("robot.ready"));

    let ext_pair = Cli::try_parse_from([
        "om",
        "pair",
        "create",
        "--planes",
        "extension",
        "--extension-id",
        "mac-node",
        "--upcall",
        "capability",
    ])?;
    assert!(matches!(
        ext_pair.command,
        Command::Pair {
            command: o_machine_cli::cli::pair::PairCommand::Create(ref a)
        } if a.extension.extension_id.as_deref() == Some("mac-node")
    ));

    // Unscoped `--planes extension` without `--extension-manifest` or `--extension-id` is rejected.
    let missing_ext = Cli::try_parse_from(["om", "pair", "create", "--planes", "extension"])?;
    let Command::Pair {
        command: o_machine_cli::cli::pair::PairCommand::Create(ref bad_args),
    } = missing_ext.command
    else {
        return Err("expected PairCommand::Create".into());
    };
    assert!(
        bad_args
            .extension
            .resolve_preset_and_permissions(bad_args.planes, None)
            .is_err()
    );

    let tok_rotate = Cli::try_parse_from([
        "om",
        "token",
        "rotate",
        "--id",
        "tok_123",
        "--grace-secs",
        "60",
    ])?;
    assert!(matches!(
        tok_rotate.command,
        Command::Token {
            command: TokenCommand::Rotate(ref a)
        } if a.id.as_deref() == Some("tok_123") && a.grace_secs == Some(60)
    ));
    Ok(())
}

#[test]
fn cli_parser_supports_capability_watch_and_redacts_model_secrets() -> TestResult {
    let cap_cli = Cli::try_parse_from(["om", "cap", "list", "--verbose"])?;
    assert!(matches!(
        cap_cli.command,
        Command::Capability {
            command: CapabilityCommand::List(ref a)
        } if a.verbose
    ));

    let watch_cli = Cli::try_parse_from(["om", "bot", "watch", "bot_42", "--until-idle"])?;
    assert!(matches!(
        watch_cli.command,
        Command::Bot {
            command: BotCommand::Watch(ref a)
        } if a.bot_id == "bot_42" && a.until_idle
    ));

    let add_cli = Cli::try_parse_from([
        "om",
        "model",
        "provider",
        "add",
        "custom",
        "--protocol",
        "openai-chat",
        "--base-url",
        "https://api.example.com/v1",
        "--api-key",
        "sk-provider-secret-999",
        "--secret-header",
        "X-Api-Secret:sh-hidden-123",
    ])?;
    let add_dbg = format!("{add_cli:?}");
    assert!(!add_dbg.contains("sk-provider-secret-999"));
    assert!(!add_dbg.contains("sh-hidden-123"));
    assert!(add_dbg.contains("[REDACTED]"));

    let probe_cli = Cli::try_parse_from([
        "om",
        "model",
        "probe",
        "custom/test",
        "--protocol",
        "open_ai_chat",
        "--base-url",
        "https://api.example.com/v1",
        "--api-key",
        "sk-probe-secret-888",
        "--secret-header",
        "X-Probe-Sec:sh-probe-456",
    ])?;
    let probe_dbg = format!("{probe_cli:?}");
    assert!(!probe_dbg.contains("sk-probe-secret-888"));
    assert!(!probe_dbg.contains("sh-probe-456"));
    assert!(probe_dbg.contains("[REDACTED]"));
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
upcalls = ["capability", "hook", "signal", "control"]
hook_points = ["before_input"]
control_provide = ["channel-feishu"]
control_call = ["memory.search", "*"]
signal_emit = ["channel-feishu"]
syscalls = ["storage", "timeline_submit", "timeline_read", "bot_control", "identity_sign", "secrets"]
"#,
    )?;
    manifest.validate()?;

    let card = o_machine_cli::cli::ui::render_extension_permissions_card(
        &manifest,
        host::theme::ColorMode::Plain,
    );
    assert!(card.contains("channel-feishu"));
    assert!(card.contains("capability,hook,signal,control"));
    assert!(card.contains("before_input"));
    assert!(card.contains("Control Provide"));
    assert!(card.contains("Control Call"));
    assert!(card.contains("Signal Emit"));
    assert!(card.contains("memory.search"));
    assert!(card.contains("* (ALL non-core extension RPCs)"));
    assert!(card.contains("timeline_submit"));
    assert!(card.contains("timeline_read"));
    assert!(card.contains("bot_control"));
    assert!(card.contains("identity_sign"));
    assert!(card.contains("storage"));
    assert!(card.contains("secrets"));
    assert!(card.contains("HTTPS_PROXY"));
    assert!(card.contains("Risk Notice"));
    assert!(card.contains("HIGH PRIVILEGE"));
    Ok(())
}

#[test]
fn resolve_credentials_strips_plaintext_http_from_mixed_endpoint_lists() -> TestResult {
    use o_machine_cli::target::{ConnectionTarget, TargetOptions};

    let tmp = std::env::temp_dir().join(format!("om-cli-cred-filter-{}", std::process::id()));
    let opts = TargetOptions {
        cli_dir: tmp,
        machine: None,
        endpoint: Some("http://203.0.113.10:8080, https://om.example.com".to_owned()),
        token: Some("om_tok_secret".to_owned()),
        allow_insecure_http: false,
    };
    let resolved = ConnectionTarget::resolve_credentials(&opts)?;
    assert_eq!(
        resolved.endpoints,
        vec!["https://om.example.com".to_owned()]
    );

    let insecure_only = TargetOptions {
        endpoint: Some("http://203.0.113.10:8080".to_owned()),
        ..opts
    };
    assert!(ConnectionTarget::resolve_credentials(&insecure_only).is_err());
    Ok(())
}

#[test]
fn cli_parser_supports_timeline_append_and_auth_signal_topic() -> TestResult {
    let ext_tok = Cli::try_parse_from([
        "om",
        "token",
        "create",
        "--extension-id",
        "voice",
        "--upcall",
        "signal",
        "--syscall",
        "timeline_append",
    ])?;
    let Command::Token {
        command: TokenCommand::Create(ref args),
    } = ext_tok.command
    else {
        return Err("expected TokenCommand::Create".into());
    };
    let (_, perms) = args
        .extension
        .resolve_preset_and_permissions(args.planes, None)?;
    let perms = perms.ok_or("expected ExtensionPermissions")?;
    assert!(perms.allows_syscall(proto::SyscallScope::TimelineAppend));

    let sig_watch = Cli::try_parse_from(["om", "signal", "watch", "--topic", "auth"])?;
    assert!(matches!(
        sig_watch.command,
        Command::Signal {
            command: o_machine_cli::cli::signal::SignalCommand::Watch(ref w)
        } if w.topics == vec![o_machine_cli::cli::signal::SignalTopicArg::Auth]
    ));
    Ok(())
}
