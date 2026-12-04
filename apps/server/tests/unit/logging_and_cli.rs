// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use clap::{CommandFactory as _, Parser as _};
use host::theme::{ColorMode, render_env_table, render_header, render_kv_table, warning_badge};
use o_machine_server::cli::init::{
    OnboardingMode, format_serve_launch_command, resolve_onboarding_mode,
};
use o_machine_server::cli::{Cli, Command};
use o_machine_server::config::{FileLoggingSection, LogRotation};
use o_machine_server::env::{OMACHINE_RECOVERY_KEY, env_status_snapshot_from};
use o_machine_server::logging::{build_rolling_appender, resolve_env_filter};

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
    assert!(
        !content.contains('\x1b'),
        "file logs must never contain ANSI escapes"
    );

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
fn theme_helpers_render_cleanly_in_plain_and_color_modes() {
    let rows = vec![
        ("Endpoint", "http://127.0.0.1:8080".to_owned()),
        ("Storage", "in_memory".to_owned()),
    ];
    let plain_table = render_kv_table(&rows, ColorMode::Plain);
    assert!(plain_table.contains("Endpoint:"));
    assert!(!plain_table.contains('\x1b'));

    let color_table = render_kv_table(&rows, ColorMode::Enabled);
    assert!(color_table.contains("Endpoint"));
    assert!(color_table.contains('╭'));

    assert!(!render_header("Setup", ColorMode::Plain).contains('\x1b'));
    assert!(warning_badge("volatile", ColorMode::Plain).starts_with("warning:"));

    let env_snap = env_status_snapshot_from(|k| {
        (k == OMACHINE_RECOVERY_KEY).then(|| "om-rec-top-secret".to_owned())
    });
    let env_table = render_env_table(&env_snap, ColorMode::Plain);
    assert!(env_table.contains(OMACHINE_RECOVERY_KEY));
    assert!(env_table.contains("[SET]"));
    assert!(!env_table.contains("om-rec-top-secret"));
}

#[test]
fn server_cli_parser_supports_pair_flags_and_rejects_removed_bootstrap_flag() -> TestResult {
    Cli::command().debug_assert();

    let parsed = Cli::try_parse_from(["o-machine-server", "serve", "--pair"])?;
    assert!(matches!(parsed.command, Command::Serve(ref s) if s.pair && !s.no_pair));

    let parsed = Cli::try_parse_from(["o-machine-server", "serve", "--no-pair"])?;
    assert!(matches!(parsed.command, Command::Serve(ref s) if !s.pair && s.no_pair));

    assert!(Cli::try_parse_from(["o-machine-server", "serve", "--pair", "--no-pair"]).is_err());
    assert!(Cli::try_parse_from(["o-machine-server", "serve", "--bootstrap-pair"]).is_err());
    Ok(())
}

#[test]
fn format_serve_launch_command_omits_default_paths_and_quotes_spaces() {
    let default_dir = PathBuf::from("/Users/eric/.o-machine-server");
    let default_cfg = default_dir.join("config.toml");

    // Default data dir + default config -> clean bare command.
    assert_eq!(
        format_serve_launch_command(&default_dir, &default_cfg, &default_dir),
        "o-machine-server serve"
    );
    // Lexically equivalent path with trailing dot/slash still counts as default.
    assert_eq!(
        format_serve_launch_command(
            &PathBuf::from("/Users/eric/./.o-machine-server/"),
            &default_cfg,
            &default_dir
        ),
        "o-machine-server serve"
    );
    // Custom data dir includes --data-dir only.
    let custom_dir = PathBuf::from("/tmp/om-demo-v2");
    assert_eq!(
        format_serve_launch_command(&custom_dir, &custom_dir.join("config.toml"), &default_dir),
        "o-machine-server serve --data-dir /tmp/om-demo-v2"
    );
    // Whitespace in custom paths is single-quoted for safe copy-paste.
    let spaced_dir = PathBuf::from("/tmp/my server");
    assert_eq!(
        format_serve_launch_command(&spaced_dir, &spaced_dir.join("config.toml"), &default_dir),
        "o-machine-server serve --data-dir '/tmp/my server'"
    );
    // Non-default config path is appended cleanly.
    let custom_cfg = PathBuf::from("/etc/o-machine/prod.toml");
    assert_eq!(
        format_serve_launch_command(&default_dir, &custom_cfg, &default_dir),
        "o-machine-server serve --config /etc/o-machine/prod.toml"
    );
}
