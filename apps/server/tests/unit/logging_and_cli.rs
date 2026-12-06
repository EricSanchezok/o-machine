// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use clap::{CommandFactory as _, Parser as _};
use o_machine_server::cli::init::{
    OnboardingMode, format_serve_launch_command, resolve_onboarding_mode,
    validate_recovery_key_file_path, write_recovery_key_file_0600,
};
use o_machine_server::cli::{Cli, Command};
use o_machine_server::config::{FileLoggingSection, LogRotation};
use o_machine_server::logging::{build_rolling_appender, resolve_env_filter};
use o_machine_server::{ServerError, ServerLayout};

use crate::TestResult;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "o-machine-logging-unit-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn rolling_file_appender_creates_bounded_log_file_under_logs_dir() -> TestResult {
    let tmp = TempDir::new("rolling");
    let logs_dir = tmp.0.join("logs");
    let file_cfg = FileLoggingSection {
        enabled: true,
        dir: None,
        file_prefix: "o-machine-server".to_owned(),
        rotation: LogRotation::Daily,
        max_files: 7,
    };

    let mut appender = build_rolling_appender(&file_cfg, &logs_dir)?;
    writeln!(appender, "INFO server booted cleanly")?;
    appender.flush()?;

    let entries: Vec<PathBuf> = fs::read_dir(&logs_dir)?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .collect();
    assert_eq!(entries.len(), 1);
    let content = fs::read_to_string(&entries[0])?;
    assert!(content.contains("INFO server booted cleanly"));

    assert!(resolve_env_filter("info,gateway=debug").is_ok());
    Ok(())
}

#[test]
fn resolve_onboarding_mode_covers_tty_and_flag_precedence() -> TestResult {
    // Explicit --non-interactive always wins even on a TTY.
    assert_eq!(
        resolve_onboarding_mode(Some(OnboardingMode::NonInteractive), false, true)?,
        OnboardingMode::NonInteractive
    );
    // Explicit --interactive works on a TTY and fails cleanly when not a TTY.
    assert_eq!(
        resolve_onboarding_mode(Some(OnboardingMode::Interactive), true, true)?,
        OnboardingMode::Interactive
    );
    assert!(resolve_onboarding_mode(Some(OnboardingMode::Interactive), false, false).is_err());

    // Bare `o-machine-server init` on a TTY enters Interactive wizard;
    // with explicit automation flags OR non-TTY it runs NonInteractive deterministically.
    assert_eq!(
        resolve_onboarding_mode(None, false, true)?,
        OnboardingMode::Interactive
    );
    assert_eq!(
        resolve_onboarding_mode(None, true, true)?,
        OnboardingMode::NonInteractive
    );
    assert_eq!(
        resolve_onboarding_mode(None, false, false)?,
        OnboardingMode::NonInteractive
    );
    Ok(())
}

#[test]
fn server_cli_parser_supports_pair_flags_and_rejects_conflicts() -> TestResult {
    Cli::command().debug_assert();

    let parsed = Cli::try_parse_from(["oms", "serve", "--pair"])?;
    assert!(matches!(parsed.command, Command::Serve(ref s) if s.pair && !s.no_pair));

    let parsed = Cli::try_parse_from(["oms", "serve", "--no-pair"])?;
    assert!(matches!(parsed.command, Command::Serve(ref s) if !s.pair && s.no_pair));

    assert!(Cli::try_parse_from(["oms", "serve", "--pair", "--no-pair"]).is_err());

    let serve_rec = Cli::try_parse_from([
        "oms",
        "serve",
        "--recovery-key-file",
        "/tmp/om-recovery.key",
    ])?;
    assert!(matches!(
        serve_rec.command,
        Command::Serve(ref s) if s.recovery_key_file == Some(PathBuf::from("/tmp/om-recovery.key"))
    ));

    let init_rec = Cli::try_parse_from([
        "oms",
        "init",
        "--recovery-key-file",
        "/tmp/om-init-recovery.key",
    ])?;
    assert!(matches!(
        init_rec.command,
        Command::Init(ref i)
            if i.recovery_key_file == Some(PathBuf::from("/tmp/om-init-recovery.key"))
                && i.has_explicit_automation_flags()
    ));
    Ok(())
}

