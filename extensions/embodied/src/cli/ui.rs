// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal table, status card, doctor report, media sense, live signal, and session trace
//! renderers for `om-embodied`, built exclusively on [`host::theme`] for visual parity with
//! O-Machine's core `om` and companion CLIs.

use std::fmt::Write as _;

use host::theme::{
    ColorMode, accent, error_badge, muted, render_header, render_kv_table_for_width,
    render_table_for_width, success_badge, terminal_width, warning_badge,
};
use proto::Value;
use proto::control::DoctorStatus;
use proto::time::format_utc_rfc3339;

use crate::contract::{
    BodyListResponse, BodySenseRpcResponse, BodySummary, BodyTokenCreateResponse,
    BodyTransportSpec, CerebellumCatalogResponse, CerebellumDiscoverModelsResponse,
    CerebellumListResponse, CerebellumSummary, CerebellumTestReport, EmbodiedConfigTestReport,
    EmbodiedStatusReport, SessionListResponse, SessionSnapshot, SessionState, SessionTraceResponse,
};

/// Renders the `om embodied status` overview card.
#[must_use]
pub fn render_status(report: &EmbodiedStatusReport, color: ColorMode) -> String {
    let mut rows: Vec<(&str, String)> = vec![
        ("Source ID", report.source_id.clone()),
        (
            "Control Namespace",
            report
                .control_namespace
                .as_deref()
                .unwrap_or("disabled")
                .to_owned(),
        ),
        ("Config Revision", report.config_revision.to_string()),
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
                "forced-on".to_owned()
            } else {
                "body-declared".to_owned()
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
    let mut out = render_header("Embodied Runtime", color);
    out.push('\n');
    out.push_str(&render_kv_table_for_width(&rows, color, terminal_width()));
    out
}

/// Renders the `om embodied doctor` structured readiness report.
#[must_use]
pub fn render_doctor(report: &EmbodiedConfigTestReport, color: ColorMode) -> String {
    let overall = if report.ok {
        success_badge("PASS", color)
    } else {
        error_badge("FAIL", color)
    };
    let mut out = format!("{}  {overall}\n", render_header("Embodied Doctor", color));
    if !report.checks.is_empty() {
        let rows: Vec<Vec<String>> = report
            .checks
            .iter()
            .map(|c| {
                let badge = match c.status {
                    DoctorStatus::Pass => success_badge("PASS", color),
                    DoctorStatus::Warn => warning_badge("WARN", color),
                    DoctorStatus::Fail => error_badge("FAIL", color),
                };
                let summary = match c.details.as_deref() {
                    Some(detail) if !detail.trim().is_empty() => {
                        format!("{} ({})", c.summary, detail)
                    }
                    _ => c.summary.clone(),
                };
                vec![badge, c.name.clone(), summary]
            })
            .collect();
        out.push_str(&render_table_for_width(
            &["Status", "Check", "Summary"],
            &rows,
            &[2],
            color,
            terminal_width(),
        ));
        out.push('\n');
    }
    let _ = write!(out, "{}", muted(&report.message, color));
    out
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

/// Renders a single [`CerebellumSummary`] with all configured parameters.
#[must_use]
pub fn render_cerebellum_detail(c: &CerebellumSummary, color: ColorMode) -> String {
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
    } else {
        success_badge("healthy", color)
    };
    let mut rows: Vec<(&str, String)> = vec![("ID", c.spec.id.clone())];
    if let Some(ref name) = c.spec.display_name {
        rows.push(("Display Name", name.clone()));
    }
    rows.extend([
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
            "Action Space",
            c.spec.action_space_id.as_deref().unwrap_or("-").to_owned(),
        ),
        (
            "Timeout",
            c.spec
                .timeout_ms
                .map_or_else(|| "default".to_owned(), |ms| format!("{ms} ms")),
        ),
        (
            "Max Tokens",
            c.spec
                .max_tokens
                .map_or_else(|| "-".to_owned(), |t| t.to_string()),
        ),
        (
            "Reasoning Effort",
            c.spec
                .reasoning_effort
                .map_or_else(|| "-".to_owned(), |r| r.to_string()),
        ),
        (
            "Auth Header",
            c.spec
                .auth_header_name
                .as_deref()
                .or_else(|| c.spec.protocol.default_auth_header())
                .unwrap_or("Authorization (Bearer)")
                .to_owned(),
        ),
        (
            "Vault Secret",
            if c.has_secret { "configured" } else { "none" }.to_owned(),
        ),
        (
            "Fallback ID",
            c.spec.fallback_id.as_deref().unwrap_or("-").to_owned(),
        ),
        (
            "Last Latency",
            c.last_latency_ms
                .map_or_else(|| "-".to_owned(), |ms| format!("{ms} ms")),
        ),
        ("Circuit", health),
    ]);
    if !c.spec.extra.is_empty() {
        let mut keys: Vec<&str> = c.spec.extra.keys().map(String::as_str).collect();
        keys.sort_unstable();
        rows.push(("Extra Keys", keys.join(", ")));
    }
    if let Some(ref err) = c.last_error {
        rows.push(("Last Error", err.clone()));
    }
    render_kv_table_for_width(&rows, color, terminal_width())
}

