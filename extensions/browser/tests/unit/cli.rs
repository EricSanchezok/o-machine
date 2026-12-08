// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure unit tests for `om-browser` CLI rendering (`ui.rs`), validation (`wizard.rs`), and
//! Clap argument compatibility (`mod.rs`).

use clap::Parser as _;
use host::theme::ColorMode;
use om_ext_browser::cli::ui::{
    format_bytes, render_credential_saved_line, render_credentials_view, render_handoff_paused,
    render_profiles_view, render_states_view, render_status_view, render_tabs_view,
};
use om_ext_browser::cli::wizard::parse_domain_list;
use om_ext_browser::cli::{BrowserCli, BrowserCommand, CredentialCommand};
use om_ext_browser::contract::validate_totp_base32;
use om_ext_browser::{
    BrowserProfileListReport, BrowserProfileSummary, BrowserStateListReport, BrowserStateSummary,
    BrowserStatusReport, BrowserTabListReport, CredentialListReport, CredentialSummary,
    StealthLevel, TabStatus, TabSummary,
};

#[test]
fn format_bytes_renders_human_readable_units() {
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(369), "369 B");
    assert_eq!(format_bytes(1024), "1.0 KiB");
    assert_eq!(format_bytes(14_540), "14.2 KiB");
    assert_eq!(format_bytes(1_310_720), "1.25 MiB");
    assert_eq!(format_bytes(2_147_483_648), "2.00 GiB");
}

#[test]
fn status_view_renders_rounded_card_and_profiles_without_debug_booleans() {
    let report = BrowserStatusReport {
        group: "browser".to_owned(),
        backend: "pinchtab".to_owned(),
        backend_healthy: true,
        backend_version: Some("v0.15.2".to_owned()),
        allow_eval: false,
        allow_screencast: false,
        stealth_level: StealthLevel::Light,
        ephemeral_pool_running: true,
        isolated_instances_running: 0,
        profile_instances_running: 1,
        open_tabs: 3,
        paused_handoff_tabs: 1,
        credentials_count: 2,
        profiles: vec![
            BrowserProfileSummary {
                name: "work".to_owned(),
                backend_id: Some("prof_a1b2c3d4".to_owned()),
                running: true,
                open_tabs: 2,
            },
            BrowserProfileSummary {
                name: "personal".to_owned(),
                backend_id: None,
                running: false,
                open_tabs: 0,
            },
        ],
    };

    let rich = render_status_view(&report, ColorMode::Enabled, Some(120));
    assert!(rich.contains("Browser Status"));
    assert!(rich.contains('╭'));
    assert!(rich.contains('╰'));
    assert!(rich.contains("pinchtab v0.15.2 · ● healthy"));
    assert!(rich.contains("pool running · 0 isolated · 1 profile running"));
    assert!(rich.contains("3 open · ▲ 1 paused handoff"));
    assert!(rich.contains("stealth light · eval disabled · screencast disabled"));
    assert!(rich.contains("2 domain-locked credentials"));
    assert!(rich.contains("● running"));
    assert!(rich.contains("○ idle"));
    assert!(!rich.contains("false / false"));

    let plain = render_status_view(&report, ColorMode::Plain, Some(120));
    assert!(plain.contains("O-MACHINE"));
    assert!(plain.contains("pinchtab v0.15.2 · healthy"));
    assert!(!plain.contains('╭'));
    assert!(!plain.contains("\x1b["));
}

#[test]
fn empty_list_views_render_guided_hints_instead_of_empty_tables() {
    let profiles = render_profiles_view(
        &BrowserProfileListReport { profiles: vec![] },
        ColorMode::Plain,
        Some(100),
    );
    assert!(profiles.contains("Browser Profiles"));
    assert!(profiles.contains("om browser profile create <name>"));
    assert!(!profiles.contains("Backend ID"));

    let tabs = render_tabs_view(
        &BrowserTabListReport { tabs: vec![] },
        ColorMode::Plain,
        Some(100),
    );
    assert!(tabs.contains("Browser Tabs"));
    assert!(tabs.contains("No open browser tabs."));

    let states = render_states_view(
        &BrowserStateListReport { states: vec![] },
        ColorMode::Plain,
        Some(100),
    );
    assert!(states.contains("Saved Browser States"));
    assert!(states.contains("om browser state save <name> --tab <tab_id>"));

    let creds = render_credentials_view(
        &CredentialListReport {
            credentials: vec![],
        },
        ColorMode::Plain,
        Some(100),
    );
    assert!(creds.contains("Browser Credential Vault"));
    assert!(creds.contains("om browser credential set"));
}

