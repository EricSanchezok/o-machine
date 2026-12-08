// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal table, status card, and session trace renderers for `om-embodied`, built exclusively
//! on [`host::theme`] for visual parity with O-Machine's core `om` and companion CLIs.

use std::fmt::Write as _;

use host::theme::{
    ColorMode, error_badge, muted, render_kv_table_for_width, render_table_for_width,
    success_badge, terminal_width, warning_badge,
};

use crate::contract::{
    BodyListResponse, BodySummary, BodyTokenCreateResponse, CerebellumListResponse,
    CerebellumSummary, CerebellumTestReport, EmbodiedStatusReport, SessionListResponse,
    SessionSnapshot, SessionTraceResponse,
};

/// Renders the `om embodied status` overview card.
#[must_use]
pub fn render_status(report: &EmbodiedStatusReport, color: ColorMode) -> String {
    let mut rows: Vec<(&str, String)> = vec![
        ("Source ID", report.source_id.clone()),
        (
            "Reverse-WS Listen",
            report
                .ws_listen_addr
                .as_deref()
                .unwrap_or("disabled")
                .to_owned(),
        ),
        ("Base Capability Group", report.base_group.clone()),
        ("Remote Cerebellums", report.cerebellum_count.to_string()),
        (
            "Bodies (online / total)",
            format!("{} / {}", report.online_body_count, report.body_count),
        ),
        ("Active Sessions", report.active_session_count.to_string()),
        (
            "Dynamic Tool Groups",
            report.dynamic_group_count.to_string(),
        ),
        (
            "Disconnect Grace",
            format!("{}s", report.disconnect_grace_secs),
        ),
        (
            "Default Max Cadence",
            format!("{} Hz", report.default_max_rate_hz),
        ),
        (
            "Safety Unlock Policy",
            if report.force_require_safety_unlock {
                warning_badge("forced-on", color)
            } else {
                muted("body-declared", color)
            },
        ),
    ];
    if !report.mode_defaults.is_empty() {
        let defaults: Vec<String> = report
            .mode_defaults
            .iter()
            .map(|(m, id)| format!("{m}={id}"))
            .collect();
        rows.push(("Mode Defaults", defaults.join(", ")));
    }
    render_kv_table_for_width(&rows, color, terminal_width())
}

/// Renders the `om embodied cerebellum list` table.
#[must_use]
pub fn render_cerebellum_list(list: &CerebellumListResponse, color: ColorMode) -> String {
    if list.cerebellums.is_empty() {
        return muted("No remote Cerebellums registered.", color);
    }
    let rows: Vec<Vec<String>> = list
        .cerebellums
        .iter()
        .map(|c| {
            let modes: Vec<&str> = c
                .spec
                .supported_action_modes
                .iter()
                .map(|m| m.as_str())
                .collect();
            let health = if c.circuit_open {
                error_badge(
                    &format!("circuit_open ({} fails)", c.consecutive_failures),
                    color,
                )
            } else if let Some(ms) = c.last_latency_ms {
                success_badge(&format!("ok ({ms}ms)"), color)
            } else {
                muted("ready", color)
            };
            vec![
                c.spec.id.clone(),
                c.spec.protocol.as_str().to_owned(),
                c.spec.model.as_deref().unwrap_or("-").to_owned(),
                modes.join(","),
                if c.spec.supports_vision { "yes" } else { "no" }.to_owned(),
                health,
                c.spec.endpoint.clone(),
            ]
        })
        .collect();
    render_table_for_width(
        &[
            "ID", "Protocol", "Model", "Modes", "Vision", "Health", "Endpoint",
        ],
        &rows,
        &[6],
        color,
        terminal_width(),
    )
}

