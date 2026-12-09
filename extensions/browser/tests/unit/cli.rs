// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure unit tests for `om-browser` CLI formatters (`ui.rs`) and wizard validators (`wizard.rs`).

use host::theme::ColorMode;
use om_ext_browser::cli::ui::{
    cli_command_prefix, format_bytes, render_credentials_view, render_handoff_paused,
    render_profiles_view, render_states_view, render_tabs_view,
};
use om_ext_browser::cli::wizard::parse_domain_list;
use om_ext_browser::contract::validate_totp_base32;
use om_ext_browser::{
    BrowserControlClient, BrowserProfileListReport, BrowserStateListReport, BrowserTabListReport,
    CredentialListReport, DEFAULT_BROWSER_CONTROL_NAMESPACE, TabStatus, TabSummary,
};
use sdk::{ClientConfig, OMachineClient};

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
fn tabs_view_preserves_copyable_tab_ids_and_truncates_long_urls_across_widths() {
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
    assert!(tabs_wide.contains("captcha"));
    assert!(
        !tabs_wide.contains("%2Fdashboard"),
        "long URL tail should be truncated in wide table"
    );

    // Narrow split-pane width still keeps full 32-char tab ID unbroken.
    let tabs_narrow = render_tabs_view(&tabs_report, ColorMode::Plain, Some(68));
    assert!(tabs_narrow.contains(full_tab_id));
    assert!(!tabs_narrow.contains("\x1b["));
}

#[test]
fn wizard_validators_normalize_domains_and_validate_totp_base32()
-> Result<(), Box<dyn std::error::Error>> {
    let domains = parse_domain_list(" GitHub.com , *.github.com, github.com ")?;
    assert_eq!(domains, vec!["github.com", "*.github.com"]);
    assert!(parse_domain_list("   ,  ").is_err());
    assert!(parse_domain_list("*").is_err());

    assert!(validate_totp_base32("GEZD GNBV GY3T QOJQ").is_ok());
    assert!(validate_totp_base32("JBSWY3DPEHPK3PXP====").is_ok());
    assert!(validate_totp_base32("not-base32-0189!").is_err());
    assert!(validate_totp_base32("A").is_err());
    Ok(())
}

#[test]
fn namespace_hints_and_control_client_validation() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        cli_command_prefix(DEFAULT_BROWSER_CONTROL_NAMESPACE),
        "om browser"
    );
    assert_eq!(
        cli_command_prefix("browser-macbook"),
        "om browser --namespace browser-macbook"
    );

    let default_profiles = render_profiles_view(
        &BrowserProfileListReport {
            profiles: Vec::new(),
        },
        DEFAULT_BROWSER_CONTROL_NAMESPACE,
        ColorMode::Plain,
        Some(120),
    );
    assert!(default_profiles.contains("om browser profile create <name>"));
    assert!(!default_profiles.contains("--namespace"));

    let mac_profiles = render_profiles_view(
        &BrowserProfileListReport {
            profiles: Vec::new(),
        },
        "browser-macbook",
        ColorMode::Plain,
        Some(120),
    );
    assert!(mac_profiles.contains("om browser --namespace browser-macbook profile create <name>"));

    let mac_states = render_states_view(
        &BrowserStateListReport { states: Vec::new() },
        "browser-macbook",
        ColorMode::Plain,
        Some(120),
    );
    assert!(
        mac_states
            .contains("om browser --namespace browser-macbook state save <name> --tab <tab_id>")
    );

    let mac_creds = render_credentials_view(
        &CredentialListReport {
            credentials: Vec::new(),
        },
        "browser-macbook",
        ColorMode::Plain,
        Some(120),
    );
    assert!(mac_creds.contains("om browser --namespace browser-macbook credential set"));

    let mac_handoff =
        render_handoff_paused("tab_42", Some("2fa"), "browser-macbook", ColorMode::Plain);
    assert!(mac_handoff.contains("om browser --namespace browser-macbook handoff resume tab_42"));

    let client = OMachineClient::new(ClientConfig::new("http://127.0.0.1:18789", "tok_test"))?;
    assert_eq!(
        BrowserControlClient::default_namespace(&client).namespace(),
        DEFAULT_BROWSER_CONTROL_NAMESPACE
    );
    assert_eq!(
        BrowserControlClient::new(&client, "browser-macbook")?.namespace(),
        "browser-macbook"
    );
    for bad in ["", "status", "Bad_NS"] {
        assert!(
            BrowserControlClient::new(&client, bad).is_err(),
            "BrowserControlClient must reject invalid namespace '{bad}'"
        );
    }
    Ok(())
}