/// Renders a [`CerebellumTestReport`] for either a saved Cerebellum or an unsaved draft.
#[must_use]
pub fn render_cerebellum_test(report: &CerebellumTestReport, color: ColorMode) -> String {
    let badge = if report.ok {
        success_badge("PASS", color)
    } else {
        error_badge("FAIL", color)
    };
    let target = report.cerebellum_id.as_deref().unwrap_or("<draft>");
    let model_suffix = report
        .resolved_model
        .as_deref()
        .map_or_else(String::new, |m| format!(" model={m}"));
    format!(
        "{badge} {target} ({}{model_suffix} @ {}) in {}ms — {}",
        report.protocol, report.resolved_endpoint, report.latency_ms, report.message
    )
}

/// Renders the `om embodied cerebellum catalog` protocol overview and curated model list.
#[must_use]
pub fn render_cerebellum_catalog(catalog: &CerebellumCatalogResponse, color: ColorMode) -> String {
    if catalog.protocols.is_empty() {
        return muted("No built-in Cerebellum protocols available.", color);
    }
    let rows: Vec<Vec<String>> = catalog
        .protocols
        .iter()
        .map(|p| {
            let model_col = match (p.default_model.as_deref(), p.requires_model) {
                (Some(m), _) => m.to_owned(),
                (None, true) => "<required>".to_owned(),
                (None, false) => "-".to_owned(),
            };
            let endpoint_col = p
                .default_endpoint
                .as_deref()
                .unwrap_or("<required>")
                .to_owned();
            vec![
                p.protocol.as_str().to_owned(),
                p.category.as_str().to_owned(),
                model_col,
                if p.supports_vision_by_default {
                    "yes"
                } else {
                    "no"
                }
                .to_owned(),
                if p.supports_live_model_discovery {
                    "live"
                } else {
                    "-"
                }
                .to_owned(),
                endpoint_col,
            ]
        })
        .collect();
    let mut out = render_header("Cerebellum Protocol Catalog", color);
    out.push('\n');
    out.push_str(&render_table_for_width(
        &[
            "Protocol",
            "Category",
            "Default Model",
            "Vision",
            "Models",
            "Default Endpoint",
        ],
        &rows,
        &[5],
        color,
        terminal_width(),
    ));

    let preset_rows: Vec<Vec<String>> = catalog
        .protocols
        .iter()
        .flat_map(|p| {
            p.recommended_models.iter().map(move |m| {
                vec![
                    p.protocol.as_str().to_owned(),
                    m.id.clone(),
                    if m.supports_vision { "yes" } else { "no" }.to_owned(),
                    format_price_per_million(m.prompt_price_per_million_usd),
                    m.summary.clone(),
                ]
            })
        })
        .collect();
    if !preset_rows.is_empty() {
        let _ = write!(out, "\n\n{}\n", accent("Curated Models", color));
        out.push_str(&render_table_for_width(
            &["Protocol", "Model ID", "Vision", "Input Price", "Notes"],
            &preset_rows,
            &[4],
            color,
            terminal_width(),
        ));
    }
    out
}

/// Renders the `om embodied cerebellum models` live discovery table.
#[must_use]
pub fn render_discovered_models(
    resp: &CerebellumDiscoverModelsResponse,
    color: ColorMode,
) -> String {
    let mut out = render_header("Discovered Cerebellum Models", color);
    let cache_tag = if resp.cached { "cached" } else { "live" };
    let _ = write!(
        out,
        "\n{}\n",
        muted(
            &format!(
                "protocol={}  count={}  source={cache_tag} ({})  fetched={}",
                resp.protocol,
                resp.models.len(),
                resp.source_url,
                format_utc_rfc3339(resp.fetched_at_ms),
            ),
            color,
        )
    );
    if resp.models.is_empty() {
        out.push_str(&muted("No matching decision models found.", color));
        return out;
    }
    let rows: Vec<Vec<String>> = resp
        .models
        .iter()
        .map(|m| {
            let price = if m.is_free {
                success_badge("free", color)
            } else {
                format!("${:.3}/M", m.prompt_price_per_million_usd)
            };
            vec![
                m.id.clone(),
                if m.supports_vision { "yes" } else { "no" }.to_owned(),
                format_context_length(m.context_length),
                price,
                m.name.clone(),
            ]
        })
        .collect();
    out.push_str(&render_table_for_width(
        &["Model ID", "Vision", "Context", "Input Price", "Name"],
        &rows,
        &[4],
        color,
        terminal_width(),
    ));
    out
}

