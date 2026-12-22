// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests verifying operator-facing CLI polish (no internal architecture jargon in help text,
//! concise OAuth next-step hints on deferred-401 HTTP servers) and zeroized refresh-token handling.

#[cfg(feature = "client")]
use clap::CommandFactory as _;
#[cfg(feature = "client")]
use host::theme::ColorMode;
#[cfg(feature = "client")]
use om_ext_mcp::cli::McpCli;
#[cfg(feature = "client")]
use om_ext_mcp::cli::ui::render_server_mutation;
#[cfg(feature = "client")]
use om_ext_mcp::{McpPinPolicy, McpPinStatus, McpServerState, McpServerSummary};
#[cfg(feature = "client")]
use proto::capability::AgentExposure;

#[cfg(feature = "client")]
#[test]
fn cli_help_text_omits_internal_prompt_layout_jargon() {
    let mut root = McpCli::command();
    let root_help = root.render_long_help().to_string();
    let mut add_help = String::new();
    let mut update_help = String::new();
    for sub in root.get_subcommands_mut() {
        match sub.get_name() {
            "add" => add_help = sub.render_long_help().to_string(),
            "update" => update_help = sub.render_long_help().to_string(),
            _ => {}
        }
    }
    assert!(!add_help.is_empty(), "expected add subcommand help");
    assert!(!update_help.is_empty(), "expected update subcommand help");

    for (label, text) in [
        ("root", root_help),
        ("add", add_help),
        ("update", update_help),
    ] {
        for forbidden in ["Zone 0B", "Zone B0C", "Stage-1"] {
            assert!(
                !text.contains(forbidden),
                "CLI help for '{label}' must not expose internal jargon '{forbidden}':\n{text}"
            );
        }
    }
}

#[cfg(feature = "client")]
#[test]
fn render_server_mutation_shows_oauth_hint_only_for_unauthenticated_http_oauth_servers() {
    let base_http = McpServerSummary {
        name: "gcal".to_owned(),
        enabled: true,
        transport_kind: "http".to_owned(),
        target: "https://calendarmcp.googleapis.com/mcp/v1".to_owned(),
        exposure: AgentExposure::Bot,
        state: McpServerState::Ready,
        tools_count: 9,
        filtered_tools_count: 0,
        skills_count: 0,
        pin_policy: McpPinPolicy::Warn,
        pin_status: McpPinStatus::Pinned,
        has_oauth_tokens: false,
        connected_since_ms: Some(1_700_000_000_000),
        last_transition_ms: Some(1_700_000_000_000),
        consecutive_failures: 0,
        next_retry_at_ms: None,
        last_error: None,
    };

    let with_hint = render_server_mutation("Added", &base_http, true, ColorMode::Plain);
    assert!(
        with_hint.contains("Run `om mcp auth gcal` to authorize OAuth tools."),
        "expected OAuth next-step hint for deferred-401 HTTP server with oauth config, got:\n{with_hint}"
    );

    let without_oauth_cfg = render_server_mutation("Added", &base_http, false, ColorMode::Plain);
    assert!(
        !without_oauth_cfg.contains("om mcp auth"),
        "expected no OAuth hint when oauth config is absent, got:\n{without_oauth_cfg}"
    );

    let mut authed = base_http.clone();
    authed.has_oauth_tokens = true;
    let already_authed = render_server_mutation("Updated", &authed, true, ColorMode::Plain);
    assert!(
        !already_authed.contains("om mcp auth"),
        "expected no OAuth hint when tokens are already stored, got:\n{already_authed}"
    );

    let mut stdio = base_http;
    stdio.transport_kind = "stdio".to_owned();
    let stdio_out = render_server_mutation("Added", &stdio, true, ColorMode::Plain);
    assert!(
        !stdio_out.contains("om mcp auth"),
        "expected no OAuth hint for stdio servers, got:\n{stdio_out}"
    );
}
