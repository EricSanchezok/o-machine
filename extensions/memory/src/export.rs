// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deterministic Markdown exporter backing Control Plane `"memory.export"` and `om memory export`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::backend::MemoryBackend;
use crate::bank::{bank_patterns_overlap, validate_bank_pattern};
use crate::contract::{
    MemoryExportRequest, MemoryExportResponse, MemoryRecord, MentalModelRecord, Result,
};
use crate::util::format_utc_date;

const MAX_EXPORT_MEMORIES: usize = 10_000;

/// Exports standing mental models and matching memories into deterministic human-readable Markdown.
pub async fn export_memory_markdown(
    backend: &dyn MemoryBackend,
    req: &MemoryExportRequest,
) -> Result<MemoryExportResponse> {
    let bank_pattern = match req.bank.as_deref() {
        Some(pat) => {
            validate_bank_pattern(pat)?;
            pat
        }
        None => "*",
    };

    let models = if req.include_models {
        backend
            .list_mental_models()
            .await?
            .into_iter()
            .filter(|m| {
                !m.compiled_md.is_empty() && bank_patterns_overlap(bank_pattern, &m.bank_pattern)
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    let memories = backend
        .list_memories_for_bank_pattern(
            bank_pattern,
            req.include_historical,
            false,
            MAX_EXPORT_MEMORIES,
        )
        .await?;

    let (active, historical): (Vec<MemoryRecord>, Vec<MemoryRecord>) =
        memories.into_iter().partition(MemoryRecord::is_active);
    let active_count = u64::try_from(active.len()).unwrap_or(u64::MAX);
    let historical_count = u64::try_from(historical.len()).unwrap_or(u64::MAX);
    let models_count = u64::try_from(models.len()).unwrap_or(u64::MAX);

    let markdown = render_export_markdown(bank_pattern, &models, &active, &historical);
    Ok(MemoryExportResponse {
        markdown,
        active_count,
        historical_count,
        models_count,
    })
}

/// Pure deterministic Markdown renderer for mental models, active memories, and optional history.
#[must_use]
pub fn render_export_markdown(
    bank_filter: &str,
    models: &[MentalModelRecord],
    active: &[MemoryRecord],
    historical: &[MemoryRecord],
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# O-Machine Long-Term Memory Export");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- Filter: `{bank_filter}`\n- Active memories: {}\n- Historical memories: {}\n- Compiled mental models: {}",
        active.len(),
        historical.len(),
        models.len(),
    );

    if !models.is_empty() {
        let _ = writeln!(out, "\n## Mental Models");
        for model in models {
            let _ = writeln!(
                out,
                "\n### `ext:memory:{}` (`{}`)\n",
                model.slug, model.bank_pattern
            );
            let _ = writeln!(out, "{}", model.compiled_md.trim());
        }
    }

    let _ = writeln!(out, "\n## Active Memories");
    if active.is_empty() {
        let _ = writeln!(out, "\n_No active memories matched._");
    } else {
        write_grouped_memories(&mut out, active, false);
    }

    if !historical.is_empty() {
        let _ = writeln!(out, "\n## Historical Memories");
        write_grouped_memories(&mut out, historical, true);
    }

    out
}

fn write_grouped_memories(out: &mut String, items: &[MemoryRecord], show_valid_to: bool) {
    let mut by_bank: BTreeMap<&str, Vec<&MemoryRecord>> = BTreeMap::new();
    for item in items {
        by_bank.entry(item.bank.as_str()).or_default().push(item);
    }
    for (bank, mut records) in by_bank {
        records.sort_by(|a, b| {
            b.ingested_at_ms
                .cmp(&a.ingested_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        let _ = writeln!(out, "\n### `{bank}`\n");
        for rec in records {
            let from_date = format_utc_date(rec.valid_from_ms.unwrap_or(rec.ingested_at_ms));
            let mut meta = vec![
                from_date,
                rec.kind.to_string(),
                rec.origin.to_string(),
                format!("id={}", rec.id),
            ];
            if show_valid_to && let Some(vt) = rec.valid_to_ms {
                meta.push(format!("valid_to={}", format_utc_date(vt)));
            }
            if let Some(ref sup) = rec.superseded_by {
                meta.push(format!("superseded_by={sup}"));
            }
            if !rec.tags.is_empty() {
                meta.push(format!("tags={}", rec.tags.join(",")));
            }
            if let Some(tape_ref) = rec.tape_ref() {
                meta.push(format!("ref={tape_ref}"));
            }
            let _ = writeln!(out, "- [{}] {}", meta.join(" | "), rec.content.trim());
        }
    }
}