/// Renders a single [`CerebellumSummary`].
#[must_use]
pub fn render_cerebellum_detail(c: &CerebellumSummary, color: ColorMode) -> String {
    let modes: Vec<&str> = c
        .spec
        .supported_action_modes
        .iter()
        .map(|m| m.as_str())
        .collect();
    let health = if c.circuit_open {
        error_badge("circuit_open", color)
    } else {
        success_badge("healthy", color)
    };
    let mut rows: Vec<(&str, String)> = vec![
        ("ID", c.spec.id.clone()),
        ("Protocol", c.spec.protocol.as_str().to_owned()),
        ("Endpoint", c.spec.endpoint.clone()),
        ("Model", c.spec.model.as_deref().unwrap_or("-").to_owned()),
        ("Modes", modes.join(", ")),
        (
            "Supports Vision",
            if c.spec.supports_vision { "yes" } else { "no" }.to_owned(),
        ),
        (
            "Stateful Session",
            if c.spec.stateful_session { "yes" } else { "no" }.to_owned(),
        ),
        (
            "Vault Secret",
            if c.has_secret { "configured" } else { "none" }.to_owned(),
        ),
        (
            "Fallback ID",
            c.spec.fallback_id.as_deref().unwrap_or("-").to_owned(),
        ),
        ("Circuit", health),
    ];
    if let Some(ref err) = c.last_error {
        rows.push(("Last Error", err.clone()));
    }
    render_kv_table_for_width(&rows, color, terminal_width())
}

/// Renders a [`CerebellumTestReport`].
#[must_use]
pub fn render_cerebellum_test(report: &CerebellumTestReport, color: ColorMode) -> String {
    let badge = if report.ok {
        success_badge("PASS", color)
    } else {
        error_badge("FAIL", color)
    };
    format!(
        "{badge} {} ({}) in {}ms — {}",
        report.cerebellum_id, report.protocol, report.latency_ms, report.message
    )
}

/// Renders the `om embodied body list` table.
#[must_use]
pub fn render_body_list(list: &BodyListResponse, color: ColorMode) -> String {
    if list.bodies.is_empty() {
        return muted("No Bodies registered.", color);
    }
    let rows: Vec<Vec<String>> = list
        .bodies
        .iter()
        .map(|b| {
            let online = if b.online {
                success_badge("online", color)
            } else {
                muted("offline", color)
            };
            let lock = if b.session.safety_locked {
                warning_badge("locked", color)
            } else {
                success_badge("unlocked", color)
            };
            vec![
                b.spec.id.clone(),
                online,
                b.session.state.as_str().to_owned(),
                b.session
                    .bound_bot_id
                    .as_ref()
                    .map_or("-", |id| id.as_str())
                    .to_owned(),
                lock,
                b.session
                    .active_cerebellum_id
                    .as_deref()
                    .unwrap_or("none")
                    .to_owned(),
                b.session
                    .namespaced_group_name
                    .as_deref()
                    .unwrap_or("-")
                    .to_owned(),
            ]
        })
        .collect();
    render_table_for_width(
        &[
            "Body ID",
            "Online",
            "State",
            "Bot Lease",
            "Safety Lock",
            "Cerebellum",
            "Tool Group",
        ],
        &rows,
        &[6],
        color,
        terminal_width(),
    )
}

/// Renders a single [`BodySummary`].
#[must_use]
pub fn render_body_detail(b: &BodySummary, color: ColorMode) -> String {
    let online = if b.online {
        success_badge("online", color)
    } else {
        muted("offline", color)
    };
    let rows: Vec<(&str, String)> = vec![
        ("Body ID", b.spec.id.clone()),
        ("Display Name", b.session.display_name.clone()),
        ("Online", online),
        ("State", b.session.state.as_str().to_owned()),
        (
            "Bound Bot",
            b.session
                .bound_bot_id
                .as_ref()
                .map_or("-", |id| id.as_str())
                .to_owned(),
        ),
        (
            "Require Safety Unlock",
            if b.session.require_safety_unlock {
                "true"
            } else {
                "false"
            }
            .to_owned(),
        ),
        (
            "Safety Locked",
            if b.session.safety_locked { "yes" } else { "no" }.to_owned(),
        ),
        (
            "Cerebellum",
            b.session
                .active_cerebellum_id
                .as_deref()
                .unwrap_or("none")
                .to_owned(),
        ),
        (
            "Reverse-WS Token",
            if b.has_token { "configured" } else { "none" }.to_owned(),
        ),
        (
            "Dynamic Group",
            b.session
                .namespaced_group_name
                .as_deref()
                .unwrap_or("-")
                .to_owned(),
        ),
    ];
    render_kv_table_for_width(&rows, color, terminal_width())
}

