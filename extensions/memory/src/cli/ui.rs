// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure, width-injectable terminal presentation formatters for `om-memory`, built exclusively on
//! [`host::theme`] for full visual parity with O-Machine's core `om` CLI.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use host::theme::{
    ColorMode, accent, muted, render_header, render_kv_table_for_width, render_table_for_width,
    success_badge, truncate_single_line, warning_badge,
};
use proto::AgentExposure;

use crate::contract::{
    EdgeKind, EntitySummary, EpisodeRecord, MemoryAclGetResponse, MemoryAclSetResponse,
    MemoryBankListResponse, MemoryDetail, MemoryDreamReport, MemoryEdgeRecord,
    MemoryEntityListResponse, MemoryEpisodeListResponse, MemoryExportResponse,
    MemoryForgetResponse, MemoryGraphResponse, MemoryListResponse, MemoryModelDeleteResponse,
    MemoryModelSetResponse, MemoryModelsResponse, MemoryRecord, MemoryRememberResponse,
    MemorySearchResponse, MemoryStatusReport, ProviderStatus,
};

/// Formats a byte count into concise human-readable IEC units matching core `om` CLI
/// (`512 B`, `12.4 KiB`, `1.28 MiB`, `2.50 GiB`).
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let val = bytes as f64;
    if val >= GIB {
        format!("{:.2} GiB", val / GIB)
    } else if val >= MIB {
        format!("{:.2} MiB", val / MIB)
    } else if val >= KIB {
        format!("{:.1} KiB", val / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats a Unix epoch millisecond timestamp as `"YYYY-MM-DD"` in UTC.
#[must_use]
pub fn format_utc_date(unix_ms: i64) -> String {
    proto::time::format_utc_date(unix_ms)
}

/// Formats a Unix epoch millisecond timestamp as `"YYYY-MM-DD HH:MM UTC"`.
#[must_use]
pub fn format_utc_datetime(unix_ms: i64) -> String {
    let dt = proto::time::UtcDateTime::from_unix_ms(unix_ms);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        dt.year, dt.month, dt.day, dt.hour, dt.minute
    )
}

/// Renders a table-safe (ANSI-free) Unicode/ASCII progress meter (`██████░░░░ 60%` in color mode,
/// `[######....] 60%` in plain mode) so `comfy-table` column widths stay exact.
#[must_use]
pub fn format_progress_meter(used: u64, total: u64, width: usize, mode: ColorMode) -> String {
    let (filled, empty, pct) = compute_meter_parts(used, total, width);
    match mode {
        ColorMode::Enabled => format!("{}{} {pct}%", "█".repeat(filled), "░".repeat(empty)),
        ColorMode::Plain => format!("[{}{}] {pct}%", "#".repeat(filled), ".".repeat(empty)),
    }
}

/// Renders a styled progress bar for standalone lines outside tables (`accent` filled blocks +
/// `muted` track in color mode; `[######....] 60%` in plain mode).
#[must_use]
pub fn render_progress_bar(used: u64, total: u64, width: usize, mode: ColorMode) -> String {
    let (filled, empty, pct) = compute_meter_parts(used, total, width);
    match mode {
        ColorMode::Enabled => {
            let filled_seg = if filled > 0 {
                accent(&"█".repeat(filled), mode)
            } else {
                String::new()
            };
            let empty_seg = if empty > 0 {
                muted(&"░".repeat(empty), mode)
            } else {
                String::new()
            };
            format!("{filled_seg}{empty_seg} {pct}%")
        }
        ColorMode::Plain => format!("[{}{}] {pct}%", "#".repeat(filled), ".".repeat(empty)),
    }
}

/// Renders `om memory status` as a rounded summary card matching `om status`.
#[must_use]
pub fn render_status(
    report: &MemoryStatusReport,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let total_embed = report
        .embeddings_ready
        .saturating_add(report.embeddings_pending);
    let embed_meter = format_progress_meter(report.embeddings_ready, total_embed, 10, mode);
    let last_dream = report
        .last_dream_ms
        .map_or_else(|| "never".to_owned(), format_utc_datetime);

    let rows = vec![
        (
            "Backend",
            format!("{} · schema v{}", report.backend, report.schema_version),
        ),
        (
            "Database",
            format!("{} ({})", report.db_path, format_bytes(report.db_bytes)),
        ),
        (
            "Memories",
            format!(
                "{} active · {} historical · {} banks",
                report.active_memories, report.historical_memories, report.banks
            ),
        ),
        (
            "Graph",
            format!(
                "{} entities · {} edges · {} episodes · {} cursors",
                report.entities, report.edges, report.episodes, report.cursors_tracked
            ),
        ),
        (
            "Mental Models",
            format!(
                "{} standing ({} dirty) · last dream: {last_dream}",
                report.mental_models, report.mental_models_dirty
            ),
        ),
        (
            "Embeddings",
            format!(
                "{}/{} {embed_meter} · {} · {}",
                report.embeddings_ready,
                total_embed,
                format_provider_cell(&report.embedder_status, mode),
                report.embedder_model,
            ),
        ),
        (
            "Reranker",
            format!(
                "{} · {}",
                format_provider_cell(&report.reranker_status, mode),
                report.reranker_model,
            ),
        ),
        (
            "HF Endpoint",
            report
                .hf_endpoint_resolved
                .clone()
                .unwrap_or_else(|| "auto".to_owned()),
        ),
        (
            "Mode",
            format!("{} · rev {}", report.config.mode, report.config_revision),
        ),
        ("Inference", report.config.inference_target.to_string()),
        (
            "Recall Policy",
            format!(
                "inject <= {} · recency_alpha {:.2} · debounce {}s · dream idle {}m",
                format_bytes(u64::try_from(report.config.max_inject_bytes).unwrap_or(0)),
                report.config.recency_alpha,
                report.config.warm_debounce_secs,
                report.config.dream_idle_mins,
            ),
        ),
    ];

    format!(
        "{}\n{}",
        render_header("Memory Status", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om memory search` and `om memory explain`.
#[must_use]
pub fn render_search(
    resp: &MemorySearchResponse,
    explain: bool,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let title = if explain {
        "Memory Recall Explain"
    } else {
        "Memory Search"
    };
    let mut out = render_header(title, mode);
    if resp.abstained || resp.hits.is_empty() {
        let reason = resp.abstain_reason.as_deref().unwrap_or("no matches");
        let _ = write!(
            &mut out,
            "\n{}",
            warning_badge(
                &format!(
                    "Abstained ({} candidates · {} ms): {reason}",
                    resp.candidates_evaluated, resp.elapsed_ms
                ),
                mode
            )
        );
        return out;
    }

    let _ = write!(
        &mut out,
        "\n{}",
        success_badge(
            &format!(
                "{} hit(s) · {} candidates · {} ms",
                resp.hits.len(),
                resp.candidates_evaluated,
                resp.elapsed_ms
            ),
            mode
        )
    );

    let table = if explain {
        let headers = [
            "ID", "Bank", "Vec", "BM25", "Graph", "RRF", "Rerank", "Final", "Content",
        ];
        let rows: Vec<Vec<String>> = resp
            .hits
            .iter()
            .map(|h| {
                let ex = h.explain.as_ref();
                vec![
                    h.memory.id.clone(),
                    h.memory.bank.clone(),
                    fmt_opt_f32(ex.and_then(|e| e.vector_sim)),
                    fmt_opt_f32(ex.and_then(|e| e.bm25_score)),
                    fmt_opt_f32(ex.and_then(|e| e.graph_activation)),
                    fmt_opt_f32(ex.map(|e| e.rrf_score)),
                    fmt_opt_f32(ex.and_then(|e| e.rerank_score)),
                    format!("{:.4}", h.score),
                    truncate_single_line(&h.memory.content, 48),
                ]
            })
            .collect();
        render_table_for_width(&headers, &rows, &[0, 1, 7], mode, max_width)
    } else {
        let headers = ["ID", "Bank", "Kind", "Score", "Date", "Content"];
        let rows: Vec<Vec<String>> = resp
            .hits
            .iter()
            .map(|h| {
                let date =
                    format_utc_date(h.memory.valid_from_ms.unwrap_or(h.memory.ingested_at_ms));
                vec![
                    h.memory.id.clone(),
                    h.memory.bank.clone(),
                    h.memory.kind.to_string(),
                    format!("{:.4}", h.score),
                    date,
                    truncate_single_line(&h.memory.content, 68),
                ]
            })
            .collect();
        render_table_for_width(&headers, &rows, &[0, 1, 2, 3, 4], mode, max_width)
    };
    let _ = write!(&mut out, "\n{table}");
    out
}

/// Renders `om memory list` with empty state and pagination footer.
#[must_use]
pub fn render_list(
    resp: &MemoryListResponse,
    offset: usize,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header(&format!("Memories ({} total)", resp.total), mode);
    if resp.memories.is_empty() {
        let _ = write!(&mut out, "\n{}", muted("No memories found.", mode));
        return out;
    }
    let headers = ["ID", "Bank", "Kind", "Origin", "State", "Date", "Content"];
    let rows: Vec<Vec<String>> = resp
        .memories
        .iter()
        .map(|m| {
            let date = format_utc_date(m.valid_from_ms.unwrap_or(m.ingested_at_ms));
            vec![
                m.id.clone(),
                m.bank.clone(),
                m.kind.to_string(),
                m.origin.to_string(),
                if m.is_active() {
                    "active"
                } else {
                    "historical"
                }
                .to_owned(),
                date,
                truncate_single_line(&m.content, 60),
            ]
        })
        .collect();
    let _ = write!(
        &mut out,
        "\n{}",
        render_table_for_width(&headers, &rows, &[0, 1, 2, 3, 4, 5], mode, max_width)
    );
    if let Some(footer) =
        render_pagination_footer(offset, resp.memories.len(), resp.total, resp.has_more, mode)
    {
        let _ = write!(&mut out, "\n{footer}");
    }
    out
}

/// Renders `om memory inspect <id>` with a rounded detail card plus linked entity, edge, and
/// tape evidence tables.
#[must_use]
pub fn render_inspect(detail: &MemoryDetail, mode: ColorMode, max_width: Option<u16>) -> String {
    let m = &detail.memory;
    let status = format_memory_status_cell(m);
    let accesses = match m.last_accessed_ms {
        Some(ts) => format!("{} · last {}", m.access_count, format_utc_datetime(ts)),
        None => m.access_count.to_string(),
    };
    let mut rows = vec![
        ("ID", m.id.clone()),
        ("Bank", m.bank.clone()),
        ("Kind", m.kind.to_string()),
        ("Status", status),
        ("Origin", format!("{} · {}", m.origin, m.source_actor)),
        ("Confidence", format!("{:.2}", m.confidence)),
        ("Accesses", accesses),
    ];
    if let Some(vf) = m.valid_from_ms {
        rows.push(("Valid From", format_utc_datetime(vf)));
    }
    rows.extend([
        ("Ingested", format_utc_datetime(m.ingested_at_ms)),
        (
            "Embedding",
            if m.has_embedding { "ready" } else { "pending" }.to_owned(),
        ),
        (
            "Tags",
            if m.tags.is_empty() {
                "-".to_owned()
            } else {
                m.tags.join(", ")
            },
        ),
        ("Tape Ref", m.tape_ref().unwrap_or_else(|| "-".to_owned())),
        ("Content", m.content.clone()),
    ]);

    let mut out = format!(
        "{}\n{}",
        render_header(&format!("Memory · {}", m.id), mode),
        render_kv_table_for_width(&rows, mode, max_width)
    );
    if !detail.entities.is_empty() {
        let _ = write!(
            &mut out,
            "\n\n{}\n{}",
            render_header(
                &format!("Linked Entities ({})", detail.entities.len()),
                mode
            ),
            render_entity_rows_table(&detail.entities, mode, max_width)
        );
    }
    if !detail.edges.is_empty() {
        let _ = write!(
            &mut out,
            "\n\n{}\n{}",
            render_header(&format!("Associative Edges ({})", detail.edges.len()), mode),
            render_inspect_edges_table(&m.id, &detail.edges, mode, max_width)
        );
    }
    if !detail.evidence.is_empty() {
        let _ = write!(
            &mut out,
            "\n\n{}\n{}",
            render_header(&format!("Tape Evidence ({})", detail.evidence.len()), mode),
            render_episode_rows_table(&detail.evidence, false, mode, max_width)
        );
    }
    out
}

/// Renders `om memory add` feedback card.
#[must_use]
pub fn render_add_result(
    resp: &MemoryRememberResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let badge = if resp.created {
        success_badge("Stored new memory.", mode)
    } else {
        success_badge("Reinforced existing memory.", mode)
    };
    let rows = vec![
        ("ID", resp.memory.id.clone()),
        ("Bank", resp.memory.bank.clone()),
        ("Kind", resp.memory.kind.to_string()),
        ("Edges Woven", resp.edges_created.to_string()),
        ("Content", truncate_single_line(&resp.memory.content, 84)),
    ];
    format!(
        "{badge}\n{}",
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om memory forget` feedback card.
#[must_use]
pub fn render_forget_result(
    resp: &MemoryForgetResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let badge = if resp.invalidated {
        success_badge("Soft-invalidated memory.", mode)
    } else {
        warning_badge("Memory was already historical.", mode)
    };
    let rows = vec![
        ("ID", resp.memory_id.clone()),
        ("Bank", resp.bank.clone()),
        ("Invalidated At", format_utc_datetime(resp.valid_to_ms)),
    ];
    format!(
        "{badge}\n{}",
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om memory acl get <bot_id>`.
#[must_use]
pub fn render_acl_get(
    resp: &MemoryAclGetResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let owner = resp
        .bot_owner
        .as_ref()
        .map_or_else(|| "foreground/internal".to_owned(), ToString::to_string);
    let policy = if resp.default_deny {
        "default-deny (extension-owned)"
    } else {
        "internal default"
    };
    let rows = vec![
        ("Owner", owner),
        ("Policy", policy.to_owned()),
        (
            "Effective Read",
            join_or_dash(&resp.effective_read_patterns),
        ),
        (
            "Effective Write",
            join_or_dash(&resp.effective_write_patterns),
        ),
    ];
    let mut out = format!(
        "{}\n{}",
        render_header(&format!("Bot Memory ACL · {}", resp.bot_id), mode),
        render_kv_table_for_width(&rows, mode, max_width)
    );
    if resp.explicit_rules.is_empty() {
        let _ = write!(
            &mut out,
            "\n{}",
            muted("No explicit bank ACL rules configured.", mode)
        );
    } else {
        let _ = write!(
            &mut out,
            "\n\n{}\n{}",
            render_header(
                &format!("Explicit Rules ({})", resp.explicit_rules.len()),
                mode
            ),
            render_acl_rules_table(&resp.explicit_rules, mode, max_width)
        );
    }
    out
}

/// Renders `om memory acl grant|revoke|set`.
#[must_use]
pub fn render_acl_set(
    resp: &MemoryAclSetResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = success_badge(
        &format!("Updated bank ACL rules for '{}'.", resp.bot_id),
        mode,
    );
    if resp.explicit_rules.is_empty() {
        let _ = write!(
            &mut out,
            "\n{}",
            muted("No explicit rules remaining.", mode)
        );
    } else {
        let _ = write!(
            &mut out,
            "\n{}",
            render_acl_rules_table(&resp.explicit_rules, mode, max_width)
        );
    }
    out
}

/// Renders `om memory banks` with latest timestamp and aggregate footer.
#[must_use]
pub fn render_banks(
    resp: &MemoryBankListResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header(&format!("Memory Banks ({})", resp.banks.len()), mode);
    if resp.banks.is_empty() {
        let _ = write!(&mut out, "\n{}", muted("No memory banks found.", mode));
        return out;
    }
    let headers = ["Bank", "Active", "Historical", "Latest (UTC)"];
    let mut total_active = 0_u64;
    let mut total_hist = 0_u64;
    let rows: Vec<Vec<String>> = resp
        .banks
        .iter()
        .map(|b| {
            total_active = total_active.saturating_add(b.active_count);
            total_hist = total_hist.saturating_add(b.historical_count);
            vec![
                b.bank.clone(),
                b.active_count.to_string(),
                b.historical_count.to_string(),
                b.latest_ingested_ms
                    .map_or_else(|| "-".to_owned(), format_utc_datetime),
            ]
        })
        .collect();
    let _ = write!(
        &mut out,
        "\n{}\n{}",
        render_table_for_width(&headers, &rows, &[0, 1, 2, 3], mode, max_width),
        muted(
            &format!(
                "Total: {total_active} active · {total_hist} historical across {} bank(s)",
                resp.banks.len()
            ),
            mode
        )
    );
    out
}

/// Renders `om memory dream` consolidation report card.
#[must_use]
pub fn render_dream_report(
    report: &MemoryDreamReport,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let rows = vec![
        (
            "Warm Ingested",
            if report.ingested_warm { "yes" } else { "no" }.to_owned(),
        ),
        (
            "Conflicts",
            format!(
                "{} evaluated · {} superseded",
                report.conflicts_evaluated, report.memories_superseded
            ),
        ),
        (
            "Consolidation",
            format!(
                "{} entities merged · {} observations created",
                report.entities_consolidated, report.observations_created
            ),
        ),
        (
            "Mental Models",
            format!(
                "{} compiled · {} slots updated · {} deleted",
                report.models_recompiled, report.slots_updated, report.slots_deleted
            ),
        ),
        ("Elapsed", format!("{} ms", report.elapsed_ms)),
    ];
    format!(
        "{}\n{}\n{}",
        render_header("Memory Dream", mode),
        success_badge(
            &format!("Consolidation cycle finished in {} ms.", report.elapsed_ms),
            mode
        ),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om memory models` with a `StaticSlot` quota meter, overview table, and framed
/// compiled Markdown previews.
#[must_use]
pub fn render_models(
    resp: &MemoryModelsResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let used_u64 = u64::try_from(resp.total_slot_bytes).unwrap_or(u64::MAX);
    let max_u64 = u64::try_from(resp.max_slot_bytes).unwrap_or(u64::MAX);
    let reserved = if resp.reserved_slot_bytes > 0 {
        resp.reserved_slot_bytes
    } else {
        resp.models.iter().map(|m| m.max_bytes).sum()
    };
    let reserved_u64 = u64::try_from(reserved).unwrap_or(u64::MAX);
    let quota_line = format!(
        "{}  {}  {}",
        muted("StaticSlot Quota", mode),
        render_progress_bar(used_u64, max_u64, 14, mode),
        muted(
            &format!(
                "({} / {} · {} reserved)",
                format_bytes(used_u64),
                format_bytes(max_u64),
                format_bytes(reserved_u64),
            ),
            mode
        )
    );
    let mut out = format!(
        "{}\n{quota_line}",
        render_header(&format!("Mental Models ({})", resp.models.len()), mode)
    );
    if resp.models.is_empty() {
        let _ = write!(
            &mut out,
            "\n{}",
            muted("No standing mental models configured.", mode)
        );
        return out;
    }

    let headers = [
        "Slot",
        "Bank Pattern",
        "Exposure",
        "State",
        "Size / Budget",
        "Sources",
        "SHA-256",
    ];
    let rows: Vec<Vec<String>> = resp
        .models
        .iter()
        .map(|m| {
            let short_sha = if m.content_sha256.len() >= 12 {
                m.content_sha256[..12].to_owned()
            } else if m.content_sha256.is_empty() {
                "-".to_owned()
            } else {
                m.content_sha256.clone()
            };
            let state = format_model_state(m, false);
            let size = format!(
                "{} / {}",
                format_bytes(u64::try_from(m.compiled_md.len()).unwrap_or(0)),
                format_bytes(u64::try_from(m.max_bytes).unwrap_or(0)),
            );
            vec![
                format!("ext:memory:{}", m.slug),
                m.bank_pattern.clone(),
                format_exposure(m.exposure).to_owned(),
                state.to_owned(),
                size,
                m.source_ids.len().to_string(),
                short_sha,
            ]
        })
        .collect();
    let _ = write!(
        &mut out,
        "\n{}",
        render_table_for_width(&headers, &rows, &[0, 1, 2, 3, 4, 5, 6], mode, max_width)
    );

    for model in &resp.models {
        render_model_preview(&mut out, model, mode);
    }
    out
}

/// Renders `om memory models set` confirmation card.
#[must_use]
pub fn render_model_set(
    resp: &MemoryModelSetResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let badge = if resp.created {
        success_badge(
            &format!("Created standing mental model '{}'.", resp.model.slug),
            mode,
        )
    } else {
        success_badge(
            &format!("Updated standing mental model '{}'.", resp.model.slug),
            mode,
        )
    };
    let rows = vec![
        ("Slot", format!("ext:memory:{}", resp.model.slug)),
        ("Bank Pattern", resp.model.bank_pattern.clone()),
        ("Exposure", format_exposure(resp.model.exposure).to_owned()),
        (
            "Budget",
            format_bytes(u64::try_from(resp.model.max_bytes).unwrap_or(0)),
        ),
        (
            "Reserved Quota",
            format!(
                "{} / {}",
                format_bytes(u64::try_from(resp.reserved_slot_bytes).unwrap_or(0)),
                format_bytes(u64::try_from(resp.max_slot_bytes).unwrap_or(0)),
            ),
        ),
        ("State", format_model_state(&resp.model, true).to_owned()),
        ("Prompt", truncate_single_line(&resp.model.query_prompt, 84)),
    ];
    format!(
        "{badge}\n{}",
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

fn format_model_state(model: &crate::contract::MentalModelRecord, verbose: bool) -> &'static str {
    if model.dirty {
        if verbose {
            "dirty (will compile on next dream)"
        } else {
            "dirty"
        }
    } else if model.compiled_md.is_empty() {
        "empty"
    } else {
        "fresh"
    }
}

/// Renders `om memory models delete` confirmation card.
#[must_use]
pub fn render_model_delete(
    resp: &MemoryModelDeleteResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let badge = if resp.deleted {
        success_badge(
            &format!("Deleted standing mental model '{}'.", resp.slug),
            mode,
        )
    } else {
        warning_badge(
            &format!("Standing mental model '{}' was not found.", resp.slug),
            mode,
        )
    };
    let rows = vec![
        ("Slot", format!("ext:memory:{}", resp.slug)),
        (
            "Slot Removed",
            if resp.slot_deleted { "yes" } else { "no" }.to_owned(),
        ),
        (
            "Reserved Quota",
            format!(
                "{} / {}",
                format_bytes(u64::try_from(resp.reserved_slot_bytes).unwrap_or(0)),
                format_bytes(u64::try_from(resp.max_slot_bytes).unwrap_or(0)),
            ),
        ),
    ];
    format!(
        "{badge}\n{}",
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

fn render_model_preview(
    out: &mut String,
    model: &crate::contract::MentalModelRecord,
    mode: ColorMode,
) {
    if model.compiled_md.is_empty() {
        return;
    }
    let bar = match mode {
        ColorMode::Enabled => muted("│", mode),
        ColorMode::Plain => "|".to_owned(),
    };
    let size = format_bytes(u64::try_from(model.compiled_md.len()).unwrap_or(0));
    let heading = match mode {
        ColorMode::Enabled => format!(
            "{}  {}",
            accent(&format!("◆ ext:memory:{}", model.slug), mode),
            muted(
                &format!(
                    "· {} · {size} · updated {}",
                    model.bank_pattern,
                    format_utc_datetime(model.updated_at_ms)
                ),
                mode
            )
        ),
        ColorMode::Plain => format!(
            "ext:memory:{} · {} · {size} · updated {}",
            model.slug,
            model.bank_pattern,
            format_utc_datetime(model.updated_at_ms)
        ),
    };
    let _ = write!(out, "\n\n{heading}");
    for line in model.compiled_md.lines() {
        let _ = write!(out, "\n  {bar} {line}");
    }
}

/// Renders `om memory export -o <path>` confirmation card.
#[must_use]
pub fn render_export_saved(
    resp: &MemoryExportResponse,
    path: &Path,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let size = format_bytes(u64::try_from(resp.markdown.len()).unwrap_or(0));
    let rows = vec![
        ("File", path.display().to_string()),
        ("Size", size),
        (
            "Memories",
            format!(
                "{} active · {} historical",
                resp.active_count, resp.historical_count
            ),
        ),
        ("Mental Models", resp.models_count.to_string()),
    ];
    format!(
        "{}\n{}",
        success_badge("Exported memory Markdown archive.", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om memory entities` table and pagination footer.
#[must_use]
pub fn render_entities(
    resp: &MemoryEntityListResponse,
    offset: usize,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header(&format!("Memory Entities ({} total)", resp.total), mode);
    if resp.entities.is_empty() {
        let _ = write!(&mut out, "\n{}", muted("No entities found.", mode));
        return out;
    }
    let _ = write!(
        &mut out,
        "\n{}",
        render_entity_rows_table(&resp.entities, mode, max_width)
    );
    if let Some(footer) =
        render_pagination_footer(offset, resp.entities.len(), resp.total, resp.has_more, mode)
    {
        let _ = write!(&mut out, "\n{footer}");
    }
    out
}

/// Renders `om memory episodes` table and pagination footer.
#[must_use]
pub fn render_episodes(
    resp: &MemoryEpisodeListResponse,
    offset: usize,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header(&format!("Memory Episodes ({} total)", resp.total), mode);
    if resp.episodes.is_empty() {
        let _ = write!(&mut out, "\n{}", muted("No episodes found.", mode));
        return out;
    }
    let _ = write!(
        &mut out,
        "\n{}",
        render_episode_rows_table(&resp.episodes, true, mode, max_width)
    );
    if let Some(footer) =
        render_pagination_footer(offset, resp.episodes.len(), resp.total, resp.has_more, mode)
    {
        let _ = write!(&mut out, "\n{footer}");
    }
    out
}

/// Renders `om memory graph --format tree` with a rounded overview card and bank-grouped
/// Unicode box-drawing adjacency trees.
#[must_use]
pub fn render_graph_tree(
    resp: &MemoryGraphResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header(
        &format!(
            "Memory Graph ({} nodes · {} edges)",
            resp.nodes.len(),
            resp.edges.len()
        ),
        mode,
    );
    if resp.nodes.is_empty() {
        let _ = write!(
            &mut out,
            "\n{}",
            muted("No matching memories in graph.", mode)
        );
        return out;
    }

    let nodes_summary = if resp.truncated {
        format!("{} shown of {} total", resp.nodes.len(), resp.total_nodes)
    } else {
        resp.nodes.len().to_string()
    };
    let overview_rows = vec![
        ("Nodes", nodes_summary),
        ("Edges", format_edge_breakdown(&resp.edges)),
        (
            "Entities",
            format!(
                "{} canonical · {} memory links",
                resp.entities.len(),
                resp.memory_entities.len()
            ),
        ),
    ];
    let _ = write!(
        &mut out,
        "\n{}",
        render_kv_table_for_width(&overview_rows, mode, max_width)
    );
    if resp.truncated {
        let _ = write!(
            &mut out,
            "\n{}",
            warning_badge(
                &format!(
                    "Showing newest {} of {} matching nodes; pass --max-nodes to expand.",
                    resp.nodes.len(),
                    resp.total_nodes
                ),
                mode
            )
        );
    }

    render_graph_tree_banks(&mut out, resp, mode);
    out
}

/// Renders `om memory graph --format mermaid` (`flowchart LR` grouped by bank `subgraph`s).
#[must_use]
pub fn render_graph_mermaid(resp: &MemoryGraphResponse) -> String {
    let mut out = String::from("flowchart LR\n");
    let grouped = group_nodes_by_bank(&resp.nodes);
    for (idx, (bank, nodes)) in grouped.into_iter().enumerate() {
        let _ = writeln!(
            &mut out,
            "  subgraph bank_{idx} [\"{}\"]",
            escape_mermaid_label(bank)
        );
        for node in nodes {
            let nid = sanitize_mermaid_id(&node.id);
            let snippet = escape_mermaid_label(&truncate_single_line(&node.content, 48));
            let state_suffix = if node.is_active() { "" } else { " (hist)" };
            let _ = writeln!(
                &mut out,
                "    {nid}[\"{} [{}]{state_suffix}\\n{snippet}\"]",
                escape_mermaid_label(&node.id),
                node.kind.as_str()
            );
        }
        out.push_str("  end\n");
    }
    for edge in &resp.edges {
        let src = sanitize_mermaid_id(&edge.src_id);
        let dst = sanitize_mermaid_id(&edge.dst_id);
        let _ = writeln!(
            &mut out,
            "  {src} -- \"{} {:.2}\" --> {dst}",
            edge.edge_kind.as_str(),
            edge.weight
        );
    }
    out
}

/// Renders `om memory graph --format dot` (Graphviz `digraph memory_graph`).
#[must_use]
pub fn render_graph_dot(resp: &MemoryGraphResponse) -> String {
    let mut out = String::from(
        "digraph memory_graph {\n  rankdir=LR;\n  node [shape=box, style=\"rounded\"];\n",
    );
    let grouped = group_nodes_by_bank(&resp.nodes);
    for (idx, (bank, nodes)) in grouped.into_iter().enumerate() {
        let _ = writeln!(&mut out, "  subgraph cluster_{idx} {{");
        let _ = writeln!(&mut out, "    label=\"{}\";", escape_dot_label(bank));
        for node in nodes {
            let snippet = escape_dot_label(&truncate_single_line(&node.content, 48));
            let state_suffix = if node.is_active() { "" } else { " (hist)" };
            let _ = writeln!(
                &mut out,
                "    \"{}\" [label=\"{} [{}]{state_suffix}\\n{snippet}\"];",
                escape_dot_label(&node.id),
                escape_dot_label(&node.id),
                node.kind.as_str()
            );
        }
        out.push_str("  }\n");
    }
    for edge in &resp.edges {
        let _ = writeln!(
            &mut out,
            "  \"{}\" -> \"{}\" [label=\"{} ({:.2})\"];",
            escape_dot_label(&edge.src_id),
            escape_dot_label(&edge.dst_id),
            edge.edge_kind.as_str(),
            edge.weight
        );
    }
    out.push_str("}\n");
    out
}

fn render_graph_tree_banks(out: &mut String, resp: &MemoryGraphResponse, mode: ColorMode) {
    let node_by_id: HashMap<&str, &MemoryRecord> =
        resp.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let entity_name_by_id: HashMap<&str, &str> = resp
        .entities
        .iter()
        .map(|e| (e.id.as_str(), e.canonical_name.as_str()))
        .collect();
    let mut entities_for_mem: HashMap<&str, Vec<&str>> = HashMap::new();
    for link in &resp.memory_entities {
        if let Some(&name) = entity_name_by_id.get(link.entity_id.as_str()) {
            entities_for_mem
                .entry(link.memory_id.as_str())
                .or_default()
                .push(name);
        }
    }
    let mut adj_for_mem: HashMap<&str, Vec<(bool, &MemoryEdgeRecord)>> = HashMap::new();
    for edge in &resp.edges {
        adj_for_mem
            .entry(edge.src_id.as_str())
            .or_default()
            .push((true, edge));
        if edge.dst_id != edge.src_id {
            adj_for_mem
                .entry(edge.dst_id.as_str())
                .or_default()
                .push((false, edge));
        }
    }

    for (bank, bank_nodes) in group_nodes_by_bank(&resp.nodes) {
        let bank_line = match mode {
            ColorMode::Enabled => format!(
                "{} {}",
                accent(&format!("◆ {bank}"), mode),
                muted(&format!("({} nodes)", bank_nodes.len()), mode)
            ),
            ColorMode::Plain => format!("* {bank} ({} nodes)", bank_nodes.len()),
        };
        let _ = write!(out, "\n\n{bank_line}");
        for node in bank_nodes {
            render_graph_tree_node(
                out,
                node,
                &node_by_id,
                entities_for_mem
                    .get(node.id.as_str())
                    .map_or(&[][..], Vec::as_slice),
                adj_for_mem
                    .get(node.id.as_str())
                    .map_or(&[][..], Vec::as_slice),
                mode,
            );
        }
    }
}

fn render_graph_tree_node(
    out: &mut String,
    node: &MemoryRecord,
    node_by_id: &HashMap<&str, &MemoryRecord>,
    entities: &[&str],
    edges: &[(bool, &MemoryEdgeRecord)],
    mode: ColorMode,
) {
    let bullet = match mode {
        ColorMode::Enabled => accent("●", mode),
        ColorMode::Plain => "-".to_owned(),
    };
    let state_tag = if node.is_active() {
        String::new()
    } else {
        " [historical]".to_owned()
    };
    let snippet = truncate_single_line(&node.content, 64);
    let ent_suffix = if entities.is_empty() {
        String::new()
    } else {
        let badges = entities
            .iter()
            .take(4)
            .map(|name| format!("@{name}"))
            .collect::<Vec<_>>()
            .join(" ");
        format!("  {}", muted(&badges, mode))
    };
    let _ = write!(
        out,
        "\n{bullet} {} [{}]{state_tag} {snippet}{ent_suffix}",
        accent(&node.id, mode),
        node.kind.as_str()
    );

    for (idx, (outgoing, edge)) in edges.iter().enumerate() {
        let is_last = idx + 1 == edges.len();
        let branch = match (mode, is_last) {
            (ColorMode::Enabled, true) => muted("└─", mode),
            (ColorMode::Enabled, false) => muted("├─", mode),
            (ColorMode::Plain, true) => "\\-".to_owned(),
            (ColorMode::Plain, false) => "|-".to_owned(),
        };
        let arrow = match (mode, *outgoing) {
            (ColorMode::Enabled, true) => "→",
            (ColorMode::Enabled, false) => "←",
            (ColorMode::Plain, true) => "->",
            (ColorMode::Plain, false) => "<-",
        };
        let peer_id = if *outgoing {
            edge.dst_id.as_str()
        } else {
            edge.src_id.as_str()
        };
        let peer_snippet = node_by_id.get(peer_id).map_or_else(String::new, |p| {
            format!(" · {}", truncate_single_line(&p.content, 44))
        });
        let _ = write!(
            out,
            "\n  {branch} {} ({:.2}) {arrow} {peer_id}{}",
            edge.edge_kind.as_str(),
            edge.weight,
            muted(&peer_snippet, mode)
        );
    }
}

fn render_entity_rows_table(
    entities: &[EntitySummary],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let headers = ["Entity ID", "Name", "Kind", "Mentions", "Aliases"];
    let rows: Vec<Vec<String>> = entities
        .iter()
        .map(|e| {
            let aliases = if e.aliases.is_empty() {
                "-".to_owned()
            } else {
                truncate_single_line(&e.aliases.join(", "), 48)
            };
            vec![
                e.id.clone(),
                e.canonical_name.clone(),
                e.kind.clone(),
                e.mention_count.to_string(),
                aliases,
            ]
        })
        .collect();
    render_table_for_width(&headers, &rows, &[0, 1, 2, 3], mode, max_width)
}

fn render_inspect_edges_table(
    self_id: &str,
    edges: &[MemoryEdgeRecord],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let headers = ["Dir", "Kind", "Weight", "Peer Memory", "Created (UTC)"];
    let rows: Vec<Vec<String>> = edges
        .iter()
        .map(|e| {
            let outgoing = e.src_id == self_id;
            let dir = match (mode, outgoing) {
                (ColorMode::Enabled, true) => "→",
                (ColorMode::Enabled, false) => "←",
                (ColorMode::Plain, true) => "->",
                (ColorMode::Plain, false) => "<-",
            };
            let peer = if outgoing {
                e.dst_id.clone()
            } else {
                e.src_id.clone()
            };
            vec![
                dir.to_owned(),
                e.edge_kind.as_str().to_owned(),
                format!("{:.2}", e.weight),
                peer,
                format_utc_datetime(e.created_at_ms),
            ]
        })
        .collect();
    render_table_for_width(&headers, &rows, &[0, 1, 2, 3, 4], mode, max_width)
}

fn render_episode_rows_table(
    episodes: &[EpisodeRecord],
    include_tags: bool,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    if include_tags {
        let headers = [
            "Episode ID",
            "Stream",
            "Events",
            "Ended (UTC)",
            "Status",
            "Tags",
            "Summary",
        ];
        let rows: Vec<Vec<String>> = episodes
            .iter()
            .map(|ep| {
                vec![
                    ep.id.clone(),
                    ep.stream_key.clone(),
                    format!("#{}..#{}", ep.start_event_id, ep.end_event_id),
                    format_utc_datetime(ep.ended_at_ms),
                    ep.status.clone(),
                    join_or_dash(&ep.tags),
                    truncate_single_line(&ep.summary, 52),
                ]
            })
            .collect();
        render_table_for_width(&headers, &rows, &[0, 1, 2, 3, 4], mode, max_width)
    } else {
        let headers = [
            "Episode ID",
            "Stream",
            "Events",
            "Ended (UTC)",
            "Status",
            "Summary",
        ];
        let rows: Vec<Vec<String>> = episodes
            .iter()
            .map(|ep| {
                vec![
                    ep.id.clone(),
                    ep.stream_key.clone(),
                    format!("#{}..#{}", ep.start_event_id, ep.end_event_id),
                    format_utc_datetime(ep.ended_at_ms),
                    ep.status.clone(),
                    truncate_single_line(&ep.summary, 56),
                ]
            })
            .collect();
        render_table_for_width(&headers, &rows, &[0, 1, 2, 3, 4], mode, max_width)
    }
}

fn render_acl_rules_table(
    rules: &[crate::contract::BankAclRule],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let headers = ["Bank Pattern", "Permission", "Source", "Updated (UTC)"];
    let rows: Vec<Vec<String>> = rules
        .iter()
        .map(|r| {
            vec![
                r.bank_pattern.clone(),
                r.permission.to_string(),
                r.source.clone(),
                format_utc_datetime(r.updated_at_ms),
            ]
        })
        .collect();
    render_table_for_width(&headers, &rows, &[0, 1, 2, 3], mode, max_width)
}

fn render_pagination_footer(
    offset: usize,
    shown: usize,
    total: u64,
    has_more: bool,
    mode: ColorMode,
) -> Option<String> {
    if shown == 0 || (!has_more && offset == 0) {
        return None;
    }
    let start = offset.saturating_add(1);
    let end = offset.saturating_add(shown);
    let text = if has_more {
        format!("Showing {start}–{end} of {total} · next: --offset {end}")
    } else {
        format!("Showing {start}–{end} of {total}")
    };
    Some(muted(&text, mode))
}

fn format_provider_cell(status: &ProviderStatus, mode: ColorMode) -> String {
    match (mode, status) {
        (ColorMode::Enabled, ProviderStatus::Ready) => "✓ ready".to_owned(),
        (ColorMode::Enabled, ProviderStatus::PendingDownload) => "▲ pending_download".to_owned(),
        (ColorMode::Enabled, ProviderStatus::Loading) => "▲ loading".to_owned(),
        (ColorMode::Enabled, ProviderStatus::Unavailable { reason }) => {
            format!("✕ unavailable: {}", truncate_single_line(reason, 48))
        }
        (ColorMode::Plain, ProviderStatus::Unavailable { reason }) => {
            format!("unavailable: {}", truncate_single_line(reason, 48))
        }
        (_, other) => other.label().to_owned(),
    }
}

fn format_memory_status_cell(m: &MemoryRecord) -> String {
    match (m.valid_to_ms, m.superseded_by.as_deref()) {
        (None, _) => "active".to_owned(),
        (Some(ts), Some(sup)) => {
            format!(
                "historical · superseded by {sup} @ {}",
                format_utc_datetime(ts)
            )
        }
        (Some(ts), None) => format!("historical @ {}", format_utc_datetime(ts)),
    }
}

fn format_edge_breakdown(edges: &[MemoryEdgeRecord]) -> String {
    if edges.is_empty() {
        return "0".to_owned();
    }
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for e in edges {
        *counts.entry(edge_kind_label(e.edge_kind)).or_insert(0) += 1;
    }
    let parts: Vec<String> = counts
        .into_iter()
        .map(|(k, v)| format!("{v} {k}"))
        .collect();
    format!("{} ({})", edges.len(), parts.join(" · "))
}

const fn edge_kind_label(kind: EdgeKind) -> &'static str {
    kind.as_str()
}

const fn format_exposure(exposure: AgentExposure) -> &'static str {
    match exposure {
        AgentExposure::Foreground => "foreground",
        AgentExposure::Bot => "bot",
        AgentExposure::Both => "both",
    }
}

fn group_nodes_by_bank(nodes: &[MemoryRecord]) -> BTreeMap<&str, Vec<&MemoryRecord>> {
    let mut grouped: BTreeMap<&str, Vec<&MemoryRecord>> = BTreeMap::new();
    for node in nodes {
        grouped.entry(node.bank.as_str()).or_default().push(node);
    }
    grouped
}

fn compute_meter_parts(used: u64, total: u64, width: usize) -> (usize, usize, u64) {
    let width = width.max(4);
    if total == 0 {
        return (0, width, 0);
    }
    let clamped = used.min(total);
    let pct = clamped.saturating_mul(100).saturating_add(total / 2) / total;
    let width_u64 = u64::try_from(width).unwrap_or(10);
    let filled_u64 = clamped.saturating_mul(width_u64).saturating_add(total / 2) / total;
    let filled = usize::try_from(filled_u64).unwrap_or(width).min(width);
    (filled, width.saturating_sub(filled), pct.min(100))
}

fn fmt_opt_f32(val: Option<f32>) -> String {
    val.map_or_else(|| "-".to_owned(), |v| format!("{v:.3}"))
}

fn join_or_dash(items: &[String]) -> String {
    if items.is_empty() {
        "-".to_owned()
    } else {
        items.join(", ")
    }
}

fn sanitize_mermaid_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        format!("n_{out}")
    } else {
        out
    }
}

fn escape_mermaid_label(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('"', "'")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_dot_label(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}
