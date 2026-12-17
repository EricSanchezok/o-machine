// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SQLite-backed [`BotStore`] with partial-update atomicity, `Closed` archival guards, monotonic
//! anchor & compaction cursors, `Running`-first roster ordering, Unicode case-insensitive search
//! (`om_contains_ci`), and `(updated_at DESC, id DESC)` keyset pagination.

use std::collections::BTreeMap;

use async_trait::async_trait;
use kernel::store::{
    BotAnchor, BotCursor, BotPage, BotPatch, BotPolicy, BotQuery, BotRecord, BotStatus, BotStore,
    BotSummary,
};
use kernel::telemetry::{Usage, UsageSummary};
use kernel::{KernelError, Result, StoreErrorKind};
use proto::{BotId, ReasoningEffort, SourceId};
use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension as _, Row, params, params_from_iter};

use crate::sqlite::codec::{
    decode_bot_status, encode_bot_status, i64_to_u64_sat, map_json_err, map_sqlite_err,
    u64_to_i64_sat, usize_to_i64_sat,
};
use crate::sqlite::db::SqliteDb;

/// Durable SQLite implementation of [`BotStore`].
#[derive(Debug, Clone)]
pub struct SqliteBotStore {
    db: SqliteDb,
}

impl SqliteBotStore {
    /// Creates a [`SqliteBotStore`] sharing `db`.
    #[must_use]
    pub fn new(db: SqliteDb) -> Self {
        Self { db }
    }
}