/// Renders a newly minted one-time Body Bearer token.
#[must_use]
pub fn render_body_token(resp: &BodyTokenCreateResponse, color: ColorMode) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}",
        warning_badge(
            "Save this Bearer token now — stored salted-hashed, shown once:",
            color
        )
    );
    let _ = writeln!(out, "  body_id:      {}", resp.body_id);
    let _ = writeln!(out, "  bearer_token: {}", resp.bearer_token);
    if let Some(ref url) = resp.ws_url {
        let _ = writeln!(out, "  ws_url:       {url}");
    }
    out
}

/// Renders the `om embodied session list` table.
#[must_use]
pub fn render_session_list(list: &SessionListResponse, color: ColorMode) -> String {
    if list.sessions.is_empty() {
        return muted("No Body sessions tracked.", color);
    }
    let rows: Vec<Vec<String>> = list
        .sessions
        .iter()
        .map(|s| {
            let intent = s.directive.as_ref().map_or("-", |d| d.intent.as_str());
            vec![
                s.body_id.clone(),
                s.state.as_str().to_owned(),
                s.bound_bot_id
                    .as_ref()
                    .map_or("-", |id| id.as_str())
                    .to_owned(),
                s.directive_revision.to_string(),
                s.total_steps.to_string(),
                s.stale_dropped_steps.to_string(),
                s.total_escalations.to_string(),
                intent.to_owned(),
            ]
        })
        .collect();
    render_table_for_width(
        &[
            "Body ID",
            "State",
            "Bot",
            "Rev",
            "Steps",
            "Stale",
            "Escalations",
            "Directive",
        ],
        &rows,
        &[7],
        color,
        terminal_width(),
    )
}

/// Renders one [`SessionSnapshot`].
#[must_use]
pub fn render_session_detail(s: &SessionSnapshot, color: ColorMode) -> String {
    let mut rows: Vec<(&str, String)> = vec![
        ("Body ID", s.body_id.clone()),
        ("Online", if s.online { "yes" } else { "no" }.to_owned()),
        ("State", s.state.as_str().to_owned()),
        (
            "Bound Bot",
            s.bound_bot_id
                .as_ref()
                .map_or("-", |id| id.as_str())
                .to_owned(),
        ),
        (
            "Safety Locked",
            if s.safety_locked { "yes" } else { "no" }.to_owned(),
        ),
        (
            "Cerebellum",
            s.active_cerebellum_id
                .as_deref()
                .unwrap_or("none")
                .to_owned(),
        ),
        ("Directive Revision", s.directive_revision.to_string()),
        (
            "Last Perception Seq",
            s.last_perception_sequence.to_string(),
        ),
        (
            "Steps (total / stale / escalations)",
            format!(
                "{} / {} / {}",
                s.total_steps, s.stale_dropped_steps, s.total_escalations
            ),
        ),
    ];
    if let Some(ref d) = s.directive {
        rows.push(("Directive Intent", d.intent.clone()));
    }
    if let Some(ref preview) = s.last_summary_preview {
        rows.push(("Latest Summary", preview.clone()));
    }
    if let Some(ref reason) = s.hold_reason {
        rows.push(("Hold Reason", reason.clone()));
    }
    render_kv_table_for_width(&rows, color, terminal_width())
}

/// Renders the `om embodied session trace` ring buffer table.
#[must_use]
pub fn render_session_trace(trace: &SessionTraceResponse, color: ColorMode) -> String {
    if trace.entries.is_empty() {
        return muted("No recorded trace ticks for this Body yet.", color);
    }
    let rows: Vec<Vec<String>> = trace
        .entries
        .iter()
        .map(|e| {
            let top1 = e
                .top1_probability
                .map_or_else(|| "-".to_owned(), |p| format!("{p:.2}"));
            vec![
                e.step_sequence.to_string(),
                e.directive_revision.to_string(),
                e.perception_sequence.to_string(),
                e.cerebellum_id.clone(),
                e.latency_ms.to_string(),
                e.selected_option_id.as_deref().unwrap_or("-").to_owned(),
                top1,
                format!("{:?}", e.disposition),
                e.escalation_code.as_deref().unwrap_or("-").to_owned(),
            ]
        })
        .collect();
    render_table_for_width(
        &[
            "Step",
            "Rev",
            "PSeq",
            "Cerebellum",
            "ms",
            "Option",
            "Top1",
            "Disposition",
            "Escalation",
        ],
        &rows,
        &[8],
        color,
        terminal_width(),
    )
}
