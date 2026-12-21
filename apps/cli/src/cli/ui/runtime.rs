// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal cards and tables for live runtime telemetry, specialist bots, static slots,
//! models, live config, usage billing, event timelines, and binary blobs.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use host::theme::{
    ColorMode, muted, render_header, render_kv_table, render_table, success_badge, warning_badge,
};
use proto::event::{Event, EventKind};
use proto::oracle::ModelSpec;
use proto::runtime::{RuntimeConfigView, StaticSlot};
use proto::skill::{SkillRecord, SkillSummary};
use proto::store::{BlobMeta, BotRecord, BotSummary};
use proto::telemetry::{UsageRecord, UsageSummary};
use proto::time::format_utc_rfc3339;
use proto::{
    ControlServiceSummary, ExtensionConfigSchema, ExtensionConfigTestResult, ExtensionConfigView,
    ExtensionDependencyGraphView, ExtensionDetail, ExtensionId, ExtensionManagement,
    ExtensionManifest, ExtensionPermissions, ExtensionRuntimeState, ExtensionSummary,
    ExtensionTrustStore, PermissionDiff, SignalSummary, SyscallScope, UpcallKind,
};
use sdk::{
    BlobPresignReceipt, BlobSweepReport, CapabilityGroupSummary, CapabilitySnapshot,
    CatalogModelSummary, CatalogProviderSummary, ConnectionTransport, ProbeReport, ProviderDetail,
    ProviderSummary, RouteSummary, StatusSnapshot,
};

use crate::cli::ui::{format_bot_status, format_bytes, format_parts_text, truncate_single_line};
use crate::env::detect_color_mode;

/// Prints the `om status` summary card.
pub fn print_status_card(
    machine_label: &str,
    endpoint: &str,
    transport: Option<ConnectionTransport>,
    snapshot: &StatusSnapshot,
) {
    let mode = detect_color_mode();
    println!(
        "{}",
        render_status_string(machine_label, endpoint, transport, snapshot, mode)
    );
}

/// Renders a formatted status card string (shared by `om status` and REPL `/status`).
#[must_use]
pub fn render_status_string(
    machine_label: &str,
    endpoint: &str,
    transport: Option<ConnectionTransport>,
    snapshot: &StatusSnapshot,
    mode: ColorMode,
) -> String {
    let m = &snapshot.metrics;
    let context_str = if m.foreground_context_limit > 0 {
        format!(
            "{} / {} tokens",
            m.foreground_context_tokens, m.foreground_context_limit
        )
    } else {
        format!("{} tokens", m.foreground_context_tokens)
    };
    let state_str = if m.foreground_busy {
        format!("busy (inbox: {})", m.foreground_inbox_depth)
    } else {
        format!("idle (inbox: {})", m.foreground_inbox_depth)
    };
    let mut rows = vec![
        ("Machine", machine_label.to_owned()),
        ("Endpoint", endpoint.to_owned()),
        (
            "Transport",
            transport
                .map_or("Unknown", |kind| kind.display_label())
                .to_owned(),
        ),
    ];
    if let Some(version) = &snapshot.version {
        rows.push(("Version", format_status_version(version, mode)));
    }
    if let Some(platform) = &snapshot.platform {
        rows.push(("Platform", platform.clone()));
    }
    rows.extend([
        ("Foreground", state_str),
        ("Context", context_str),
        (
            "Sessions",
            format!(
                "{} data · {} extensions · {} signals",
                m.active_data_sessions, m.active_extension_sessions, m.active_signal_sessions
            ),
        ),
        (
            "Bots",
            format!(
                "{} running · {} in roster · {} completed",
                m.active_bots,
                snapshot.bots.len(),
                m.completed_bot_runs_total
            ),
        ),
        (
            "Capabilities",
            format!(
                "{} tools · {} bot groups · {} active leases",
                snapshot.capabilities.len(),
                snapshot.bot_claims.len(),
                m.active_leases
            ),
        ),
        ("Control Services", format_control_services(snapshot)),
        (
            "Models",
            if snapshot.route_aliases.is_empty() {
                format!("{} available", snapshot.models.len())
            } else {
                format!(
                    "{} available · {} routes ({})",
                    snapshot.models.len(),
                    snapshot.route_aliases.len(),
                    snapshot.route_aliases.join(", ")
                )
            },
        ),
        (
            "Inference",
            format!(
                "{} calls ({} errors) · {} in / {} cached / {} out",
                m.infer_calls_total,
                m.infer_errors_total,
                m.input_tokens_total,
                m.cached_read_tokens_total,
                m.output_tokens_total
            ),
        ),
    ]);
    format!(
        "{}\n{}",
        render_header("Status", mode),
        render_kv_table(&rows, mode)
    )
}