#[test]
fn recovery_key_file_rejects_workspace_overlap_and_writes_0600_atomically() -> TestResult {
    let tmp = TempDir::new("recovery-handoff");
    let layout = ServerLayout::new(tmp.0.join("srv"));
    layout.ensure_directories(false)?;

    // Reject empty path, existing directory, and any path inside/overlapping any server layout dir.
    assert!(matches!(
        validate_recovery_key_file_path(std::path::Path::new(""), &layout),
        Err(ServerError::Validation(_))
    ));
    for forbidden in [
        layout.workspace_dir().to_path_buf(),
        layout.workspace_dir().join("recovery.key"),
        layout.workspace_dir().join("sub/../recovery.key"),
        layout.identity_dir().join("recovery.key"),
        layout.storage_dir().join("recovery.key"),
        layout.secrets_dir().join("recovery.key"),
        layout.extensions_dir().join("recovery.key"),
        layout.backups_dir().join("recovery.key"),
        layout.logs_dir().join("recovery.key"),
    ] {
        assert!(
            matches!(
                validate_recovery_key_file_path(&forbidden, &layout),
                Err(ServerError::Validation(_))
            ),
            "expected '{}' to be rejected",
            forbidden.display()
        );
    }

    // Safe path outside server directories succeeds with strict 0600 permissions, and refuses overwrite.
    let generated = kernel::identity::generate_identity(1_700_000_000_000, None, None, Vec::new());
    let dest = tmp.0.join("handoff/recovery.key");
    let written = write_recovery_key_file_0600(&dest, &layout, &generated.recovery_key)?;
    assert_eq!(written, dest);
    assert!(
        matches!(
            validate_recovery_key_file_path(&dest, &layout),
            Err(ServerError::Validation(_))
        ),
        "must refuse pre-existing recovery key file"
    );
    host::verify_secret_file_permissions(&written)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(&written)?.permissions().mode() & 0o777, 0o600);
    }
    let stored = fs::read_to_string(&written)?;
    assert_eq!(stored.trim(), generated.recovery_key.to_recovery_string());
    Ok(())
}

#[test]
fn format_serve_launch_command_omits_default_paths_and_quotes_spaces() {
    let default_dir = PathBuf::from("/Users/eric/.o-machine-server");
    let default_cfg = default_dir.join("config.toml");

    // Default data dir + default config -> clean bare command.
    assert_eq!(
        format_serve_launch_command(&default_dir, &default_cfg, &default_dir),
        "oms serve"
    );
    // Lexically equivalent path with trailing dot/slash still counts as default.
    assert_eq!(
        format_serve_launch_command(
            &PathBuf::from("/Users/eric/./.o-machine-server/"),
            &default_cfg,
            &default_dir
        ),
        "oms serve"
    );
    // Custom data dir includes --data-dir only.
    let custom_dir = PathBuf::from("/tmp/om-demo-v2");
    assert_eq!(
        format_serve_launch_command(&custom_dir, &custom_dir.join("config.toml"), &default_dir),
        "oms serve --data-dir /tmp/om-demo-v2"
    );
    // Whitespace in custom paths is single-quoted for safe copy-paste.
    let spaced_dir = PathBuf::from("/tmp/my server");
    assert_eq!(
        format_serve_launch_command(&spaced_dir, &spaced_dir.join("config.toml"), &default_dir),
        "oms serve --data-dir '/tmp/my server'"
    );
    // Non-default config path is appended cleanly.
    let custom_cfg = PathBuf::from("/etc/o-machine/prod.toml");
    assert_eq!(
        format_serve_launch_command(&default_dir, &custom_cfg, &default_dir),
        "oms serve --config /etc/o-machine/prod.toml"
    );
}