#[async_trait]
impl BotStore for SqliteBotStore {
    async fn get(&self, id: &BotId) -> Result<Option<BotRecord>> {
        let id_str = id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT id, owner, name, role, instructions, policy_json, model, reasoning_effort,
                                labels_json, status, status_note,
                                compacted_through_id, compacted_summary, anchor_json,
                                usage_calls, usage_input_tokens, usage_cached_read,
                                usage_cached_write, usage_output_tokens, usage_reasoning_tokens,
                                usage_cost_usd, created_at, updated_at
                         FROM bots
                         WHERE id = ?1",
                    )
                    .map_err(|err| map_sqlite_err("prepare bot get", &err))?;
                let raw = stmt
                    .query_row(params![id_str], read_bot_record_row)
                    .optional()
                    .map_err(|err| map_sqlite_err("query bot get", &err))?;
                raw.map(RawBotRecord::into_record).transpose()
            })
            .await
    }

    async fn create(&self, record: &BotRecord) -> Result<()> {
        let rec = record.clone();
        let anchor_event_id = rec.anchor.as_ref().map(|a| u64_to_i64_sat(a.event_id));
        let anchor_json = rec
            .anchor
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|err| map_json_err("serialize bot anchor", &err))?;
        let policy_json = serde_json::to_string(&rec.policy)
            .map_err(|err| map_json_err("serialize bot policy", &err))?;
        let labels_json = serde_json::to_string(&rec.labels)
            .map_err(|err| map_json_err("serialize bot labels", &err))?;
        let in_roster = i64::from(rec.policy.in_roster);
        let cost = if rec.total_usage.cost_usd.is_finite() && rec.total_usage.cost_usd >= 0.0 {
            rec.total_usage.cost_usd
        } else {
            0.0
        };

        self.db
            .write_tx(move |tx| {
                tx.execute(
                    "INSERT INTO bots (
                        id, owner, name, role, instructions, policy_json, in_roster,
                        model, reasoning_effort, labels_json, status, status_note,
                        compacted_through_id, compacted_summary, anchor_event_id, anchor_json,
                        usage_calls, usage_input_tokens, usage_cached_read, usage_cached_write,
                        usage_output_tokens, usage_reasoning_tokens, usage_cost_usd,
                        created_at, updated_at
                     ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                        ?8, ?9, ?10, ?11, ?12,
                        ?13, ?14, ?15, ?16,
                        ?17, ?18, ?19, ?20,
                        ?21, ?22, ?23,
                        ?24, ?25
                     )",
                    params![
                        rec.id.as_str(),
                        rec.owner.as_deref(),
                        rec.name,
                        rec.role,
                        rec.instructions,
                        policy_json,
                        in_roster,
                        rec.model,
                        rec.reasoning_effort.map(ReasoningEffort::as_str),
                        labels_json,
                        encode_bot_status(rec.status),
                        rec.status_note,
                        u64_to_i64_sat(rec.compacted_through_id),
                        rec.compacted_summary,
                        anchor_event_id,
                        anchor_json,
                        u64_to_i64_sat(rec.total_usage.calls),
                        u64_to_i64_sat(rec.total_usage.input_tokens),
                        u64_to_i64_sat(rec.total_usage.cached_read_tokens),
                        u64_to_i64_sat(rec.total_usage.cached_write_tokens),
                        u64_to_i64_sat(rec.total_usage.output_tokens),
                        u64_to_i64_sat(rec.total_usage.reasoning_tokens),
                        cost,
                        rec.created_at,
                        rec.updated_at,
                    ],
                )
                .map_err(|err| map_sqlite_err("insert bot", &err))?;
                if !rec.labels.is_empty() {
                    let mut stmt = tx
                        .prepare_cached(
                            "INSERT INTO bot_labels (bot_id, key, value) VALUES (?1, ?2, ?3)",
                        )
                        .map_err(|err| map_sqlite_err("prepare insert bot_labels", &err))?;
                    for (key, value) in &rec.labels {
                        stmt.execute(params![rec.id.as_str(), key, value])
                            .map_err(|err| map_sqlite_err("insert bot_label", &err))?;
                    }
                }
                Ok(())
            })
            .await
    }

    async fn update_status(
        &self,
        id: &BotId,
        status: BotStatus,
        status_note: Option<&str>,
        updated_at: i64,
    ) -> Result<()> {
        let bot_id = id.clone();
        let note = status_note.map(str::to_owned);
        self.db
            .write_tx(move |tx| {
                let current: Option<String> = tx
                    .query_row(
                        "SELECT status FROM bots WHERE id = ?1",
                        params![bot_id.as_str()],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|err| map_sqlite_err("lookup bot status", &err))?;
                let Some(current_raw) = current else {
                    return Err(KernelError::BotNotFound(bot_id));
                };
                let current_status = decode_bot_status(&current_raw)?;
                if current_status.is_closed() {
                    if status.is_closed() {
                        return Ok(());
                    }
                    return Err(KernelError::BotClosed(bot_id));
                }

                tx.execute(
                    "UPDATE bots
                     SET status = ?1,
                         status_note = COALESCE(?2, status_note),
                         updated_at = MAX(updated_at, ?3)
                     WHERE id = ?4",
                    params![encode_bot_status(status), note, updated_at, bot_id.as_str()],
                )
                .map_err(|err| map_sqlite_err("update bot status", &err))?;
                Ok(())
            })
            .await
    }

    async fn update_status_note(
        &self,
        id: &BotId,
        expected_status: BotStatus,
        expected_note: &str,
        new_note: &str,
    ) -> Result<bool> {
        let bot_id = id.clone();
        let expected_note = expected_note.to_owned();
        let new_note = new_note.to_owned();
        self.db
            .write_tx(move |tx| {
                let changed = tx
                    .execute(
                        "UPDATE bots
                         SET status_note = ?1
                         WHERE id = ?2
                           AND status = ?3
                           AND status_note = ?4",
                        params![
                            new_note,
                            bot_id.as_str(),
                            encode_bot_status(expected_status),
                            expected_note,
                        ],
                    )
                    .map_err(|err| map_sqlite_err("update bot status note", &err))?;
                Ok(changed > 0)
            })
            .await
    }

    async fn patch(&self, id: &BotId, patch: &BotPatch, updated_at: i64) -> Result<BotRecord> {
        let bot_id = id.clone();
        let patch = patch.clone();
        self.db
            .write_tx(move |tx| {
                let raw: Option<RawBotRecord> = tx
                    .query_row(
                        "SELECT id, owner, name, role, instructions, policy_json, model, reasoning_effort,
                                labels_json, status, status_note,
                                compacted_through_id, compacted_summary, anchor_json,
                                usage_calls, usage_input_tokens, usage_cached_read,
                                usage_cached_write, usage_output_tokens, usage_reasoning_tokens,
                                usage_cost_usd, created_at, updated_at
                         FROM bots
                         WHERE id = ?1",
                        params![bot_id.as_str()],
                        read_bot_record_row,
                    )
                    .optional()
                    .map_err(|err| map_sqlite_err("lookup bot for patch", &err))?;
                let Some(raw) = raw else {
                    return Err(KernelError::BotNotFound(bot_id));
                };
                let mut record = raw.into_record()?;
                if record.status.is_closed() {
                    return Err(KernelError::BotClosed(bot_id));
                }
                record
                    .apply_patch(&patch, updated_at)
                    .map_err(KernelError::InvalidArgument)?;
                let policy_json = serde_json::to_string(&record.policy)
                    .map_err(|err| map_json_err("serialize patched bot policy", &err))?;
                let labels_json = serde_json::to_string(&record.labels)
                    .map_err(|err| map_json_err("serialize patched bot labels", &err))?;
                let in_roster = i64::from(record.policy.in_roster);

                tx.execute(
                    "UPDATE bots
                     SET name = ?1,
                         role = ?2,
                         instructions = ?3,
                         policy_json = ?4,
                         in_roster = ?5,
                         model = ?6,
                         reasoning_effort = ?7,
                         labels_json = ?8,
                         updated_at = ?9
                     WHERE id = ?10",
                    params![
                        record.name,
                        record.role,
                        record.instructions,
                        policy_json,
                        in_roster,
                        record.model,
                        record.reasoning_effort.map(ReasoningEffort::as_str),
                        labels_json,
                        record.updated_at,
                        bot_id.as_str(),
                    ],
                )
                .map_err(|err| map_sqlite_err("patch bot", &err))?;
                for (key, maybe_val) in &patch.labels {
                    match maybe_val {
                        Some(val) => {
                            tx.execute(
                                "INSERT INTO bot_labels (bot_id, key, value) VALUES (?1, ?2, ?3)
                                 ON CONFLICT(bot_id, key) DO UPDATE SET value = excluded.value",
                                params![bot_id.as_str(), key, val],
                            )
                            .map_err(|err| map_sqlite_err("upsert bot_label", &err))?;
                        }
                        None => {
                            tx.execute(
                                "DELETE FROM bot_labels WHERE bot_id = ?1 AND key = ?2",
                                params![bot_id.as_str(), key],
                            )
                            .map_err(|err| map_sqlite_err("delete bot_label", &err))?;
                        }
                    }
                }
                Ok(record)
            })
            .await
    }

    async fn update_anchor(&self, id: &BotId, anchor: &BotAnchor, updated_at: i64) -> Result<()> {
        let bot_id = id.clone();
        let new_event_id = u64_to_i64_sat(anchor.event_id);
        let anchor_json = serde_json::to_string(anchor)
            .map_err(|err| map_json_err("serialize bot anchor", &err))?;
        self.db
            .write_tx(move |tx| {
                let current_anchor: Option<Option<i64>> = tx
                    .query_row(
                        "SELECT anchor_event_id FROM bots WHERE id = ?1",
                        params![bot_id.as_str()],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|err| map_sqlite_err("lookup bot anchor", &err))?;
                let Some(existing_id) = current_anchor else {
                    return Err(KernelError::BotNotFound(bot_id));
                };
                if existing_id.is_none_or(|cur| new_event_id >= cur) {
                    tx.execute(
                        "UPDATE bots
                         SET anchor_event_id = ?1,
                             anchor_json = ?2,
                             updated_at = MAX(updated_at, ?3)
                         WHERE id = ?4",
                        params![new_event_id, anchor_json, updated_at, bot_id.as_str()],
                    )
                    .map_err(|err| map_sqlite_err("update bot anchor", &err))?;
                }
                Ok(())
            })
            .await
    }

    async fn update_compaction(
        &self,
        id: &BotId,
        compacted_through_id: u64,
        compacted_summary: &str,
        updated_at: i64,
    ) -> Result<bool> {
        let bot_id = id.clone();
        let next_id = u64_to_i64_sat(compacted_through_id);
        let summary = compacted_summary.to_owned();
        self.db
            .write_tx(move |tx| {
                let row: Option<(String, i64)> = tx
                    .query_row(
                        "SELECT status, compacted_through_id FROM bots WHERE id = ?1",
                        params![bot_id.as_str()],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(|err| map_sqlite_err("lookup bot compaction", &err))?;
                let Some((status_raw, existing_id)) = row else {
                    return Err(KernelError::BotNotFound(bot_id));
                };
                if status_raw == "closed" {
                    return Err(KernelError::BotClosed(bot_id));
                }
                if next_id <= existing_id {
                    return Ok(false);
                }

                let changed = tx
                    .execute(
                        "UPDATE bots
                         SET compacted_through_id = ?1,
                             compacted_summary = ?2,
                             updated_at = MAX(updated_at, ?3)
                         WHERE id = ?4 AND status != 'closed'",
                        params![next_id, summary, updated_at, bot_id.as_str()],
                    )
                    .map_err(|err| map_sqlite_err("update bot compaction", &err))?;
                if changed == 0 {
                    return Err(KernelError::BotClosed(bot_id));
                }
                Ok(true)
            })
            .await
    }

    async fn record_usage(&self, id: &BotId, usage: &Usage, updated_at: i64) -> Result<()> {
        let bot_id = id.clone();
        let input = u64_to_i64_sat(usage.input_tokens);
        let cached_read = u64_to_i64_sat(usage.cached_read_tokens);
        let cached_write = u64_to_i64_sat(usage.cached_write_tokens);
        let output = u64_to_i64_sat(usage.output_tokens);
        let reasoning = u64_to_i64_sat(usage.reasoning_tokens);
        let cost = usage.sanitized_cost_usd();

        self.db
            .write_tx(move |tx| {
                let changed = tx
                    .execute(
                        "UPDATE bots
                         SET usage_calls = usage_calls + 1,
                             usage_input_tokens = usage_input_tokens + ?1,
                             usage_cached_read = usage_cached_read + ?2,
                             usage_cached_write = usage_cached_write + ?3,
                             usage_output_tokens = usage_output_tokens + ?4,
                             usage_reasoning_tokens = usage_reasoning_tokens + ?5,
                             usage_cost_usd = usage_cost_usd + ?6,
                             updated_at = MAX(updated_at, ?7)
                         WHERE id = ?8",
                        params![
                            input,
                            cached_read,
                            cached_write,
                            output,
                            reasoning,
                            cost,
                            updated_at,
                            bot_id.as_str(),
                        ],
                    )
                    .map_err(|err| map_sqlite_err("record bot usage", &err))?;
                if changed == 0 {
                    return Err(KernelError::BotNotFound(bot_id));
                }
                Ok(())
            })
            .await
    }

    async fn list_roster(&self, limit: usize) -> Result<Vec<BotSummary>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = usize_to_i64_sat(limit);
        self.db
            .read(move |conn| {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT id, owner, name, role, model, reasoning_effort, labels_json, policy_json, status, status_note, updated_at
                         FROM bots
                         WHERE status != 'closed' AND in_roster = 1
                         ORDER BY CASE WHEN status = 'running' THEN 0 ELSE 1 END ASC,
                                  updated_at DESC,
                                  id DESC
                         LIMIT ?1",
                    )
                    .map_err(|err| map_sqlite_err("prepare list_roster", &err))?;
                let rows = stmt
                    .query_map(params![lim], read_bot_summary_row)
                    .map_err(|err| map_sqlite_err("query list_roster", &err))?;
                let mut out = Vec::new();
                for item in rows {
                    let raw = item.map_err(|err| map_sqlite_err("read bot summary row", &err))?;
                    out.push(raw.into_summary()?);
                }
                Ok(out)
            })
            .await
    }

    async fn query(&self, query: &BotQuery) -> Result<BotPage> {
        if query.limit == 0 {
            return Ok(BotPage {
                items: Vec::new(),
                next_cursor: None,
            });
        }
        let q = query.clone();
        self.db
            .read(move |conn| {
                let mut sql = String::from(
                    "SELECT id, owner, name, role, model, reasoning_effort, labels_json, policy_json, status, status_note, updated_at FROM bots WHERE 1=1",
                );
                let mut bind_vals: Vec<SqlValue> = Vec::new();

                if let Some(status) = q.status {
                    sql.push_str(" AND status = ?");
                    bind_vals.push(SqlValue::Text(encode_bot_status(status).to_owned()));
                }
                if let Some(owner) = &q.owner {
                    sql.push_str(" AND owner = ?");
                    bind_vals.push(SqlValue::Text(owner.as_str().to_owned()));
                }
                if let Some(in_roster) = q.in_roster {
                    sql.push_str(" AND in_roster = ?");
                    bind_vals.push(SqlValue::Integer(i64::from(in_roster)));
                }
                for (key, value) in &q.labels {
                    sql.push_str(
                        " AND EXISTS (SELECT 1 FROM bot_labels bl WHERE bl.bot_id = bots.id AND bl.key = ? AND bl.value = ?)",
                    );
                    bind_vals.push(SqlValue::Text(key.clone()));
                    bind_vals.push(SqlValue::Text(value.clone()));
                }
                if let Some(kw) = q
                    .keyword
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    sql.push_str(
                        " AND (om_contains_ci(name, ?) OR om_contains_ci(role, ?) \
                         OR om_contains_ci(COALESCE(status_note, ''), ?))",
                    );
                    bind_vals.push(SqlValue::Text(kw.to_owned()));
                    bind_vals.push(SqlValue::Text(kw.to_owned()));
                    bind_vals.push(SqlValue::Text(kw.to_owned()));
                }
                if let Some(cursor) = &q.cursor {
                    sql.push_str(" AND (updated_at < ? OR (updated_at = ? AND id < ?))");
                    bind_vals.push(SqlValue::Integer(cursor.updated_at));
                    bind_vals.push(SqlValue::Integer(cursor.updated_at));
                    bind_vals.push(SqlValue::Text(cursor.id.as_str().to_owned()));
                }

                let fetch_limit = usize_to_i64_sat(q.limit.saturating_add(1));
                sql.push_str(" ORDER BY updated_at DESC, id DESC LIMIT ?");
                bind_vals.push(SqlValue::Integer(fetch_limit));

                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|err| map_sqlite_err("prepare bot query", &err))?;
                let rows = stmt
                    .query_map(params_from_iter(bind_vals), read_bot_summary_row)
                    .map_err(|err| map_sqlite_err("execute bot query", &err))?;

                let mut items = Vec::new();
                for item in rows {
                    let raw = item.map_err(|err| map_sqlite_err("read bot query row", &err))?;
                    items.push(raw.into_summary()?);
                }

                let has_more = items.len() > q.limit;
                if has_more {
                    items.truncate(q.limit);
                }
                let next_cursor = if has_more {
                    items.last().map(|last| BotCursor {
                        updated_at: last.updated_at,
                        id: last.id.clone(),
                    })
                } else {
                    None
                };
                Ok(BotPage { items, next_cursor })
            })
            .await
    }
}