fn format_control_services(snapshot: &StatusSnapshot) -> String {
    if snapshot.control_services.is_empty() {
        return "<none>".to_owned();
    }
    snapshot
        .control_services
        .iter()
        .map(|svc| match &svc.owner {
            Some(owner) => format!("{} ({owner})", svc.namespace),
            None => svc.namespace.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_status_version(version: &str, mode: ColorMode) -> String {
    let cli_version = env!("CARGO_PKG_VERSION");
    if version == cli_version {
        format!("v{version}")
    } else {
        format!(
            "v{version} {}",
            warning_badge(&format!("CLI is v{cli_version}"), mode)
        )
    }
}

/// Renders a specialist Bot roster table string (shared by `om bot list` and REPL `/bots`).
#[must_use]
pub fn render_bots_table_string(bots: &[BotSummary], mode: ColorMode) -> String {
    if bots.is_empty() {
        return muted("No specialist bots found.", mode);
    }
    let rows: Vec<Vec<String>> = bots
        .iter()
        .map(|b| {
            let labels_str = if b.labels.is_empty() {
                "-".to_owned()
            } else {
                let joined = b
                    .labels
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                truncate_single_line(&joined, 36)
            };
            vec![
                b.id.to_string(),
                b.name.clone(),
                format_bot_status(b.status).to_owned(),
                labels_str,
                truncate_single_line(b.status_note.as_deref().unwrap_or(&b.role), 72),
            ]
        })
        .collect();
    render_table(
        &["Bot ID", "Name", "Status", "Labels", "Role / Note"],
        &rows,
        &[2, 0, 1, 3],
        mode,
    )
}

/// Prints a detailed specialist Bot record and optional trailing events.
pub fn print_bot_inspect(bot: &BotRecord, events: &[Event]) {
    let mode = detect_color_mode();
    let layers_summary = if bot.policy.layers.is_empty() {
        "unrestricted".to_owned()
    } else {
        bot.policy
            .layers
            .iter()
            .map(|(name, layer)| {
                let mut dims = Vec::new();
                if layer.capabilities.is_some() {
                    dims.push("cap");
                }
                if layer.before_infer_hooks.is_some() {
                    dims.push("hooks");
                }
                if layer.static_slots.is_some() {
                    dims.push("slots");
                }
                if layer.skills.is_some() {
                    dims.push("skills");
                }
                format!("{name}({})", dims.join(","))
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let policy_summary = format!(
        "layers=[{layers_summary}] · in_roster={}",
        bot.policy.in_roster
    );
    let mut rows = vec![("Bot ID", bot.id.to_string())];
    if let Some(owner) = &bot.owner {
        rows.push(("Owner", owner.to_string()));
    }
    rows.extend([
        ("Name", bot.name.clone()),
        ("Status", format_bot_status(bot.status).to_owned()),
        ("Role", bot.role.clone()),
        (
            "Model",
            bot.model
                .clone()
                .unwrap_or_else(|| "<bot_model>".to_owned()),
        ),
        (
            "Reasoning Effort",
            bot.reasoning_effort
                .map_or_else(|| "<bot_reasoning_effort>".to_owned(), |e| e.to_string()),
        ),
        (
            "Labels",
            if bot.labels.is_empty() {
                "<none>".to_owned()
            } else {
                bot.labels
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            },
        ),
        ("Policy", policy_summary),
        (
            "Status Note",
            bot.status_note
                .clone()
                .unwrap_or_else(|| "<none>".to_owned()),
        ),
        (
            "Usage",
            format!(
                "{} calls · {} in / {} out · ${:.4}",
                bot.total_usage.calls,
                bot.total_usage.input_tokens,
                bot.total_usage.output_tokens,
                bot.total_usage.cost_usd
            ),
        ),
    ]);
    println!("{}", render_header("Bot Details", mode));
    println!("{}", render_kv_table(&rows, mode));
    if !events.is_empty() {
        println!("\n{}", render_header("Recent Bot Events", mode));
        print_events_list(events);
    }
}

/// Prints online Control Plane services and declared actions (`om control list`).
pub fn print_control_services_table(services: &[ControlServiceSummary]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Control Plane Services", mode));
    if services.is_empty() {
        println!("{}", muted("No Control Plane services registered.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = services
        .iter()
        .map(|s| {
            let owner = s
                .owner
                .as_ref()
                .map_or_else(|| "host".to_owned(), ToString::to_string);
            let actions = if s.actions.is_empty() {
                "-".to_owned()
            } else {
                let names: Vec<&str> = s.actions.iter().map(|a| a.name.as_str()).collect();
                truncate_single_line(&names.join(", "), 48)
            };
            let iface = s
                .interface
                .as_ref()
                .map_or_else(|| "-".to_owned(), ToString::to_string);
            let desc = s
                .description
                .as_deref()
                .map_or_else(|| "-".to_owned(), |d| truncate_single_line(d, 44));
            vec![s.namespace.clone(), iface, owner, actions, desc]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Namespace", "Interface", "Owner", "Actions", "Description"],
            &rows,
            &[0, 0, 0, 0, 0],
            mode
        )
    );
}

/// Prints detailed action & JSON schema card for one Control Plane service (`om control inspect`).
pub fn print_control_service_detail(svc: &ControlServiceSummary) {
    let mode = detect_color_mode();
    println!(
        "{}",
        render_header(&format!("Control Service · {}", svc.namespace), mode)
    );
    let rows = vec![
        ("Namespace", svc.namespace.clone()),
        (
            "Interface",
            svc.interface
                .as_ref()
                .map_or_else(|| "-".to_owned(), ToString::to_string),
        ),
        (
            "Owner",
            svc.owner
                .as_ref()
                .map_or_else(|| "kernel/host".to_owned(), ToString::to_string),
        ),
        (
            "Description",
            svc.description.clone().unwrap_or_else(|| "-".to_owned()),
        ),
    ];
    println!("{}", render_kv_table(&rows, mode));
    if svc.actions.is_empty() {
        println!(
            "{}",
            muted(
                "No sub-actions declared (invoke top-level op directly).",
                mode
            )
        );
        return;
    }
    let action_rows: Vec<Vec<String>> = svc
        .actions
        .iter()
        .map(|a| {
            let schema_note = a.input_schema.as_ref().map_or_else(
                || "-".to_owned(),
                |s| truncate_single_line(&s.to_string(), 60),
            );
            vec![
                format!("{}.{}", svc.namespace, a.name),
                truncate_single_line(&a.description, 52),
                schema_note,
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Operation", "Description", "Input Schema"],
            &action_rows,
            &[0, 0, 0],
            mode,
        )
    );
}

/// Prints online custom signal specifications (`om signal list`).
pub fn print_signal_specs_table(signals: &[SignalSummary]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Custom Signals", mode));
    if signals.is_empty() {
        println!("{}", muted("No custom signals registered.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = signals
        .iter()
        .map(|s| {
            let owner = s
                .owner
                .as_ref()
                .map_or_else(|| "host".to_owned(), ToString::to_string);
            let contract = s
                .contract
                .as_ref()
                .map_or_else(|| "-".to_owned(), ToString::to_string);
            let desc = if s.description.is_empty() {
                "-".to_owned()
            } else {
                truncate_single_line(&s.description, 60)
            };
            vec![s.name.clone(), contract, owner, desc]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Name", "Contract", "Owner", "Description"],
            &rows,
            &[0, 0, 0, 0],
            mode
        )
    );
}

/// Prints static prompt slots (`Zone 0C` / `Zone B0D`).
pub fn print_slots_table(slots: &[StaticSlot]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Static Prompt Slots", mode));
    if slots.is_empty() {
        println!("{}", muted("No static slots configured.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = slots
        .iter()
        .map(|s| {
            vec![
                s.slot_id.clone(),
                s.exposure.as_str().to_owned(),
                format!("{} B", s.content.len()),
                truncate_single_line(&s.content, 72),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Slot ID", "Exposure", "Size", "Preview"],
            &rows,
            &[0, 0, 1, 0],
            mode
        )
    );
}

/// Prints the cloud-authoritative Skill catalog table (`om skill list`).
pub fn print_skills_table(skills: &[SkillSummary], root_sha256: &str) {
    let mode = detect_color_mode();
    let short_root = root_sha256.get(..19).unwrap_or(root_sha256);
    println!("{}", render_header(&format!("Skills ({short_root})"), mode));
    if skills.is_empty() {
        println!("{}", muted("No skills installed.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = skills
        .iter()
        .map(|s| {
            let source = s
                .source
                .as_ref()
                .map_or_else(|| "cloud".to_owned(), ToString::to_string);
            let digest = s.tree_sha256.get(..19).unwrap_or(&s.tree_sha256).to_owned();
            vec![
                s.name.clone(),
                s.file_count.to_string(),
                format_bytes(s.total_bytes),
                source,
                digest,
                truncate_single_line(&s.description, 64),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Name", "Files", "Size", "Source", "Tree", "Description"],
            &rows,
            &[1, 2, 3, 4, 0],
            mode
        )
    );
}

/// Prints detailed metadata, file manifest, and optional UTF-8 content for one [`SkillRecord`].
pub fn print_skill_inspect(skill: &SkillRecord, content: Option<(&str, &str)>) {
    let mode = detect_color_mode();
    let total_bytes: u64 = skill.files.iter().map(|f| f.size_bytes).sum();
    let source = skill
        .source
        .as_ref()
        .map_or_else(|| "cloud".to_owned(), ToString::to_string);
    let rows = vec![
        ("Name", skill.name.clone()),
        ("Description", skill.description.clone()),
        ("Source", source),
        ("Tree SHA-256", skill.tree_sha256.clone()),
        (
            "Files",
            format!("{} ({})", skill.files.len(), format_bytes(total_bytes)),
        ),
    ];
    println!("{}", render_header("Skill Inspect", mode));
    println!("{}", render_kv_table(&rows, mode));

    let file_rows: Vec<Vec<String>> = skill
        .files
        .iter()
        .map(|f| {
            let mode_str = if f.executable { "0755" } else { "0644" };
            vec![
                f.path.clone(),
                format_bytes(f.size_bytes),
                mode_str.to_owned(),
                f.blob_id
                    .as_str()
                    .get(..19)
                    .unwrap_or(f.blob_id.as_str())
                    .to_owned(),
            ]
        })
        .collect();
    println!("\n{}", render_header("Manifest Files", mode));
    println!(
        "{}",
        render_table(
            &["Path", "Size", "Mode", "Blob"],
            &file_rows,
            &[1, 2, 3],
            mode
        )
    );

    if let Some((path, text)) = content {
        println!("\n{}", render_header(&format!("File: {path}"), mode));
        println!("{text}");
    }
}

/// Prints configured models and logical route aliases exposed by the server's `Oracle`.
pub fn print_models_table(models: &[ModelSpec], route_aliases: &[String]) {
    let mode = detect_color_mode();
    if !route_aliases.is_empty() {
        println!("{}", render_header("Model Route Aliases", mode));
        println!("  {}\n", route_aliases.join(", "));
    }
    println!("{}", render_header("Available Models", mode));
    if models.is_empty() {
        println!("{}", muted("No models reported by server.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = models
        .iter()
        .map(|m| {
            let reasoning = match m.supports_reasoning {
                Some(true) => "yes",
                Some(false) => "no",
                None => "-",
            };
            vec![
                m.id.clone(),
                m.vendor.clone(),
                format!("{}k", m.max_context_tokens / 1000),
                format!("{}k", m.max_output_tokens / 1000),
                reasoning.to_owned(),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Model ID", "Vendor", "Context", "Max Out", "Reasoning"],
            &rows,
            &[2, 3, 4, 1],
            mode
        )
    );
}

/// Prints configured and tombstoned LLM providers (`om model provider list`).
pub fn print_providers_table(providers: &[ProviderSummary]) {
    let mode = detect_color_mode();
    println!("{}", render_header("LLM Providers", mode));
    if providers.is_empty() {
        println!(
            "{}",
            muted(
                "No LLM providers configured. Add one via `om model provider add <id>`.",
                mode
            )
        );
        return;
    }
    let rows: Vec<Vec<String>> = providers
        .iter()
        .map(|p| {
            let status = match (p.enabled, p.overridden) {
                (true, true) => "active (override)".to_owned(),
                (true, false) => "active".to_owned(),
                (false, true) => "disabled (tombstone)".to_owned(),
                (false, false) => "disabled".to_owned(),
            };
            let auth = if p.has_api_key { "key" } else { "none" };
            vec![
                p.id.clone(),
                p.protocol.as_str().to_owned(),
                p.origin.as_str().to_owned(),
                status,
                auth.to_owned(),
                truncate_single_line(&p.base_url, 48),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["ID", "Protocol", "Origin", "Status", "Auth", "Base URL"],
            &rows,
            &[1, 2, 3, 4],
            mode
        )
    );
}

/// Prints detailed non-secret metadata for one provider (`om model provider inspect <id>`).
pub fn print_provider_detail(detail: &ProviderDetail) {
    let mode = detect_color_mode();
    let s = &detail.summary;
    let status = if s.enabled { "enabled" } else { "disabled" };
    let rows = vec![
        ("ID", s.id.clone()),
        ("Protocol", s.protocol.as_str().to_owned()),
        ("Base URL", s.base_url.clone()),
        (
            "Origin",
            if s.overridden {
                format!("{} (overridden)", s.origin)
            } else {
                s.origin.to_string()
            },
        ),
        ("Status", status.to_owned()),
        (
            "API Key",
            if s.has_api_key {
                "configured (redacted)".to_owned()
            } else {
                "<none>".to_owned()
            },
        ),
        (
            "Secret Headers",
            if s.secret_header_keys.is_empty() {
                "<none>".to_owned()
            } else {
                s.secret_header_keys.join(", ")
            },
        ),
        (
            "Catalog Models",
            format!(
                "{} catalog · {} overrides",
                s.catalog_model_count, s.model_override_count
            ),
        ),
    ];
    println!("{}", render_header("Provider Details", mode));
    println!("{}", render_kv_table(&rows, mode));

    if !detail.headers.is_empty() {
        let h_rows: Vec<Vec<String>> = detail
            .headers
            .iter()
            .map(|(k, v)| vec![k.clone(), truncate_single_line(v, 72)])
            .collect();
        println!("\n{}", render_header("Public Headers", mode));
        println!(
            "{}",
            render_table(&["Header", "Value"], &h_rows, &[0], mode)
        );
    }
    if !detail.models.is_empty() {
        let inherited = muted("inherited", mode);
        let m_rows: Vec<Vec<String>> = detail
            .models
            .iter()
            .map(|(id, ov)| {
                vec![
                    id.clone(),
                    ov.max_context_tokens
                        .map_or_else(|| inherited.clone(), |n| format!("{n}")),
                    ov.max_output_tokens
                        .map_or_else(|| inherited.clone(), |n| format!("{n}")),
                    ov.supported_mimes
                        .as_ref()
                        .map_or_else(|| inherited.clone(), |m| m.join(", ")),
                ]
            })
            .collect();
        println!("\n{}", render_header("Model Overrides", mode));
        println!(
            "{}",
            render_table(
                &["Model ID", "Max Context", "Max Output", "Modalities"],
                &m_rows,
                &[1, 2],
                mode
            )
        );
    }
}

/// Prints failover route aliases (`om model route list`).
pub fn print_routes_table(routes: &[RouteSummary]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Model Routes", mode));
    if routes.is_empty() {
        println!("{}", muted("No failover routes configured.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = routes
        .iter()
        .map(|r| {
            let chain = r
                .targets
                .iter()
                .map(|t| format!("{}/{}", t.provider, t.model))
                .collect::<Vec<_>>()
                .join(" -> ");
            let status = if r.enabled {
                if r.overridden {
                    "active (override)"
                } else {
                    "active"
                }
            } else {
                "disabled"
            };
            vec![
                r.alias.clone(),
                r.origin.as_str().to_owned(),
                status.to_owned(),
                truncate_single_line(&chain, 72),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Alias", "Origin", "Status", "Targets"],
            &rows,
            &[1, 2],
            mode
        )
    );
}

/// Prints `models.dev` catalog providers (`om model catalog providers`).
pub fn print_catalog_providers_table(providers: &[CatalogProviderSummary]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Catalog Providers (models.dev)", mode));
    if providers.is_empty() {
        println!("{}", muted("No matching catalog providers found.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = providers
        .iter()
        .map(|p| {
            vec![
                p.id.clone(),
                truncate_single_line(&p.name, 28),
                p.protocol.as_str().to_owned(),
                p.model_count.to_string(),
                if p.configured { "yes" } else { "no" }.to_owned(),
                p.env_vars
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "-".to_owned()),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["ID", "Name", "Protocol", "Models", "Active", "Primary Env"],
            &rows,
            &[2, 3, 4],
            mode
        )
    );
}

/// Prints `models.dev` catalog models for one provider (`om model catalog models <provider>`).
pub fn print_catalog_models_table(provider: &str, models: &[CatalogModelSummary]) {
    let mode = detect_color_mode();
    println!(
        "{}",
        render_header(&format!("Catalog Models: {provider}"), mode)
    );
    if models.is_empty() {
        println!("{}", muted("No matching catalog models found.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = models
        .iter()
        .map(|m| {
            let mut flags = Vec::new();
            if m.supports_tool_call {
                flags.push("tools");
            }
            if m.supports_reasoning {
                flags.push("reasoning");
            }
            if m.deprecated {
                flags.push("deprecated");
            }
            let price = m.pricing.map_or_else(
                || "-".to_owned(),
                |p| format!("${:.2}/${:.2}", p.input, p.output),
            );
            vec![
                m.id.clone(),
                format!("{}k", m.max_context_tokens / 1000),
                format!("{}k", m.max_output_tokens / 1000),
                price,
                flags.join(","),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &[
                "Model ID",
                "Context",
                "Max Out",
                "Price (in/out 1M)",
                "Features"
            ],
            &rows,
            &[1, 2, 3],
            mode
        )
    );
}

/// Prints a connectivity probe report (`om model probe`).
pub fn print_probe_report(report: &ProbeReport) {
    let mode = detect_color_mode();
    let ttft = report
        .ttft_ms
        .map_or_else(|| "-".to_owned(), |ms| format!("{ms} ms"));
    let preview = if report.reply_preview.is_empty() {
        "<empty>".to_owned()
    } else {
        truncate_single_line(&report.reply_preview, 80)
    };
    let rows = vec![
        ("Provider", report.provider.clone()),
        ("Model", report.model.clone()),
        ("TTFT", ttft),
        ("Latency", format!("{} ms", report.latency_ms)),
        ("Reply Preview", preview),
    ];
    println!(
        "{}",
        success_badge("Model connectivity probe succeeded.", mode)
    );
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints structured online capability groups (`om capability list`).
pub fn print_capability_groups_table(snapshot: &CapabilitySnapshot, verbose: bool) {
    let mode = detect_color_mode();
    println!(
        "{}",
        render_header(
            &format!(
                "Capabilities ({} groups · {} tools)",
                snapshot.groups.len(),
                snapshot.capabilities.len()
            ),
            mode
        )
    );
    if snapshot.groups.is_empty() {
        println!("{}", muted("No capability groups currently online.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = snapshot
        .groups
        .iter()
        .map(format_capability_group_row)
        .collect();
    println!(
        "{}",
        render_table(
            &["Group", "Owner", "Exposure", "Tools", "Claim / Summary"],
            &rows,
            &[1, 2, 3],
            mode
        )
    );
    if verbose {
        for group in &snapshot.groups {
            let owner = group
                .owner
                .as_ref()
                .map_or_else(|| "host/kernel".to_owned(), ToString::to_string);
            println!(
                "\n{}",
                render_header(&format!("{} ({owner})", group.name), mode)
            );
            let tool_rows: Vec<Vec<String>> = group
                .entries
                .iter()
                .map(|entry| {
                    let surface = match entry.surface {
                        proto::InvocationSurface::Direct => "direct",
                        proto::InvocationSurface::CliOnly => "cli_only",
                    };
                    vec![
                        entry.name.clone(),
                        surface.to_owned(),
                        entry.effect.kind_name().to_owned(),
                        truncate_single_line(&entry.description, 72),
                    ]
                })
                .collect();
            println!(
                "{}",
                render_table(
                    &["Tool", "Surface", "Effect", "Description"],
                    &tool_rows,
                    &[0, 1, 2],
                    mode
                )
            );
        }
    }
}

fn format_capability_group_row(group: &CapabilityGroupSummary) -> Vec<String> {
    let owner = group
        .owner
        .as_ref()
        .map_or_else(|| "host/kernel".to_owned(), ToString::to_string);
    let exposure = format!("{:?}", group.exposure).to_ascii_lowercase();
    let summary = group
        .claim
        .as_deref()
        .or(group.instructions.as_deref())
        .map_or_else(
            || {
                group
                    .entries
                    .iter()
                    .map(|e| e.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            },
            str::to_owned,
        );
    vec![
        group.name.clone(),
        owner,
        exposure,
        group.entries.len().to_string(),
        truncate_single_line(&summary, 64),
    ]
}

fn format_slot_model(cfg: &RuntimeConfigView, slot: proto::ModelSlot) -> String {
    if let Some(explicit) = cfg.slot_model_override(slot) {
        return explicit.to_owned();
    }
    match slot.fallback_slot() {
        None => cfg.default_model.clone(),
        Some(parent) => format!(
            "<{}> ({})",
            parent.model_config_key(),
            cfg.resolve_slot(slot).0
        ),
    }
}

fn format_slot_effort(cfg: &RuntimeConfigView, slot: proto::ModelSlot) -> String {
    cfg.slot_reasoning_effort(slot)
        .map_or_else(|| "<provider default>".to_owned(), |e| e.to_string())
}

/// Prints the server's live hot-reloadable [`RuntimeConfigView`].
pub fn print_runtime_config_card(cfg: &RuntimeConfigView) {
    let mode = detect_color_mode();
    let rows = vec![
        (
            "Default Model",
            format_slot_model(cfg, proto::ModelSlot::Default),
        ),
        ("Bot Model", format_slot_model(cfg, proto::ModelSlot::Bot)),
        (
            "Utility Model",
            format_slot_model(cfg, proto::ModelSlot::Utility),
        ),
        (
            "Arbiter Model",
            format_slot_model(cfg, proto::ModelSlot::Arbiter),
        ),
        (
            "Default Reasoning",
            format_slot_effort(cfg, proto::ModelSlot::Default),
        ),
        (
            "Bot Reasoning",
            format_slot_effort(cfg, proto::ModelSlot::Bot),
        ),
        (
            "Utility Reasoning",
            format_slot_effort(cfg, proto::ModelSlot::Utility),
        ),
        (
            "Arbiter Reasoning",
            format_slot_effort(cfg, proto::ModelSlot::Arbiter),
        ),
        ("Static Slots", cfg.static_slots.len().to_string()),
        (
            "Capability Idle Timeout",
            format!("{} ms", cfg.capability_idle_timeout_ms),
        ),
        (
            "Stuck Thresholds",
            format!(
                "warn={} · abort={}",
                cfg.stuck_warn_threshold, cfg.stuck_abort_threshold
            ),
        ),
        (
            "Compaction Watermark",
            format!(
                "foreground={}% · bot={}%",
                cfg.foreground_compaction_watermark_pct, cfg.bot_compaction_watermark_pct
            ),
        ),
        (
            "Foreground Concurrency",
            format!(
                "max={} · retries={} · θ_arr={:.2} · θ_val={:.2}",
                cfg.foreground_concurrency.max_concurrent_trajectories,
                cfg.foreground_concurrency.max_rebase_retries,
                cfg.foreground_concurrency.arrival_conflict_threshold,
                cfg.foreground_concurrency.validation_conflict_threshold
            ),
        ),
        ("Bot Max Hops", cfg.bot_max_hops.to_string()),
        ("Control Max Hops", cfg.control_max_hops.to_string()),
        ("Signal Max Hops", cfg.signal_max_hops.to_string()),
        (
            "Signal Emit Rate",
            if cfg.signal_max_emits_per_minute == 0 {
                "unlimited".to_owned()
            } else {
                format!("{}/min", cfg.signal_max_emits_per_minute)
            },
        ),
        (
            "Ephemeral Blob TTL",
            format!("{} ms", cfg.ephemeral_blob_ttl_ms),
        ),
        (
            "Media Cold Prune",
            if cfg.media_cache_ttl_ms == 0 {
                "disabled".to_owned()
            } else {
                format!(
                    "ttl={} ms · keep_turns={}",
                    cfg.media_cache_ttl_ms, cfg.media_keep_recent_turns
                )
            },
        ),
        (
            "Extension Inference",
            format_ext_inference_guardrails(&cfg.extension_inference),
        ),
    ];
    println!("{}", render_header("Live Runtime Config", mode));
    println!("{}", render_kv_table(&rows, mode));
}

/// Renders a usage summary string (shared by `om usage` and REPL `/usage`).
#[must_use]
pub fn render_usage_summary_string(summary: &UsageSummary, mode: ColorMode) -> String {
    let rows = vec![
        ("Calls", summary.calls.to_string()),
        ("Input Tokens", summary.input_tokens.to_string()),
        ("Cached Read", summary.cached_read_tokens.to_string()),
        ("Cached Write", summary.cached_write_tokens.to_string()),
        ("Output Tokens", summary.output_tokens.to_string()),
        ("Reasoning Tokens", summary.reasoning_tokens.to_string()),
        ("Estimated Cost", format!("${:.4}", summary.cost_usd)),
    ];
    format!(
        "{}\n{}",
        render_header("Usage Summary", mode),
        render_kv_table(&rows, mode)
    )
}

/// Prints per-call usage records table.
pub fn print_usage_records_table(records: &[UsageRecord]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Usage Records", mode));
    if records.is_empty() {
        println!("{}", muted("No usage records found.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = records
        .iter()
        .map(|r| {
            vec![
                r.caller.clone(),
                format!("{}/{}", r.usage.vendor, r.usage.model),
                format!(
                    "{}/{} (+{} cached)",
                    r.usage.input_tokens, r.usage.output_tokens, r.usage.cached_read_tokens
                ),
                format!("{} ms", r.usage.latency_ms),
                format!("${:.4}", r.usage.sanitized_cost_usd()),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Caller", "Model", "Tokens (in/out)", "Latency", "Cost"],
            &rows,
            &[3, 4, 0],
            mode
        )
    );
}

/// Prints a chronological list of persisted [`Event`] records.
pub fn print_events_list(events: &[Event]) {
    let mode = detect_color_mode();
    if events.is_empty() {
        println!("{}", muted("No events found.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = events
        .iter()
        .map(|ev| {
            let (kind_label, preview) = match &ev.kind {
                EventKind::User { parts } => ("user".to_owned(), format_parts_text(parts)),
                EventKind::Assistant(turn) => {
                    let mut buf = format_parts_text(&turn.parts);
                    if !turn.calls.is_empty() {
                        let names: Vec<&str> = turn.calls.iter().map(|c| c.name.as_str()).collect();
                        if !buf.is_empty() {
                            buf.push(' ');
                        }
                        let _ = write!(buf, "[calls: {}]", names.join(", "));
                    }
                    ("assistant".to_owned(), buf)
                }
                EventKind::CapabilityResult {
                    call_id,
                    parts,
                    is_error,
                } => {
                    let tag = if *is_error { "tool_err" } else { "tool_ok" };
                    (format!("{tag}:{call_id}"), format_parts_text(parts))
                }
            };
            let preview = match ev.reply_to {
                Some(ref_id) if !preview.is_empty() => format!("↩ #{ref_id} {preview}"),
                Some(ref_id) => format!("↩ #{ref_id}"),
                None => preview,
            };
            vec![
                format!("#{}", ev.id),
                kind_label,
                ev.source
                    .as_ref()
                    .map_or_else(|| "-".to_owned(), |s| s.id.to_string()),
                truncate_single_line(&preview, 96),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["ID", "Kind", "Source", "Content"],
            &rows,
            &[0, 1, 2],
            mode
        )
    );
}

/// Prints metadata for a binary blob (`om blob head`).
pub fn print_blob_meta_card(meta: &BlobMeta) {
    let mode = detect_color_mode();
    let rows = vec![
        ("Blob ID", meta.id.to_string()),
        ("MIME Type", meta.mime.clone()),
        (
            "Filename",
            meta.name.clone().unwrap_or_else(|| "<unnamed>".to_owned()),
        ),
        ("Size", format_bytes(meta.size_bytes)),
        ("Pinned", if meta.pinned { "yes" } else { "no" }.to_owned()),
    ];
    println!("{}", render_header("Blob Metadata", mode));
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints a short-lived presigned blob download URL card (`om blob presign`).
pub fn print_blob_presign_card(receipt: &BlobPresignReceipt, full_url: &str) {
    let mode = detect_color_mode();
    println!("{}", render_header("Presigned Blob Download URL", mode));
    let rows = vec![
        ("Blob ID", receipt.id.to_string()),
        ("URL", full_url.to_owned()),
        ("Path", receipt.url_path.clone()),
        (
            "Disposition",
            format!("{:?}", receipt.disposition).to_ascii_lowercase(),
        ),
        ("Expires", format_utc_rfc3339(receipt.expires_at_ms)),
    ];
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints a blob sweep report (`om blob sweep`).
pub fn print_blob_sweep_report(report: BlobSweepReport) {
    let mode = detect_color_mode();
    println!(
        "{}",
        success_badge(
            &format!("Swept {} expired ephemeral blob(s).", report.removed),
            mode
        )
    );
}

/// Prints the `om ext list` summary table (covering both supervised and external/remote extensions).
pub fn print_extensions_table(extensions: &[ExtensionSummary]) {
    let mode = detect_color_mode();
    if extensions.is_empty() {
        println!("{}", muted("No extensions registered.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = extensions
        .iter()
        .map(|e| {
            let (mgmt_mode, state_label, pid_label) = match &e.management {
                ExtensionManagement::Supervised {
                    state,
                    pid,
                    missing_config,
                    missing_dependencies,
                    ..
                } => {
                    let state_str = if *state == ExtensionRuntimeState::NeedsConfig
                        && !missing_config.is_empty()
                    {
                        format!(
                            "{} ({})",
                            state.as_str(),
                            truncate_single_line(&missing_config.join(","), 24)
                        )
                    } else if *state == ExtensionRuntimeState::NeedsDependencies
                        && !missing_dependencies.is_empty()
                    {
                        let missing = missing_dependencies
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(",");
                        format!(
                            "{} ({})",
                            state.as_str(),
                            truncate_single_line(&missing, 24)
                        )
                    } else {
                        state.as_str().to_owned()
                    };
                    (
                        "supervised",
                        state_str,
                        pid.map_or_else(|| "-".to_owned(), |p| p.to_string()),
                    )
                }
                ExtensionManagement::External { .. } => (
                    "external",
                    if e.connected { "online" } else { "offline" }.to_owned(),
                    "-".to_owned(),
                ),
            };
            let interfaces = if e.interfaces.is_empty() {
                "-".to_owned()
            } else {
                let joined = e
                    .interfaces
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                truncate_single_line(&joined, 28)
            };
            vec![
                e.id.to_string(),
                e.package
                    .as_ref()
                    .map_or_else(|| "-".to_owned(), ToString::to_string),
                mgmt_mode.to_owned(),
                state_label,
                interfaces,
                e.version.clone().unwrap_or_else(|| "-".to_owned()),
                format_upcalls_brief(&e.permissions.upcalls),
                pid_label,
            ]
        })
        .collect();
    println!(
        "{}",
        render_header(&format!("Extensions ({})", extensions.len()), mode)
    );
    println!(
        "{}",
        render_table(
            &[
                "ID",
                "Package",
                "Mode",
                "State",
                "Interfaces",
                "Version",
                "Upcalls",
                "PID"
            ],
            &rows,
            &[0, 0, 1, 2, 3, 4, 6],
            mode,
        )
    );
}

/// Prints the `om ext inspect <id>` diagnostic card and optional `stderr` tail.
#[allow(clippy::too_many_lines)]
pub fn print_extension_detail(detail: &ExtensionDetail) {
    let mode = detect_color_mode();
    let s = &detail.summary;
    let mgmt_mode = if s.is_supervised() {
        "supervised"
    } else {
        "external"
    };
    let mut rows = vec![
        ("ID", s.id.to_string()),
        (
            "Package",
            s.package
                .as_ref()
                .map_or_else(|| "-".to_owned(), ToString::to_string),
        ),
        ("Mode", mgmt_mode.to_owned()),
        (
            "Name",
            s.name.clone().unwrap_or_else(|| "<unnamed>".to_owned()),
        ),
        (
            "Version",
            s.version.clone().unwrap_or_else(|| "-".to_owned()),
        ),
    ];
    if let Some(api_level) = s.api_level {
        rows.push(("API Level", api_level.to_string()));
    }
    if let Some(platform) = &s.platform {
        rows.push(("Platform", platform.clone()));
    }
    rows.extend([
        (
            "Connected",
            if s.connected { "yes" } else { "no" }.to_owned(),
        ),
        (
            "Session Epoch",
            s.epoch.map_or_else(|| "-".to_owned(), |e| e.to_string()),
        ),
    ]);
    if let Some(last_seen_at) = s.last_seen_at {
        rows.push(("Last Seen", proto::time::format_utc_rfc3339(last_seen_at)));
    }
    if !s.control_namespaces.is_empty() {
        rows.push(("Control Namespaces", s.control_namespaces.join(", ")));
    }
    if !s.interfaces.is_empty() {
        rows.push((
            "Interfaces",
            s.interfaces
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !s.signal_contracts.is_empty() {
        rows.push((
            "Signal Contracts",
            s.signal_contracts
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !s.provides.is_empty() {
        rows.push((
            "Provides",
            s.provides
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !s.requires.is_empty() {
        rows.push((
            "Requires",
            s.requires
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }

    let (config_revision, last_error) = append_extension_management_rows(&mut rows, &s.management);

    let pass_env: &[String] = if let Some(m) = &detail.manifest {
        rows.push(("Command", format_runtime_command(&m.runtime)));
        if let Some(desc) = m
            .extension
            .description
            .as_deref()
            .or(s.description.as_deref())
        {
            rows.push(("Description", desc.to_owned()));
        }
        if let Some(cli_summary) = format_runtime_cli(&s.id, &m.runtime) {
            rows.push(("Companion CLI", cli_summary));
        }
        if !m.runtime.targets.is_empty() {
            let keys: Vec<&str> = m.runtime.targets.keys().map(String::as_str).collect();
            rows.push(("Targets", keys.join(", ")));
        }
        if !m.config.fields.is_empty() || config_revision > 0 {
            rows.push((
                "Config",
                format_config_schema_summary(&m.config, Some(config_revision)),
            ));
        }
        m.runtime.pass_env.as_slice()
    } else {
        if let Some(desc) = s.description.as_deref() {
            rows.push(("Description", desc.to_owned()));
        }
        &[]
    };
    append_permission_rows(&mut rows, &s.permissions, pass_env);
    if let Some(err) = last_error {
        rows.push(("Last Error", err.to_owned()));
    }

    println!("{}", render_header(&format!("Extension · {}", s.id), mode));
    println!("{}", render_kv_table(&rows, mode));

    if !detail.stderr_tail.is_empty() {
        println!("\n{}", render_header("Recent stderr", mode));
        for line in &detail.stderr_tail {
            println!("  {}", muted(line, mode));
        }
    }
}

fn append_extension_management_rows<'a>(
    rows: &mut Vec<(&'static str, String)>,
    management: &'a ExtensionManagement,
) -> (u64, Option<&'a str>) {
    match management {
        ExtensionManagement::Supervised {
            enabled,
            state,
            pid,
            restarts,
            config_revision,
            missing_config,
            missing_dependencies,
            rollback_available,
            last_error,
        } => {
            rows.extend([
                ("State", state.as_str().to_owned()),
                ("Enabled", enabled.to_string()),
                ("PID", pid.map_or_else(|| "-".to_owned(), |p| p.to_string())),
                ("Restarts", restarts.to_string()),
                (
                    "Rollback Snapshot",
                    if *rollback_available {
                        "available (.last-good)".to_owned()
                    } else {
                        "none".to_owned()
                    },
                ),
            ]);
            if !missing_config.is_empty() {
                rows.push(("Missing Config", missing_config.join(", ")));
            }
            if !missing_dependencies.is_empty() {
                rows.push((
                    "Missing Dependencies",
                    missing_dependencies
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                ));
            }
            (*config_revision, last_error.as_deref())
        }
        ExtensionManagement::External {
            persisted,
            token_ids,
        } => {
            rows.push(("Persisted Token", persisted.to_string()));
            if !token_ids.is_empty() {
                rows.push(("Tokens", token_ids.join(", ")));
            }
            (0, None)
        }
    }
}

/// Prints a least-privilege permission audit card for an extension manifest prior to install.
pub fn print_extension_permissions_card(manifest: &ExtensionManifest, instance_id: &ExtensionId) {
    let mode = detect_color_mode();
    println!(
        "{}",
        render_extension_permissions_card(manifest, instance_id, mode)
    );
}

/// Renders a least-privilege permission audit card string for `manifest` (pure testable helper).
#[must_use]
pub fn render_extension_permissions_card(
    manifest: &ExtensionManifest,
    instance_id: &ExtensionId,
    mode: ColorMode,
) -> String {
    let perms = manifest
        .bind_permissions(instance_id)
        .unwrap_or_else(|_| ExtensionPermissions::minimal(instance_id.clone()));
    let mut rows = vec![
        ("Package", manifest.extension.package.to_string()),
        ("Instance ID", instance_id.to_string()),
        ("Version", manifest.extension.version.clone()),
        (
            "Protocol",
            format!(
                "{} (api_level={})",
                manifest.extension.protocol, manifest.extension.api_level
            ),
        ),
        ("Command", format_runtime_command(&manifest.runtime)),
    ];
    if let Some(name) = &manifest.extension.name {
        rows.push(("Name", name.clone()));
    }
    if let Some(desc) = &manifest.extension.description {
        rows.push(("Description", desc.clone()));
    }
    if !manifest.contracts.provides.is_empty() {
        rows.push((
            "Provides",
            manifest
                .contracts
                .provides
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !manifest.contracts.requires.is_empty() {
        rows.push((
            "Requires",
            manifest
                .contracts
                .requires
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !manifest.runtime.targets.is_empty() {
        let keys: Vec<&str> = manifest
            .runtime
            .targets
            .keys()
            .map(String::as_str)
            .collect();
        rows.push(("Targets", keys.join(", ")));
    }
    rows.push((
        "Companion CLI",
        format_runtime_cli(instance_id, &manifest.runtime).unwrap_or_else(|| "none".to_owned()),
    ));
    if !manifest.config.fields.is_empty() {
        rows.push((
            "Config",
            format_config_schema_summary(&manifest.config, None),
        ));
    }
    append_permission_rows(&mut rows, &perms, &manifest.runtime.pass_env);

    format!(
        "{}\n{}",
        render_header("Extension Permission Audit", mode),
        render_kv_table(&rows, mode)
    )
}

/// Prints matching static `registry.json` extensions for `om ext search`.
pub fn print_registry_search_table(entries: &[&proto::RegistryExtensionEntry]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Extension Registry", mode));
    if entries.is_empty() {
        println!(
            "{}",
            muted("No matching extensions found in registry.", mode)
        );
        return;
    }
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| {
            let platforms: Vec<&str> = entry.bundles.keys().map(String::as_str).collect();
            let provides = if entry.contracts.provides.is_empty() {
                "-".to_owned()
            } else {
                truncate_single_line(
                    &entry
                        .contracts
                        .provides
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                    28,
                )
            };
            vec![
                entry.package.to_string(),
                entry.version.clone(),
                provides,
                truncate_single_line(entry.description.as_deref().unwrap_or("-"), 42),
                platforms.join(", "),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Package", "Version", "Provides", "Description", "Platforms"],
            &rows,
            &[2, 3, 4],
            mode
        )
    );
}

/// Prints the pre-install permission audit card for a static `registry.json` entry.
pub fn print_registry_permissions_card(
    entry: &proto::RegistryExtensionEntry,
    instance_id: &ExtensionId,
    server_platform: &str,
    bundle_url: &str,
) {
    let mode = detect_color_mode();
    let perms = entry
        .permissions
        .bind_permissions(instance_id)
        .unwrap_or_else(|_| ExtensionPermissions::minimal(instance_id.clone()));
    let mut rows = vec![
        ("Package", entry.package.to_string()),
        ("Instance ID", instance_id.to_string()),
        ("Version", entry.version.clone()),
        ("API Level", entry.api_level.to_string()),
        ("Server Platform", server_platform.to_owned()),
        ("Bundle URL", truncate_single_line(bundle_url, 68)),
    ];
    if let Some(desc) = &entry.description {
        rows.push(("Description", truncate_single_line(desc, 68)));
    }
    if !entry.contracts.provides.is_empty() {
        rows.push((
            "Provides",
            entry
                .contracts
                .provides
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !entry.contracts.requires.is_empty() {
        rows.push((
            "Requires",
            entry
                .contracts
                .requires
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    let local_platform = proto::current_platform_target();
    let cli_label = if entry.cli.contains_key(&local_platform) {
        format!("om-{instance_id} ({local_platform})")
    } else {
        "none".to_owned()
    };
    rows.push(("Companion CLI", cli_label));
    append_permission_rows(&mut rows, &perms, &[]);
    println!("{}", render_header("Extension Permission Audit", mode));
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints an explicit permission escalation diff card before upgrading an extension.
#[allow(clippy::too_many_lines)]
pub fn print_permission_diff_card(
    id: &ExtensionId,
    from_version: &str,
    to_version: &str,
    diff: &PermissionDiff,
    manifest_sha256: &str,
) {
    let mode = detect_color_mode();
    println!(
        "{}",
        warning_badge(
            &format!(
                "Upgrade of '{id}' (v{from_version} -> v{to_version}) requests elevated permissions!"
            ),
            mode
        )
    );
    let mut rows = vec![
        ("Extension ID", id.to_string()),
        (
            "Version Change",
            format!("v{from_version} -> v{to_version}"),
        ),
        ("Manifest SHA-256", manifest_sha256.to_owned()),
        ("Escalations", diff.escalation_summary().join("; ")),
    ];
    if !diff.added_upcalls.is_empty() {
        rows.push((
            "+ Upcalls",
            diff.added_upcalls
                .iter()
                .map(|u| u.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !diff.added_syscalls.is_empty() {
        rows.push((
            "+ Syscalls",
            diff.added_syscalls
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !diff.added_hook_points.is_empty() {
        rows.push((
            "+ Hook Points",
            diff.added_hook_points
                .iter()
                .map(|h| h.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !diff.added_control_provide.is_empty() {
        rows.push((
            "+ Control Provide",
            diff.added_control_provide
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !diff.added_control_call.is_empty() {
        rows.push((
            "+ Control Call",
            diff.added_control_call
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !diff.added_control_call_interfaces.is_empty() {
        rows.push((
            "+ Control Interfaces",
            diff.added_control_call_interfaces
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !diff.added_signal_emit.is_empty() {
        rows.push((
            "+ Signal Emit",
            diff.added_signal_emit
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if diff.inference_models_unrestricted {
        rows.push((
            "+ Inference Models",
            "UNRESTRICTED (removed model allowlist)".to_owned(),
        ));
    } else if !diff.added_inference_models.is_empty() {
        rows.push((
            "+ Inference Models",
            diff.added_inference_models
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !diff.added_pass_env.is_empty() {
        rows.push((
            "+ Pass Env",
            diff.added_pass_env
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    println!("{}", render_header("Permission Escalation Diff", mode));
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints the live extension dependency graph & topological boot order (`om ext tree`).
pub fn print_extension_graph(view: &ExtensionDependencyGraphView) {
    let mode = detect_color_mode();
    println!("{}", render_header("Extension Dependency Graph", mode));
    if view.nodes.is_empty() {
        println!("{}", muted("No extensions registered.", mode));
        return;
    }
    if let Some(cycle) = &view.cycle {
        let path = cycle
            .iter()
            .map(ExtensionId::as_str)
            .collect::<Vec<_>>()
            .join(" -> ");
        println!(
            "{}",
            warning_badge(&format!("Dependency cycle detected: {path}"), mode)
        );
    } else if !view.boot_order.is_empty() {
        let order = view
            .boot_order
            .iter()
            .map(ExtensionId::as_str)
            .collect::<Vec<_>>()
            .join(" -> ");
        println!("  Boot order: {order}\n");
    }

    let rows: Vec<Vec<String>> = view
        .nodes
        .iter()
        .map(|node| {
            let status = if !node.enabled {
                "disabled"
            } else if node.running {
                "running"
            } else {
                "stopped/waiting"
            };
            let provides = if node.provides.is_empty() {
                "-".to_owned()
            } else {
                node.provides
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let deps: Vec<String> = view
                .edges
                .iter()
                .filter(|e| e.from == node.id)
                .map(|e| {
                    if e.optional {
                        format!("{} (opt -> {})", e.contract, e.to)
                    } else {
                        format!("{} -> {}", e.contract, e.to)
                    }
                })
                .collect();
            let missing = view.missing_requires.get(&node.id).map_or_default(|list| {
                list.iter()
                    .map(|c| format!("MISSING {c}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            });
            let requires_col = match (deps.is_empty(), missing.is_empty()) {
                (true, true) => "-".to_owned(),
                (false, true) => deps.join(", "),
                (true, false) => missing,
                (false, false) => format!("{}; {missing}", deps.join(", ")),
            };
            vec![
                node.id.to_string(),
                node.package
                    .as_ref()
                    .map_or_else(|| "external".to_owned(), ToString::to_string),
                status.to_owned(),
                truncate_single_line(&provides, 34),
                truncate_single_line(&requires_col, 48),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["ID", "Package", "State", "Provides", "Dependencies"],
            &rows,
            &[0, 1, 2],
            mode
        )
    );
}

/// Prints trusted Ed25519 keys and persisted registry sequence watermarks (`om ext trust list`).
pub fn print_trust_store(store: &ExtensionTrustStore) {
    let mode = detect_color_mode();
    println!("{}", render_header("Extension Trust Ring", mode));
    if store.keys.is_empty() {
        println!(
            "{}",
            muted(
                "No trusted Ed25519 keys configured. Add one via `om ext trust add`.",
                mode
            )
        );
    } else {
        let rows: Vec<Vec<String>> = store
            .keys
            .iter()
            .map(|k| {
                let pubs: Vec<&str> = k.publishers.iter().map(String::as_str).collect();
                let short_pk = k.public_key.get(..16).unwrap_or(&k.public_key);
                vec![
                    k.key_id.clone(),
                    format!("{:?}", k.role).to_ascii_lowercase(),
                    pubs.join(", "),
                    format!("{short_pk}..."),
                    k.label.clone().unwrap_or_else(|| "-".to_owned()),
                ]
            })
            .collect();
        println!(
            "{}",
            render_table(
                &["Key ID", "Role", "Publishers", "Public Key", "Label"],
                &rows,
                &[0, 1, 2],
                mode
            )
        );
    }
    if !store.registry_watermarks.is_empty() {
        println!("\n{}", render_header("Registry Watermarks", mode));
        let wm_rows: Vec<Vec<String>> = store
            .registry_watermarks
            .iter()
            .map(|(url, seq)| vec![truncate_single_line(url, 64), seq.to_string()])
            .collect();
        println!(
            "{}",
            render_table(&["Registry URL", "Min Sequence"], &wm_rows, &[1], mode)
        );
    }
}

fn append_permission_rows(
    rows: &mut Vec<(&'static str, String)>,
    perms: &ExtensionPermissions,
    pass_env: &[String],
) {
    rows.push(("Upcalls", format_upcalls_brief(&perms.upcalls)));
    if !perms.hook_points.is_empty() {
        let hooks: Vec<&str> = perms.hook_points.iter().map(|hp| hp.as_str()).collect();
        rows.push(("Hook Points", hooks.join(", ")));
    }
    if !perms.control_provide.is_empty() {
        let namespaces: Vec<&str> = perms.control_provide.iter().map(String::as_str).collect();
        rows.push(("Control Provide", namespaces.join(", ")));
    }
    if !perms.control_call.is_empty() {
        let mut calls: Vec<String> = perms
            .control_call
            .iter()
            .map(|c| {
                if c == "*" {
                    "* (ALL non-core extension RPCs)".to_owned()
                } else {
                    c.clone()
                }
            })
            .collect();
        calls.sort();
        rows.push(("Control Call", calls.join(", ")));
    }
    if !perms.control_call_interfaces.is_empty() {
        let ifaces: Vec<&str> = perms
            .control_call_interfaces
            .iter()
            .map(String::as_str)
            .collect();
        rows.push(("Control Interfaces", ifaces.join(", ")));
    }
    if !perms.signal_emit.is_empty() {
        let namespaces: Vec<&str> = perms.signal_emit.iter().map(String::as_str).collect();
        rows.push(("Signal Emit", namespaces.join(", ")));
    }
    let syscalls = if perms.syscalls.is_empty() {
        "-".to_owned()
    } else {
        perms
            .syscalls
            .iter()
            .map(|scope| scope.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    rows.push(("Syscalls", syscalls));
    if perms.allows_syscall(SyscallScope::Inference) {
        let models = if perms.inference_models.is_empty() {
            "any (explicit slot or model)".to_owned()
        } else {
            let list: Vec<&str> = perms.inference_models.iter().map(String::as_str).collect();
            list.join(", ")
        };
        rows.push(("Inference Models", models));
    }
    if !pass_env.is_empty() {
        rows.push(("Pass Env", pass_env.join(", ")));
    }
    let mut risks = Vec::new();
    if perms.allows_syscall(SyscallScope::BotControl) {
        risks.push("bot_control (spawn/message/stop/close any Bot)");
    }
    if perms.allows_syscall(SyscallScope::TimelineRead) {
        risks.push("timeline_read (read private transcripts & live stream deltas)");
    }
    if perms.allows_syscall(SyscallScope::TimelineAppend) {
        risks.push("timeline_append (append passive events onto own channels and Foreground tape)");
    }
    if perms.allows_syscall(SyscallScope::IdentitySign) {
        risks.push("identity_sign (sign payloads with MachineId Ed25519 key)");
    }
    if perms.allows_syscall(SyscallScope::CapabilityInvoke) {
        risks.push("capability_invoke (invoke Bot-mounted capabilities via CLI bridge)");
    }
    if perms.control_call.iter().any(|p| p == "*") {
        risks.push("control_call=* (invoke any mounted extension Control RPC)");
    }
    if !risks.is_empty() {
        rows.push((
            "Risk Notice",
            format!("HIGH PRIVILEGE: {}", risks.join("; ")),
        ));
    }
}

fn format_ext_inference_guardrails(g: &proto::runtime::ExtensionInferenceGuardrails) -> String {
    let limit = |n: u64| {
        if n == 0 {
            "unlimited".to_owned()
        } else {
            n.to_string()
        }
    };
    let mut parts = vec![
        format!("max_out={}", limit(u64::from(g.max_output_tokens))),
        format!("conc={}", limit(g.max_concurrency as u64)),
        format!("rpm={}", limit(u64::from(g.max_requests_per_minute))),
        format!("tpm={}", limit(g.max_tokens_per_minute)),
    ];
    if let Some(tok) = g.max_daily_tokens {
        parts.push(format!("daily_tok={tok}"));
    }
    if let Some(usd) = g.max_daily_cost_usd {
        parts.push(format!("daily_usd=${usd:.2}"));
    }
    parts.join(" · ")
}

fn format_runtime_command(runtime: &proto::extension::ExtensionRuntimeSection) -> String {
    let current = proto::current_platform_target();
    if let Ok((cmd, args)) = runtime.resolve_server_command(&current) {
        return format_command_line(cmd, args);
    }
    if let Some(cmd) = runtime.command.as_deref() {
        return format_command_line(cmd, &runtime.args);
    }
    runtime
        .targets
        .iter()
        .find_map(|(platform, t)| {
            t.command.as_deref().map(|cmd| {
                let args = t.args.as_deref().unwrap_or(runtime.args.as_slice());
                format!("{} [{platform}]", format_command_line(cmd, args))
            })
        })
        .unwrap_or_else(|| "-".to_owned())
}

fn format_runtime_cli(
    id: &proto::ExtensionId,
    runtime: &proto::extension::ExtensionRuntimeSection,
) -> Option<String> {
    let current = proto::current_platform_target();
    if let Some(rel) = runtime.resolve_cli_command(&current) {
        return Some(format!("om-{id} ({rel})"));
    }
    runtime.targets.iter().find_map(|(platform, t)| {
        t.cli_command
            .as_deref()
            .map(|rel| format!("om-{id} ({rel}) [{platform}]"))
    })
}

fn format_command_line(command: &str, args: &[String]) -> String {
    if args.is_empty() {
        command.to_owned()
    } else {
        format!("{command} {}", args.join(" "))
    }
}

/// Prints the redacted declarative configuration table for `om ext config <id> show`.
pub fn print_extension_config_view(view: &ExtensionConfigView) {
    let mode = detect_color_mode();
    let mut subtitle = format!(
        "rev {} · schema v{} · reload={}",
        view.revision,
        view.schema_version,
        view.schema.reload.as_str()
    );
    if let Some(action) = &view.schema.test_action {
        let _ = write!(subtitle, " · test={action}");
    }
    println!(
        "{}",
        render_header(
            &format!("Extension Config · {} ({subtitle})", view.extension_id),
            mode
        )
    );

    if view.schema.fields.is_empty() {
        println!(
            "{}",
            muted("This extension does not declare any [config] fields.", mode)
        );
    } else {
        let set_secret_keys: BTreeSet<String> = view
            .secrets
            .iter()
            .filter(|(_, st)| st.is_set)
            .map(|(k, _)| k.clone())
            .collect();
        let eval = view.schema.evaluate(&view.values, &set_secret_keys);
        let rows: Vec<Vec<String>> = view
            .schema
            .fields
            .iter()
            .map(|field| {
                let visible = eval.visible_fields.contains(&field.key);
                let key_label = if field.deprecated {
                    format!("{} [deprecated]", field.key)
                } else {
                    field.key.clone()
                };
                let type_label = if field.secret {
                    format!("{} (secret)", field.field_type.as_str())
                } else {
                    field.field_type.as_str().to_owned()
                };
                let value_label = format_config_field_value(field, view, visible);
                let status_label = format_config_field_status(field, view, visible);
                let desc_label = format_config_field_description(field);
                vec![key_label, type_label, value_label, status_label, desc_label]
            })
            .collect();
        println!(
            "{}",
            render_table(
                &["Key", "Type", "Value", "Status", "Description"],
                &rows,
                &[0, 1, 3],
                mode
            )
        );
    }

    if !view.missing_required.is_empty() {
        println!(
            "\n{}",
            warning_badge(
                &format!(
                    "Missing required config field(s): {} — run `om ext config {}` to configure.",
                    view.missing_required.join(", "),
                    view.extension_id
                ),
                mode
            )
        );
    }
    if !view.unknown_stored_keys.is_empty() {
        println!(
            "{}",
            warning_badge(
                &format!(
                    "Legacy unknown stored key(s): {} — prune with `om ext config {} unset {}`.",
                    view.unknown_stored_keys.join(", "),
                    view.extension_id,
                    view.unknown_stored_keys.join(" ")
                ),
                mode
            )
        );
    }
}

/// Prints the connectivity probe report for `om ext config <id> test`.
pub fn print_extension_config_test_result(id: &str, report: &ExtensionConfigTestResult) {
    let mode = detect_color_mode();
    if report.ok {
        println!(
            "{}",
            success_badge(
                &format!("Extension '{id}' configuration test passed."),
                mode
            )
        );
    } else {
        println!(
            "{}",
            warning_badge(
                &format!("Extension '{id}' configuration test failed."),
                mode
            )
        );
    }
    let mut rows = vec![
        ("Extension", id.to_owned()),
        ("Result", if report.ok { "ok" } else { "failed" }.to_owned()),
        ("Latency", format!("{} ms", report.latency_ms)),
        ("Message", report.message.clone()),
    ];
    if let Some(details) = &report.details {
        rows.push(("Details", truncate_single_line(&details.to_string(), 120)));
    }
    println!("{}", render_kv_table(&rows, mode));
}

fn format_config_schema_summary(schema: &ExtensionConfigSchema, revision: Option<u64>) -> String {
    let total = schema.fields.len();
    let secrets = schema.fields.iter().filter(|f| f.secret).count();
    let mut parts = vec![if secrets > 0 {
        format!("{total} field(s) ({secrets} secret)")
    } else {
        format!("{total} field(s)")
    }];
    if let Some(rev) = revision {
        parts.push(format!("rev {rev}"));
    }
    parts.push(format!("reload={}", schema.reload.as_str()));
    if let Some(action) = &schema.test_action {
        parts.push(format!("test={action}"));
    }
    parts.join(" · ")
}

fn format_config_field_value(
    field: &proto::ConfigFieldSpec,
    view: &ExtensionConfigView,
    visible: bool,
) -> String {
    if !visible {
        if field.secret {
            let is_set = view.secrets.get(&field.key).is_some_and(|st| st.is_set);
            return if is_set {
                "(hidden · [set])".to_owned()
            } else {
                "(hidden)".to_owned()
            };
        }
        return if view.values.contains_key(&field.key) {
            "(hidden · stored)".to_owned()
        } else {
            "(hidden)".to_owned()
        };
    }
    if field.secret {
        return if view.secrets.get(&field.key).is_some_and(|st| st.is_set) {
            "[set]".to_owned()
        } else {
            "[unset]".to_owned()
        };
    }
    if let Some(val) = view.values.get(&field.key) {
        return truncate_single_line(&format_json_scalar(val), 44);
    }
    if let Some(val) = view.effective_values.get(&field.key) {
        return format!(
            "{} (default)",
            truncate_single_line(&format_json_scalar(val), 34)
        );
    }
    "-".to_owned()
}

fn format_config_field_status(
    field: &proto::ConfigFieldSpec,
    view: &ExtensionConfigView,
    visible: bool,
) -> String {
    if !visible {
        return field.visible_when.as_ref().map_or_else(
            || "hidden".to_owned(),
            |cond| format!("hidden (when {})", format_condition_brief(cond)),
        );
    }
    if view.missing_required.iter().any(|k| k == &field.key) {
        return "MISSING (required)".to_owned();
    }
    if field.required {
        "required · ok".to_owned()
    } else {
        "optional".to_owned()
    }
}

fn format_config_field_description(field: &proto::ConfigFieldSpec) -> String {
    if let Some(desc) = &field.description {
        return truncate_single_line(desc, 56);
    }
    if !field.options.is_empty() {
        return truncate_single_line(&format!("options: {}", field.options.join(", ")), 56);
    }
    if let Some(title) = &field.title {
        return truncate_single_line(title, 56);
    }
    "-".to_owned()
}

fn format_condition_brief(cond: &proto::ConfigCondition) -> String {
    if let Some(eq) = &cond.equals {
        format!("{}={}", cond.field, format_json_scalar(eq))
    } else if let Some(list) = &cond.in_values {
        let joined = list
            .iter()
            .map(format_json_scalar)
            .collect::<Vec<_>>()
            .join("|");
        format!("{} in [{joined}]", cond.field)
    } else {
        cond.field.clone()
    }
}

fn format_json_scalar(val: &proto::Value) -> String {
    match val {
        proto::Value::String(s) => s.clone(),
        proto::Value::Array(items) => items
            .iter()
            .map(format_json_scalar)
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

fn format_upcalls_brief(upcalls: &BTreeSet<UpcallKind>) -> String {
    if upcalls.is_empty() {
        return "-".to_owned();
    }
    upcalls
        .iter()
        .map(|kind| kind.as_str())
        .collect::<Vec<_>>()
        .join(",")
}