fn format_price_per_million(price: Option<f64>) -> String {
    match price {
        Some(p) if p <= 0.0 => "free".to_owned(),
        Some(p) => format!("${p:.3}/M"),
        None => "-".to_owned(),
    }
}

fn format_context_length(tokens: u64) -> String {
    if tokens == 0 {
        "-".to_owned()
    } else if tokens >= 1_000_000 {
        format!("{}.{}M", tokens / 1_000_000, (tokens % 1_000_000) / 100_000)
    } else if tokens >= 1_000 {
        format!("{}k", tokens / 1_000)
    } else {
        tokens.to_string()
    }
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
            let online = if !b.spec.enabled {
                muted("disabled", color)
            } else if b.online {
                success_badge("online", color)
            } else {
                muted("offline", color)
            };
            let lock = if b.session.safety_locked {
                warning_badge("locked", color)
            } else {
                muted("unlocked", color)
            };
            vec![
                b.spec.id.clone(),
                online,
                format_session_state_badge(b.session.state, color),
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

/// Renders a single [`BodySummary`] with full transport and handshake details.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn render_body_detail(b: &BodySummary, color: ColorMode) -> String {
    let online = if b.online {
        success_badge("online", color)
    } else {
        muted("offline", color)
    };
    let transport = match &b.spec.transport {
        BodyTransportSpec::ReverseWs => "reverse_ws".to_owned(),
        BodyTransportSpec::Stdio { command, .. } => format!("stdio ({command})"),
        BodyTransportSpec::ForwardWs { url } => format!("forward_ws ({url})"),
    };
    let mut rows: Vec<(&str, String)> = vec![
        ("Body ID", b.spec.id.clone()),
        ("Display Name", b.session.display_name.clone()),
    ];
    if let Some(ref kind) = b.session.kind_label {
        rows.push(("Kind", kind.clone()));
    }
    rows.extend([
        (
            "Enabled",
            if b.spec.enabled {
                "yes".to_owned()
            } else {
                warning_badge("no (disabled)", color)
            },
        ),
        ("Transport", transport),
        ("Online", online),
        ("State", format_session_state_badge(b.session.state, color)),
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
            if b.session.safety_locked {
                warning_badge("yes", color)
            } else {
                "no".to_owned()
            },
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
    ]);
    if !b.secret_env_keys.is_empty() {
        rows.push(("Secret Env Keys", b.secret_env_keys.join(", ")));
    }
    rows.push((
        "Dynamic Group",
        b.session
            .namespaced_group_name
            .as_deref()
            .unwrap_or("-")
            .to_owned(),
    ));
    if let Some(ref hs) = b.handshake {
        let modes: Vec<&str> = hs
            .supported_action_modes
            .iter()
            .map(|m| m.as_str())
            .collect();
        rows.push(("Action Modes", modes.join(", ")));
        if let Some(ref space) = hs.action_space_spec {
            rows.push((
                "Action Space",
                format!(
                    "{} ({}D, dt={}ms, H={})",
                    space.action_space_id,
                    space.dimensions.len(),
                    space.dt_ms,
                    space.horizon
                ),
            ));
        }
        rows.push(("Max Rate", format!("{} Hz", hs.max_rate_hz)));
        if !hs.media_streams.is_empty() {
            let streams: Vec<&str> = hs
                .media_streams
                .iter()
                .map(|m| m.stream_id.as_str())
                .collect();
            rows.push(("Media Streams", streams.join(", ")));
        }
        let tool_summary = if hs.domain_tools.is_empty() {
            "0".to_owned()
        } else if hs.domain_tools.len() <= 5 {
            let names: Vec<&str> = hs.domain_tools.iter().map(|t| t.name.as_str()).collect();
            format!("{} ({})", hs.domain_tools.len(), names.join(", "))
        } else {
            hs.domain_tools.len().to_string()
        };
        rows.push(("Domain Tools", tool_summary));
        rows.push(("Skills", hs.skills.len().to_string()));
    }
    if let Some(grace_ms) = b.grace_expires_at_ms {
        rows.push(("Grace Expires", format_utc_rfc3339(grace_ms)));
    }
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

/// Renders `om embodied body sense` telemetry and any uploaded/saved media frames.
#[must_use]
pub fn render_body_sense(
    resp: &BodySenseRpcResponse,
    saved_files: &[(String, String)],
    color: ColorMode,
) -> String {
    let mut rows: Vec<(&str, String)> = vec![
        ("Body ID", resp.body_id.clone()),
        ("Sequence", resp.sequence.to_string()),
        ("Observed UTC", format_utc_rfc3339(resp.timestamp_ms)),
        ("Tensors", resp.tensors.len().to_string()),
        ("Frames", resp.frames.len().to_string()),
        ("Cues", resp.cues.len().to_string()),
        ("Options", resp.options.len().to_string()),
    ];
    if !resp.summary_text.trim().is_empty() {
        rows.push(("Summary", resp.summary_text.clone()));
    }
    if let Some(ref active) = resp.active_execution {
        rows.push((
            "Active Execution",
            format!("{} (elapsed {}ms)", active.action_id, active.elapsed_ms),
        ));
    }
    if !resp.state.is_null()
        && !resp
            .state
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
        && let Ok(compact) = serde_json::to_string(&resp.state)
    {
        rows.push(("State", compact));
    }

    let mut out = render_header("Body Sense", color);
    out.push('\n');
    out.push_str(&render_kv_table_for_width(&rows, color, terminal_width()));

    if !resp.frames.is_empty() {
        let frame_rows: Vec<Vec<String>> = resp
            .frames
            .iter()
            .map(|f| {
                let dims = match (f.width, f.height) {
                    (Some(w), Some(h)) => format!("{w}x{h}"),
                    _ => "-".to_owned(),
                };
                let saved = saved_files
                    .iter()
                    .find(|(fid, _)| fid == &f.frame_id)
                    .map_or("-", |(_, path)| path.as_str())
                    .to_owned();
                vec![
                    f.stream_id.clone(),
                    f.frame_id.clone(),
                    f.blob_id.to_string(),
                    f.mime.clone(),
                    dims,
                    format!("{} B", f.size_bytes),
                    saved,
                ]
            })
            .collect();
        let _ = write!(out, "\n\n{}\n", accent("Captured Media Frames", color));
        out.push_str(&render_table_for_width(
            &[
                "Stream", "Frame ID", "Blob ID", "MIME", "Dims", "Size", "Saved",
            ],
            &frame_rows,
            &[2, 6],
            color,
            terminal_width(),
        ));
    }
    if !resp.missing_frames.is_empty() {
        let _ = write!(
            out,
            "\n\n{} missing frames: {}",
            warning_badge("WARN", color),
            resp.missing_frames.join(", ")
        );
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
                format_session_state_badge(s.state, color),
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
        (
            "Online",
            if s.online {
                success_badge("yes", color)
            } else {
                muted("no", color)
            },
        ),
        ("State", format_session_state_badge(s.state, color)),
        (
            "Bound Bot",
            s.bound_bot_id
                .as_ref()
                .map_or("-", |id| id.as_str())
                .to_owned(),
        ),
        (
            "Safety Locked",
            if s.safety_locked {
                warning_badge("yes", color)
            } else {
                "no".to_owned()
            },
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
            "Last Perception UTC",
            s.last_perception_at_ms
                .map_or_else(|| "-".to_owned(), format_utc_rfc3339),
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
        if let Some(exp_ms) = d.expires_at_ms {
            rows.push(("Directive Expires", format_utc_rfc3339(exp_ms)));
        }
    }
    if let Some(ref preview) = s.last_summary_preview {
        rows.push(("Latest Summary", preview.clone()));
    }
    if let Some(ref reason) = s.hold_reason {
        rows.push(("Hold Reason", reason.clone()));
    }
    render_kv_table_for_width(&rows, color, terminal_width())
}

/// Renders the `om embodied session trace` ring buffer table with UTC timestamps, canonical
/// `snake_case` dispositions, and diagnostic notes.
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
                format_utc_rfc3339(e.timestamp_ms),
                e.directive_revision.to_string(),
                e.perception_sequence.to_string(),
                e.cerebellum_id.clone(),
                e.latency_ms.to_string(),
                e.selected_option_id.as_deref().unwrap_or("-").to_owned(),
                top1,
                e.disposition.as_str().to_owned(),
                e.escalation_code.as_deref().unwrap_or("-").to_owned(),
                e.note.as_deref().unwrap_or("-").to_owned(),
            ]
        })
        .collect();
    let mut out = render_table_for_width(
        &[
            "Step",
            "Time (UTC)",
            "Rev",
            "PSeq",
            "Cerebellum",
            "ms",
            "Option",
            "Top1",
            "Disposition",
            "Escalation",
            "Note",
        ],
        &rows,
        &[10],
        color,
        terminal_width(),
    );
    if trace.has_more {
        let _ = write!(
            out,
            "\n{}",
            muted(
                &format!(
                    "... more entries available (latest step_sequence={})",
                    trace.latest_step_sequence
                ),
                color,
            )
        );
    }
    out
}