#[test]
fn populated_list_views_preserve_copyable_tab_ids_truncate_long_urls_and_format_ciphers() {
    let full_tab_id = "783D9BFC1351FAEC14B80DCF4550C8A3";
    let long_url = "https://example.com/very/long/path/with/many/segments?token=abcdef0123456789&redirect=https%3A%2F%2Fapp.example.com%2Fdashboard";
    let tabs_report = BrowserTabListReport {
        tabs: vec![
            TabSummary {
                tab_id: full_tab_id.to_owned(),
                owner: "bot:qa-bot".to_owned(),
                profile: Some("work".to_owned()),
                isolated: false,
                url: long_url.to_owned(),
                title: "Dashboard".to_owned(),
                active: true,
                status: TabStatus::Active,
            },
            TabSummary {
                tab_id: "00000E7EFB5A1A15E1868E0C3D891339".to_owned(),
                owner: "bot:research".to_owned(),
                profile: None,
                isolated: true,
                url: "https://github.com/login".to_owned(),
                title: "Sign in".to_owned(),
                active: false,
                status: TabStatus::PausedHandoff {
                    reason: "captcha".to_owned(),
                },
            },
        ],
    };

    let tabs_wide = render_tabs_view(&tabs_report, ColorMode::Enabled, Some(140));
    assert!(tabs_wide.contains(full_tab_id));
    assert!(tabs_wide.contains("profile:work"));
    assert!(tabs_wide.contains("● active ★"));
    assert!(tabs_wide.contains("▲ handoff (captcha)"));
    assert!(tabs_wide.contains('…'));

    // Narrow split-pane width still keeps full 32-char tab ID unbroken via stacked cards.
    let tabs_narrow = render_tabs_view(&tabs_report, ColorMode::Enabled, Some(68));
    assert!(tabs_narrow.contains(full_tab_id));

    let states = render_states_view(
        &BrowserStateListReport {
            states: vec![BrowserStateSummary {
                name: "github_work".to_owned(),
                encrypted: true,
                size_bytes: Some(14_540),
            }],
        },
        ColorMode::Enabled,
        Some(100),
    );
    assert!(states.contains("XChaCha20-Poly1305"));
    assert!(states.contains("14.2 KiB"));

    let creds = render_credentials_view(
        &CredentialListReport {
            credentials: vec![
                CredentialSummary {
                    id: "github_work".to_owned(),
                    domains: vec!["github.com".to_owned(), "*.github.com".to_owned()],
                    has_totp: true,
                    updated_at_ms: 1_700_000_000_000,
                },
                CredentialSummary {
                    id: "docs_portal".to_owned(),
                    domains: vec!["docs.example.com".to_owned()],
                    has_totp: false,
                    updated_at_ms: 1_700_000_000_000,
                },
            ],
        },
        ColorMode::Enabled,
        Some(100),
    );
    assert!(creds.contains("✓ enabled"));
    assert!(creds.contains('—'));
}

#[test]
fn confirmation_badges_avoid_redundant_ok_prefix_and_include_resume_hint() {
    let saved = render_credential_saved_line(
        &CredentialSummary {
            id: "github_work".to_owned(),
            domains: vec!["github.com".to_owned()],
            has_totp: true,
            updated_at_ms: 0,
        },
        ColorMode::Enabled,
    );
    assert!(saved.contains("Stored credential 'github_work'"));
    assert!(saved.contains("2FA TOTP enabled"));
    assert!(!saved.contains("✓ ok "));

    let paused = render_handoff_paused("TAB_42", Some("2fa"), ColorMode::Plain);
    assert!(paused.contains("Paused tab 'TAB_42' for human takeover (reason: 2fa)."));
    assert!(paused.contains("om browser handoff resume TAB_42"));
}

#[test]
fn wizard_validators_and_clap_dual_mode_parsing_work() -> Result<(), Box<dyn std::error::Error>> {
    let domains = parse_domain_list(" GitHub.com , *.github.com, github.com ")?;
    assert_eq!(domains, vec!["github.com", "*.github.com"]);
    assert!(parse_domain_list("   ,  ").is_err());
    assert!(parse_domain_list("*").is_err());

    assert!(validate_totp_base32("GEZD GNBV GY3T QOJQ").is_ok());
    assert!(validate_totp_base32("JBSWY3DPEHPK3PXP====").is_ok());
    assert!(validate_totp_base32("not-base32-0189!").is_err());
    assert!(validate_totp_base32("A").is_err());

    // Bare interactive invocation parses cleanly with optional fields omitted.
    let interactive = BrowserCli::try_parse_from(["om-browser", "credential", "set"])?;
    match interactive.command {
        BrowserCommand::Credential {
            action: CredentialCommand::Set(args),
        } => {
            assert!(args.id.is_none());
            assert_eq!(args.domains, Vec::<String>::new());
            assert!(args.username.is_none());
            assert!(!args.password_stdin);
        }
        other => panic!("unexpected command parsed: {other:?}"),
    }

    // Scripted non-interactive invocation retains full backwards compatibility.
    let scripted = BrowserCli::try_parse_from([
        "om-browser",
        "credential",
        "set",
        "github_work",
        "--domain",
        "github.com,*.github.com",
        "--username",
        "alice",
        "--password-stdin",
        "--with-totp",
    ])?;
    match scripted.command {
        BrowserCommand::Credential {
            action: CredentialCommand::Set(args),
        } => {
            assert_eq!(args.id.as_deref(), Some("github_work"));
            assert_eq!(args.domains, vec!["github.com", "*.github.com"]);
            assert_eq!(args.username.as_deref(), Some("alice"));
            assert!(args.password_stdin);
            assert!(args.with_totp);
        }
        other => panic!("unexpected command parsed: {other:?}"),
    }
    Ok(())
}