struct RawBotRecord {
    id: String,
    owner: Option<String>,
    name: String,
    role: String,
    instructions: Option<String>,
    policy_json: String,
    model: Option<String>,
    reasoning_effort: Option<String>,
    labels_json: String,
    status: String,
    status_note: Option<String>,
    compacted_through_id: i64,
    compacted_summary: Option<String>,
    anchor_json: Option<String>,
    usage_calls: i64,
    usage_input_tokens: i64,
    usage_cached_read: i64,
    usage_cached_write: i64,
    usage_output_tokens: i64,
    usage_reasoning_tokens: i64,
    usage_cost_usd: f64,
    created_at: i64,
    updated_at: i64,
}

impl RawBotRecord {
    fn into_record(self) -> Result<BotRecord> {
        let id = BotId::new(self.id).map_err(|err| {
            KernelError::store(
                StoreErrorKind::Serialization,
                format!("corrupt bot id: {err}"),
            )
        })?;
        let owner = self.owner.map(SourceId::new).transpose().map_err(|err| {
            KernelError::store(
                StoreErrorKind::Serialization,
                format!("corrupt bot owner: {err}"),
            )
        })?;
        let reasoning_effort = decode_opt_reasoning_effort(self.reasoning_effort.as_deref())?;
        let labels: BTreeMap<String, String> = serde_json::from_str(&self.labels_json)
            .map_err(|err| map_json_err("deserialize bot labels", &err))?;
        let status = decode_bot_status(&self.status)?;
        let policy: BotPolicy = serde_json::from_str(&self.policy_json)
            .map_err(|err| map_json_err("deserialize bot policy", &err))?;
        let anchor: Option<BotAnchor> = self
            .anchor_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|err| map_json_err("deserialize bot anchor", &err))?;
        Ok(BotRecord {
            id,
            owner,
            name: self.name,
            role: self.role,
            instructions: self.instructions,
            policy,
            model: self.model,
            reasoning_effort,
            labels,
            status,
            status_note: self.status_note,
            compacted_through_id: i64_to_u64_sat(self.compacted_through_id),
            compacted_summary: self.compacted_summary,
            anchor,
            total_usage: UsageSummary {
                calls: i64_to_u64_sat(self.usage_calls),
                input_tokens: i64_to_u64_sat(self.usage_input_tokens),
                cached_read_tokens: i64_to_u64_sat(self.usage_cached_read),
                cached_write_tokens: i64_to_u64_sat(self.usage_cached_write),
                output_tokens: i64_to_u64_sat(self.usage_output_tokens),
                reasoning_tokens: i64_to_u64_sat(self.usage_reasoning_tokens),
                cost_usd: self.usage_cost_usd,
            },
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

fn read_bot_record_row(row: &Row<'_>) -> rusqlite::Result<RawBotRecord> {
    Ok(RawBotRecord {
        id: row.get(0)?,
        owner: row.get(1)?,
        name: row.get(2)?,
        role: row.get(3)?,
        instructions: row.get(4)?,
        policy_json: row.get(5)?,
        model: row.get(6)?,
        reasoning_effort: row.get(7)?,
        labels_json: row.get(8)?,
        status: row.get(9)?,
        status_note: row.get(10)?,
        compacted_through_id: row.get(11)?,
        compacted_summary: row.get(12)?,
        anchor_json: row.get(13)?,
        usage_calls: row.get(14)?,
        usage_input_tokens: row.get(15)?,
        usage_cached_read: row.get(16)?,
        usage_cached_write: row.get(17)?,
        usage_output_tokens: row.get(18)?,
        usage_reasoning_tokens: row.get(19)?,
        usage_cost_usd: row.get(20)?,
        created_at: row.get(21)?,
        updated_at: row.get(22)?,
    })
}

struct RawBotSummary {
    id: String,
    owner: Option<String>,
    name: String,
    role: String,
    model: Option<String>,
    reasoning_effort: Option<String>,
    labels_json: String,
    policy_json: String,
    status: String,
    status_note: Option<String>,
    updated_at: i64,
}

impl RawBotSummary {
    fn into_summary(self) -> Result<BotSummary> {
        let id = BotId::new(self.id).map_err(|err| {
            KernelError::store(
                StoreErrorKind::Serialization,
                format!("corrupt bot id: {err}"),
            )
        })?;
        let owner = self.owner.map(SourceId::new).transpose().map_err(|err| {
            KernelError::store(
                StoreErrorKind::Serialization,
                format!("corrupt bot owner: {err}"),
            )
        })?;
        let labels: BTreeMap<String, String> = serde_json::from_str(&self.labels_json)
            .map_err(|err| map_json_err("deserialize bot summary labels", &err))?;
        let policy: BotPolicy = serde_json::from_str(&self.policy_json)
            .map_err(|err| map_json_err("deserialize bot summary policy", &err))?;
        Ok(BotSummary {
            id,
            owner,
            name: self.name,
            role: self.role,
            model: self.model,
            reasoning_effort: decode_opt_reasoning_effort(self.reasoning_effort.as_deref())?,
            labels,
            mounted_groups: policy.mounted_groups_summary(),
            mounted_skills: policy.mounted_skills_summary(),
            status: decode_bot_status(&self.status)?,
            status_note: self.status_note,
            updated_at: self.updated_at,
        })
    }
}

fn read_bot_summary_row(row: &Row<'_>) -> rusqlite::Result<RawBotSummary> {
    Ok(RawBotSummary {
        id: row.get(0)?,
        owner: row.get(1)?,
        name: row.get(2)?,
        role: row.get(3)?,
        model: row.get(4)?,
        reasoning_effort: row.get(5)?,
        labels_json: row.get(6)?,
        policy_json: row.get(7)?,
        status: row.get(8)?,
        status_note: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

fn decode_opt_reasoning_effort(raw: Option<&str>) -> Result<Option<ReasoningEffort>> {
    raw.map(|s| {
        s.parse::<ReasoningEffort>().map_err(|err| {
            KernelError::store(
                StoreErrorKind::Serialization,
                format!("corrupt bot reasoning_effort: {err}"),
            )
        })
    })
    .transpose()
}
