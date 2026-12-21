// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::path::Path;

use clap::{CommandFactory as _, Parser as _};
use o_machine_cli::cli::attach::{detect_attachment_mime, infer_mime_type};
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
    assert_eq!(
        detect_attachment_mime(Path::new("中文报告.docx"), b"PK\x03\x04\x14\x00\x00\x00"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    );
    assert_eq!(infer_mime_type(Path::new("录屏.mov")), "video/quicktime");
}

#[test]
fn cli_parser_enforces_conflicts_aliases_and_external_dispatch() -> TestResult {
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
        &["om", "events", "list", "--since", "1", "--before", "10"][..],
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

    // Unrecognized top-level subcommands dispatch as `Command::External` (`om <name> ...`).
    let ext_dispatch = Cli::try_parse_from(["om", "--json", "mcp", "list"])?;
    assert!(matches!(
        ext_dispatch.command,
        Command::External(ref argv) if argv.len() == 2 && argv[0] == "mcp" && argv[1] == "list"
    ));
    Ok(())
}

#[test]
fn cli_parser_redacts_bearer_and_model_secrets_in_debug() -> TestResult {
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
fn cli_parser_resolves_insecure_http_and_extension_permission_flags() -> TestResult {
    let insecure_cli = Cli::try_parse_from(["om", "--allow-insecure-http", "status"])?;
    assert!(insecure_cli.allow_insecure_http);
    assert!(insecure_cli.target_options().allow_insecure_http);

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
    Ok(())
}

#[test]
fn extension_permission_card_displays_declarative_timeline_submit_and_read() -> TestResult {
    let manifest: proto::ExtensionManifest = toml::from_str(
        r#"
schema_version = 2

[extension]
package = "omachine/channel-feishu"
version = "0.2.0"
name = "Feishu Bridge"
protocol = "om-ext/1"
api_level = 1

[runtime]
command = "bin/oms-ext-feishu"
cli_command = "bin/om-feishu"
pass_env = ["HTTPS_PROXY"]

[permissions]
upcalls = ["capability", "hook", "signal", "control"]
hook_points = ["before_input"]
control_provide = ["$self"]
control_call = ["memory.search", "*"]
signal_emit = ["$self"]
syscalls = ["storage", "timeline_submit", "timeline_read", "bot_control", "identity_sign", "secrets"]
"#,
    )?;
    manifest.validate()?;
    let ext_id = manifest.default_extension_id()?;

    let card = o_machine_cli::cli::ui::render_extension_permissions_card(
        &manifest,
        &ext_id,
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

const CORE_SURFACE_CLI_CASES: &[&[&str]] = &[
    &["om", "token", "whoami"],
    &[
        "om",
        "control",
        "list",
        "--scope",
        "kernel",
        "--namespace",
        "timeline",
    ],
    &["om", "control", "inspect", "timeline"],
    &["om", "control", "call", "status"],
    &[
        "om",
        "control",
        "call",
        "timeline.context",
        r#"{"timeline":"foreground"}"#,
    ],
    &[
        "om",
        "blob",
        "upload",
        "note.txt",
        "--mime",
        "text/plain",
        "--name",
        "n.txt",
    ],
    &[
        "om",
        "blob",
        "presign",
        "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "--ttl-secs",
        "60",
        "--attachment",
    ],
    &[
        "om",
        "events",
        "list",
        "--timeline",
        "foreground",
        "--limit",
        "10",
    ],
    &[
        "om",
        "events",
        "get",
        "42",
        "--timeline",
        "foreground",
        "--around",
        "3",
    ],
    &[
        "om",
        "events",
        "search",
        "deploy",
        "--kind",
        "user",
        "--kind",
        "assistant",
        "--limit",
        "20",
    ],
    &[
        "om",
        "timeline",
        "context",
        "--timeline",
        "foreground",
        "--summary",
    ],
    &[
        "om",
        "timeline",
        "compact",
        "--timeline",
        "foreground",
        "--keep-recent",
        "2",
        "--instructions",
        "keep paths",
    ],
    &[
        "om",
        "timeline",
        "surface",
        "--timeline",
        "foreground",
        "--prompt",
    ],
    &["om", "timeline", "channels", "--limit", "50"],
    &["om", "host", "doctor"],
    &["om", "state", "get", "demo:key"],
    &["om", "state", "set", "demo:key", r#"{"ok":true}"#],
    &["om", "state", "delete", "demo:key"],
    &["om", "state", "scan", "--prefix", "demo:", "--limit", "20"],
    &["om", "trace", "list", "--kind", "oracle.", "--limit", "15"],
    &["om", "hook", "list"],
    &[
        "om",
        "config",
        "patch",
        "--default-reasoning-effort",
        "max",
        "--bot-reasoning-effort",
        "max",
        "--utility-reasoning-effort",
        "low",
        "--arbiter-reasoning-effort",
        "low",
    ],
    &[
        "om",
        "config",
        "patch",
        "--clear-utility-reasoning-effort",
        "--clear-arbiter-reasoning-effort",
    ],
];

#[test]
fn cli_parser_covers_client_ready_core_surface() -> TestResult {
    for argv in CORE_SURFACE_CLI_CASES {
        let parsed = Cli::try_parse_from(*argv)?;
        assert!(
            !matches!(parsed.command, Command::External(_)),
            "expected built-in subcommand, got External for {argv:?}"
        );
    }
    Ok(())
}

#[test]
fn iroh_relay_env_resolution_and_secure_credential_endpoint_policy() -> TestResult {
    use o_machine_cli::env::{
        OMACHINE_IROH_RELAY_MODE, OMACHINE_IROH_RELAY_URLS, resolve_iroh_relay_from,
    };
    use o_machine_cli::target::{ConnectionTarget, TargetOptions};

    let (default_mode, default_urls) = resolve_iroh_relay_from(|_| None)?;
    assert_eq!(default_mode, proto::IrohRelayMode::Default);
    assert!(default_urls.is_empty());

    assert!(
        resolve_iroh_relay_from(
            |key| (key == OMACHINE_IROH_RELAY_URLS).then(|| "https://relay.example.com".to_owned())
        )
        .is_err()
    );

    let (custom_mode, custom_urls) = resolve_iroh_relay_from(|k| match k {
        OMACHINE_IROH_RELAY_MODE => Some("custom".to_owned()),
        OMACHINE_IROH_RELAY_URLS => {
            Some("https://RELAY-1.example.com/, https://relay-2.example.com".to_owned())
        }
        _ => None,
    })?;
    assert_eq!(custom_mode, proto::IrohRelayMode::Custom);
    assert_eq!(
        custom_urls,
        vec![
            "https://relay-1.example.com".to_owned(),
            "https://relay-2.example.com".to_owned(),
        ]
    );

    assert!(
        resolve_iroh_relay_from(|k| match k {
            OMACHINE_IROH_RELAY_MODE => Some("custom".to_owned()),
            _ => None,
        })
        .is_err()
    );
    assert!(
        resolve_iroh_relay_from(|k| match k {
            OMACHINE_IROH_RELAY_MODE => Some("disabled".to_owned()),
            OMACHINE_IROH_RELAY_URLS => Some("https://relay.example.com".to_owned()),
            _ => None,
        })
        .is_err()
    );

    // `iroh://` endpoints are E2EE and pass credential resolution with `allow_insecure_http = false`.
    let iroh_ep = "iroh://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef?relay=https://relay.example.com";
    let creds = ConnectionTarget::resolve_credentials(&TargetOptions {
        cli_dir: std::path::PathBuf::from("/tmp/om-unused"),
        machine: None,
        endpoint: Some(iroh_ep.to_owned()),
        token: Some("om1_secret_token".to_owned()),
        allow_insecure_http: false,
    })?;
    assert_eq!(creds.endpoints, vec![iroh_ep.to_owned()]);
    assert!(!creds.allow_insecure_http);
    Ok(())
}