/// Renders one live custom signal line for `om embodied events` and `om embodied watch`.
#[must_use]
pub fn render_signal_event_line(
    ts_ms: i64,
    name: &str,
    payload: &Value,
    color: ColorMode,
) -> String {
    let ts = format_utc_rfc3339(ts_ms);
    let tag = if name.ends_with(".session.emergency") {
        error_badge(name, color)
    } else if name.ends_with(".session.escalated") || name.ends_with(".session.safety_lock_changed")
    {
        warning_badge(name, color)
    } else if name.ends_with(".body.online") {
        success_badge(name, color)
    } else if name.ends_with(".body.offline") {
        muted(name, color)
    } else {
        accent(name, color)
    };

    let detail = if name.ends_with(".body.online") {
        let body = str_field(payload, "body_id");
        let tools = payload
            .get("domain_tool_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let unlock = payload
            .get("require_safety_unlock")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        format!("body={body} tools={tools} require_unlock={unlock}")
    } else if name.ends_with(".body.offline") {
        let body = str_field(payload, "body_id");
        let reason = str_field(payload, "reason");
        format!("body={body} reason={reason}")
    } else if name.ends_with(".session.changed") {
        let body = str_field(payload, "body_id");
        let change = str_field(payload, "change");
        let state = str_field(payload, "state");
        let rev = payload
            .get("directive_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        format!("body={body} change={change} state={state} rev={rev}")
    } else if name.ends_with(".session.escalated") {
        let body = str_field(payload, "body_id");
        let code = str_field(payload, "code");
        let urgency = str_field(payload, "urgency");
        let reason = str_field(payload, "reason");
        format!("body={body} code={code} urgency={urgency} reason={reason}")
    } else if name.ends_with(".session.emergency") {
        let body = str_field(payload, "body_id");
        let source = str_field(payload, "source");
        let code = str_field(payload, "code");
        let reason = str_field(payload, "reason");
        format!("body={body} source={source} code={code} reason={reason}")
    } else if name.ends_with(".session.safety_lock_changed") {
        let body = str_field(payload, "body_id");
        let locked = payload
            .get("locked")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let state = str_field(payload, "state");
        let reason = str_field(payload, "reason");
        format!("body={body} locked={locked} state={state} reason={reason}")
    } else if name.ends_with(".registry.changed") {
        let entity = str_field(payload, "entity");
        let id = str_field(payload, "id");
        let action = str_field(payload, "action");
        format!("{entity}={id} action={action}")
    } else {
        serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned())
    };

    format!("{}  {tag}  {detail}", muted(&ts, color))
}

/// Renders one snapshot frame for `om embodied watch`.
#[must_use]
pub fn render_watch_snapshot(
    status: &EmbodiedStatusReport,
    sessions: &SessionListResponse,
    recent_events: &[String],
    color: ColorMode,
) -> String {
    let summary = format!(
        "ns={} bodies={}/{} active={} cerebellums={} rev={}",
        status.control_namespace.as_deref().unwrap_or("-"),
        status.online_body_count,
        status.body_count,
        status.active_session_count,
        status.cerebellum_count,
        status.config_revision,
    );
    let mut out = format!(
        "{}\n{}\n\n{}",
        render_header("Embodied Watch", color),
        muted(&summary, color),
        render_session_list(sessions, color)
    );
    if !recent_events.is_empty() {
        let _ = write!(out, "\n\n{}", accent("Recent Signals", color));
        for line in recent_events {
            let _ = write!(out, "\n  {line}");
        }
    }
    out
}

fn format_session_state_badge(state: SessionState, color: ColorMode) -> String {
    match state {
        SessionState::CerebellumActive | SessionState::BrainToolActive => {
            success_badge(state.as_str(), color)
        }
        SessionState::ReadyIdle => accent(state.as_str(), color),
        SessionState::SafetyLocked | SessionState::PausedByHuman => {
            warning_badge(state.as_str(), color)
        }
        SessionState::EmergencyHold => error_badge(state.as_str(), color),
        SessionState::Detached => muted(state.as_str(), color),
    }
}

fn str_field<'a>(payload: &'a Value, key: &str) -> &'a str {
    payload.get(key).and_then(Value::as_str).unwrap_or("-")
}
