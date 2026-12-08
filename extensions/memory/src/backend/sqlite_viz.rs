// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Focused SQLite read-only visualization queries (`memory.graph`, `memory.entity.list`,
//! `memory.episode.list`) backing [`crate::backend::SqliteBackend`].

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::Connection;
use rusqlite::types::Value as SqlValue;

use crate::backend::sqlite::{
    MEMORY_SELECT_COLS, append_bank_pattern_sql, decode_episode_row, decode_memory_row,
};
use crate::bank::validate_bank_pattern;
use crate::contract::{
    EdgeKind, EntitySummary, EpisodeRecord, MemoryEdgeRecord, MemoryEntityLink,
    MemoryEntityListRequest, MemoryEntityListResponse, MemoryEpisodeListRequest,
    MemoryEpisodeListResponse, MemoryError, MemoryGraphRequest, MemoryGraphResponse, MemoryRecord,
    Result,
};

const DEFAULT_GRAPH_MAX_NODES: usize = 120;
const MAX_GRAPH_NODES: usize = 500;
const DEFAULT_PAGE_LIMIT: usize = 50;
const MAX_PAGE_LIMIT: usize = 200;
const SQL_IN_CHUNK_SIZE: usize = 500;

pub(super) fn query_graph_sync(
    conn: &Connection,
    req: &MemoryGraphRequest,
) -> Result<MemoryGraphResponse> {
    if let Some(ref bank) = req.bank {
        validate_bank_pattern(bank)?;
    }
    let max_nodes = req
        .max_nodes
        .unwrap_or(DEFAULT_GRAPH_MAX_NODES)
        .clamp(1, MAX_GRAPH_NODES);

    let (where_sql, base_bound) = build_graph_where(req);
    let total_nodes = count_rows(conn, "memories m", &where_sql, &base_bound)?;

    let mut page_bound = base_bound;
    let limit_idx = page_bound.len() + 1;
    page_bound.push(SqlValue::Integer(i64::try_from(max_nodes).unwrap_or(500)));

    let nodes_sql = format!(
        "SELECT {MEMORY_SELECT_COLS}
         FROM memories m
         {where_sql}
         ORDER BY m.ingested_at_ms DESC, m.id DESC
         LIMIT ?{limit_idx}"
    );
    let mut stmt = conn
        .prepare(&nodes_sql)
        .map_err(|err| MemoryError::Storage(format!("prepare memory.graph nodes: {err}")))?;
    let nodes: Vec<MemoryRecord> = stmt
        .query_map(rusqlite::params_from_iter(page_bound), decode_memory_row)
        .map_err(|err| MemoryError::Storage(format!("query memory.graph nodes: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect memory.graph nodes: {err}")))?;
    drop(stmt);

    let truncated = total_nodes > u64::try_from(nodes.len()).unwrap_or(u64::MAX);
    if nodes.is_empty() {
        return Ok(MemoryGraphResponse {
            nodes,
            edges: Vec::new(),
            entities: Vec::new(),
            memory_entities: Vec::new(),
            truncated,
            total_nodes,
        });
    }

    let node_ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    let node_id_set: HashSet<&str> = node_ids.iter().copied().collect();
    let edges = load_graph_edges(conn, &node_ids, &node_id_set, &req.edge_kinds)?;
    let (memory_entities, entities) = load_graph_entities(conn, &node_ids)?;

    Ok(MemoryGraphResponse {
        nodes,
        edges,
        entities,
        memory_entities,
        truncated,
        total_nodes,
    })
}

pub(super) fn list_entities_sync(
    conn: &Connection,
    req: &MemoryEntityListRequest,
) -> Result<MemoryEntityListResponse> {
    if let Some(ref bank) = req.bank {
        validate_bank_pattern(bank)?;
    }
    let limit = req
        .limit
        .unwrap_or(DEFAULT_PAGE_LIMIT)
        .clamp(1, MAX_PAGE_LIMIT);
    let query_needle = req
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);

    let (where_sql, bound) = build_entity_where(req);
    if let Some(needle) = query_needle {
        list_entities_with_query(conn, &where_sql, bound, &needle, limit, req.offset)
    } else {
        list_entities_paginated_sql(conn, &where_sql, bound, limit, req.offset)
    }
}

pub(super) fn list_episodes_sync(
    conn: &Connection,
    req: &MemoryEpisodeListRequest,
) -> Result<MemoryEpisodeListResponse> {
    let resolved_stream = resolve_episode_stream(req)?;
    let limit = req
        .limit
        .unwrap_or(DEFAULT_PAGE_LIMIT)
        .clamp(1, MAX_PAGE_LIMIT);

    let mut clauses: Vec<String> = Vec::new();
    let mut bound: Vec<SqlValue> = Vec::new();
    if let Some(stream) = resolved_stream {
        let idx = bound.len() + 1;
        bound.push(SqlValue::Text(stream));
        clauses.push(format!("stream_key = ?{idx}"));
    }
    if let Some(status) = req
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let idx = bound.len() + 1;
        bound.push(SqlValue::Text(status.to_owned()));
        clauses.push(format!("LOWER(status) = LOWER(?{idx})"));
    }
    if let Some(since_ms) = req.since_ms {
        let idx = bound.len() + 1;
        bound.push(SqlValue::Integer(since_ms));
        clauses.push(format!("ended_at_ms >= ?{idx}"));
    }
    if let Some(until_ms) = req.until_ms {
        let idx = bound.len() + 1;
        bound.push(SqlValue::Integer(until_ms));
        clauses.push(format!("started_at_ms <= ?{idx}"));
    }

    let where_sql = format_where(&clauses);
    let total = count_rows(conn, "episodes", &where_sql, &bound)?;

    let limit_idx = bound.len() + 1;
    bound.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(200)));
    let offset_idx = bound.len() + 1;
    bound.push(SqlValue::Integer(
        i64::try_from(req.offset).unwrap_or(i64::MAX),
    ));

    let sql = format!(
        "SELECT id, stream_key, bot_id, channel_id, start_event_id, end_event_id,
                started_at_ms, ended_at_ms, summary, tags_json, status
         FROM episodes
         {where_sql}
         ORDER BY ended_at_ms DESC, end_event_id DESC, id DESC
         LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare memory.episode.list: {err}")))?;
    let episodes: Vec<EpisodeRecord> = stmt
        .query_map(rusqlite::params_from_iter(bound), decode_episode_row)
        .map_err(|err| MemoryError::Storage(format!("query memory.episode.list: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect memory.episode.list: {err}")))?;

    let shown_end = u64::try_from(req.offset.saturating_add(episodes.len())).unwrap_or(u64::MAX);
    Ok(MemoryEpisodeListResponse {
        episodes,
        has_more: shown_end < total,
        total,
    })
}

fn build_graph_where(req: &MemoryGraphRequest) -> (String, Vec<SqlValue>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut bound: Vec<SqlValue> = Vec::new();
    if !req.include_historical {
        clauses.push("m.valid_to_ms IS NULL".to_owned());
    }
    if let Some(ref bank) = req.bank {
        append_bank_pattern_sql(bank, &mut clauses, &mut bound);
    }
    if let Some(kind) = req.kind {
        let idx = bound.len() + 1;
        bound.push(SqlValue::Text(kind.as_str().to_owned()));
        clauses.push(format!("m.kind = ?{idx}"));
    }
    if let Some(since_ms) = req.since_ms {
        let idx = bound.len() + 1;
        bound.push(SqlValue::Integer(since_ms));
        clauses.push(format!(
            "COALESCE(m.valid_from_ms, m.ingested_at_ms) >= ?{idx}"
        ));
    }
    if let Some(until_ms) = req.until_ms {
        let idx = bound.len() + 1;
        bound.push(SqlValue::Integer(until_ms));
        clauses.push(format!(
            "COALESCE(m.valid_from_ms, m.ingested_at_ms) <= ?{idx}"
        ));
    }
    (format_where(&clauses), bound)
}

fn load_graph_edges(
    conn: &Connection,
    node_ids: &[&str],
    node_id_set: &HashSet<&str>,
    edge_kinds: &[EdgeKind],
) -> Result<Vec<MemoryEdgeRecord>> {
    let src_placeholders = numbered_placeholders(1, node_ids.len());
    let mut bound: Vec<SqlValue> = node_ids
        .iter()
        .map(|id| SqlValue::Text((*id).to_owned()))
        .collect();

    let kind_clause = if edge_kinds.is_empty() {
        String::new()
    } else {
        let start = bound.len() + 1;
        for kind in edge_kinds {
            bound.push(SqlValue::Text(kind.as_str().to_owned()));
        }
        let ph = numbered_placeholders(start, edge_kinds.len());
        format!(" AND edge_kind IN ({ph})")
    };

    let sql = format!(
        "SELECT src_id, dst_id, edge_kind, weight, created_at_ms
         FROM memory_edges
         WHERE src_id IN ({src_placeholders}){kind_clause}
         ORDER BY created_at_ms DESC, src_id ASC, dst_id ASC, edge_kind ASC"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare memory.graph edges: {err}")))?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(bound))
        .map_err(|err| MemoryError::Storage(format!("query memory.graph edges: {err}")))?;

    let mut edges = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| MemoryError::Storage(format!("next memory.graph edge: {err}")))?
    {
        let src_id: String = row
            .get(0)
            .map_err(|err| MemoryError::Storage(format!("read graph edge src: {err}")))?;
        let dst_id: String = row
            .get(1)
            .map_err(|err| MemoryError::Storage(format!("read graph edge dst: {err}")))?;
        if !node_id_set.contains(dst_id.as_str()) {
            continue;
        }
        let kind_str: String = row
            .get(2)
            .map_err(|err| MemoryError::Storage(format!("read graph edge kind: {err}")))?;
        let weight: f64 = row
            .get(3)
            .map_err(|err| MemoryError::Storage(format!("read graph edge weight: {err}")))?;
        let created_at_ms: i64 = row
            .get(4)
            .map_err(|err| MemoryError::Storage(format!("read graph edge ts: {err}")))?;
        if let Ok(edge_kind) = EdgeKind::parse(&kind_str) {
            #[allow(clippy::cast_possible_truncation)]
            edges.push(MemoryEdgeRecord {
                src_id,
                dst_id,
                edge_kind,
                weight: weight as f32,
                created_at_ms,
            });
        }
    }
    Ok(edges)
}

fn load_graph_entities(
    conn: &Connection,
    node_ids: &[&str],
) -> Result<(Vec<MemoryEntityLink>, Vec<EntitySummary>)> {
    let placeholders = numbered_placeholders(1, node_ids.len());
    let bound: Vec<SqlValue> = node_ids
        .iter()
        .map(|id| SqlValue::Text((*id).to_owned()))
        .collect();
    let link_sql = format!(
        "SELECT memory_id, entity_id
         FROM memory_entities
         WHERE memory_id IN ({placeholders})
         ORDER BY memory_id ASC, entity_id ASC"
    );
    let mut stmt = conn
        .prepare(&link_sql)
        .map_err(|err| MemoryError::Storage(format!("prepare memory.graph links: {err}")))?;
    let links: Vec<MemoryEntityLink> = stmt
        .query_map(rusqlite::params_from_iter(bound), |r| {
            Ok(MemoryEntityLink {
                memory_id: r.get(0)?,
                entity_id: r.get(1)?,
            })
        })
        .map_err(|err| MemoryError::Storage(format!("query memory.graph links: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect memory.graph links: {err}")))?;
    drop(stmt);

    let entity_ids: Vec<String> = links
        .iter()
        .map(|l| l.entity_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if entity_ids.is_empty() {
        return Ok((links, Vec::new()));
    }

    let entities = load_entities_by_ids(conn, &entity_ids)?;
    Ok((links, entities))
}

fn load_entities_by_ids(conn: &Connection, entity_ids: &[String]) -> Result<Vec<EntitySummary>> {
    let aliases_by_id = load_aliases_for_entity_ids(conn, entity_ids)?;
    let mut out = Vec::with_capacity(entity_ids.len());
    for chunk in entity_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let placeholders = numbered_placeholders(1, chunk.len());
        let bound: Vec<SqlValue> = chunk.iter().map(|id| SqlValue::Text(id.clone())).collect();
        let sql = format!(
            "SELECT id, canonical_name, kind, mention_count
             FROM entities
             WHERE id IN ({placeholders})"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|err| MemoryError::Storage(format!("prepare entities_by_ids: {err}")))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(bound), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .map_err(|err| MemoryError::Storage(format!("query entities_by_ids: {err}")))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|err| MemoryError::Storage(format!("collect entities_by_ids: {err}")))?;
        for (id, canonical_name, kind, mentions) in rows {
            let aliases = aliases_by_id.get(&id).cloned().unwrap_or_default();
            out.push(EntitySummary {
                id,
                canonical_name,
                kind,
                aliases,
                mention_count: u64::try_from(mentions).unwrap_or(0),
            });
        }
    }
    out.sort_by(|a, b| {
        b.mention_count
            .cmp(&a.mention_count)
            .then_with(|| a.canonical_name.cmp(&b.canonical_name))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

fn build_entity_where(req: &MemoryEntityListRequest) -> (String, Vec<SqlValue>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut bound: Vec<SqlValue> = Vec::new();
    if req.active_only || req.bank.is_some() {
        let mut mem_clauses = vec!["me.entity_id = e.id".to_owned()];
        if req.active_only {
            mem_clauses.push("m.valid_to_ms IS NULL".to_owned());
        }
        if let Some(ref bank) = req.bank {
            append_bank_pattern_sql(bank, &mut mem_clauses, &mut bound);
        }
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM memory_entities me JOIN memories m ON m.id = me.memory_id WHERE {})",
            mem_clauses.join(" AND ")
        ));
    }
    if let Some(kind) = req.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let idx = bound.len() + 1;
        bound.push(SqlValue::Text(kind.to_owned()));
        clauses.push(format!("LOWER(e.kind) = LOWER(?{idx})"));
    }
    (format_where(&clauses), bound)
}

fn list_entities_paginated_sql(
    conn: &Connection,
    where_sql: &str,
    mut bound: Vec<SqlValue>,
    limit: usize,
    offset: usize,
) -> Result<MemoryEntityListResponse> {
    let total = count_rows(conn, "entities e", where_sql, &bound)?;
    let limit_idx = bound.len() + 1;
    bound.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(200)));
    let offset_idx = bound.len() + 1;
    bound.push(SqlValue::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));

    let sql = format!(
        "SELECT e.id, e.canonical_name, e.kind, e.mention_count
         FROM entities e
         {where_sql}
         ORDER BY e.mention_count DESC, e.last_seen_ms DESC, e.id ASC
         LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare memory.entity.list: {err}")))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bound), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(|err| MemoryError::Storage(format!("query memory.entity.list: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect memory.entity.list: {err}")))?;
    drop(stmt);

    let ids: Vec<String> = rows.iter().map(|(id, _, _, _)| id.clone()).collect();
    let aliases_by_id = load_aliases_for_entity_ids(conn, &ids)?;
    let entities: Vec<EntitySummary> = rows
        .into_iter()
        .map(|(id, canonical_name, kind, mentions)| {
            let aliases = aliases_by_id.get(&id).cloned().unwrap_or_default();
            EntitySummary {
                id,
                canonical_name,
                kind,
                aliases,
                mention_count: u64::try_from(mentions).unwrap_or(0),
            }
        })
        .collect();

    let shown_end = u64::try_from(offset.saturating_add(entities.len())).unwrap_or(u64::MAX);
    Ok(MemoryEntityListResponse {
        entities,
        has_more: shown_end < total,
        total,
    })
}

fn list_entities_with_query(
    conn: &Connection,
    where_sql: &str,
    bound: Vec<SqlValue>,
    needle: &str,
    limit: usize,
    offset: usize,
) -> Result<MemoryEntityListResponse> {
    let sql = format!(
        "SELECT e.id, e.canonical_name, e.kind, e.mention_count
         FROM entities e
         {where_sql}
         ORDER BY e.mention_count DESC, e.last_seen_ms DESC, e.id ASC"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare filtered entity list: {err}")))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bound), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(|err| MemoryError::Storage(format!("query filtered entity list: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect filtered entity list: {err}")))?;
    drop(stmt);

    let ids: Vec<String> = rows.iter().map(|(id, _, _, _)| id.clone()).collect();
    let aliases_by_id = load_aliases_for_entity_ids(conn, &ids)?;

    let matched: Vec<EntitySummary> = rows
        .into_iter()
        .filter_map(|(id, canonical_name, kind, mentions)| {
            let aliases = aliases_by_id.get(&id).cloned().unwrap_or_default();
            let hit = canonical_name.to_lowercase().contains(needle)
                || aliases.iter().any(|a| a.to_lowercase().contains(needle));
            hit.then(|| EntitySummary {
                id,
                canonical_name,
                kind,
                aliases,
                mention_count: u64::try_from(mentions).unwrap_or(0),
            })
        })
        .collect();

    let total = u64::try_from(matched.len()).unwrap_or(u64::MAX);
    let has_more = matched.len() > offset.saturating_add(limit);
    let entities = matched.into_iter().skip(offset).take(limit).collect();

    Ok(MemoryEntityListResponse {
        entities,
        has_more,
        total,
    })
}

fn load_aliases_for_entity_ids(
    conn: &Connection,
    entity_ids: &[String],
) -> Result<HashMap<String, Vec<String>>> {
    if entity_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out: HashMap<String, Vec<String>> = HashMap::with_capacity(entity_ids.len());
    for chunk in entity_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let placeholders = numbered_placeholders(1, chunk.len());
        let bound: Vec<SqlValue> = chunk.iter().map(|id| SqlValue::Text(id.clone())).collect();
        let sql = format!(
            "SELECT entity_id, raw_alias
             FROM entity_aliases
             WHERE entity_id IN ({placeholders})
             ORDER BY entity_id ASC, raw_alias ASC"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|err| MemoryError::Storage(format!("prepare entity aliases batch: {err}")))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(bound), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|err| MemoryError::Storage(format!("query entity aliases batch: {err}")))?;
        for row in rows {
            let (entity_id, alias) =
                row.map_err(|err| MemoryError::Storage(format!("read entity alias batch: {err}")))?;
            out.entry(entity_id).or_default().push(alias);
        }
    }
    Ok(out)
}

fn resolve_episode_stream(req: &MemoryEpisodeListRequest) -> Result<Option<String>> {
    let explicit = match req.stream_key.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(MemoryError::InvalidArgument(
                    "stream_key must not be empty".to_owned(),
                ));
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };
    let bot_stream = req.bot_id.as_ref().map(|bot_id| format!("bot:{bot_id}"));
    match (explicit, bot_stream) {
        (Some(stream), Some(expected)) if stream != expected => Err(MemoryError::InvalidArgument(
            format!("conflicting stream_key '{stream}' and bot_id (expected '{expected}')"),
        )),
        (Some(stream), _) => Ok(Some(stream)),
        (None, Some(expected)) => Ok(Some(expected)),
        (None, None) => Ok(None),
    }
}

fn count_rows(
    conn: &Connection,
    from_sql: &str,
    where_sql: &str,
    bound: &[SqlValue],
) -> Result<u64> {
    let sql = format!("SELECT COUNT(*) FROM {from_sql} {where_sql}");
    let count: i64 = conn
        .query_row(
            &sql,
            rusqlite::params_from_iter(bound.iter().cloned()),
            |r| r.get(0),
        )
        .map_err(|err| MemoryError::Storage(format!("count rows ({from_sql}): {err}")))?;
    Ok(u64::try_from(count).unwrap_or(0))
}

fn format_where(clauses: &[String]) -> String {
    if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    }
}

fn numbered_placeholders(start: usize, count: usize) -> String {
    (start..(start + count))
        .map(|idx| format!("?{idx}"))
        .collect::<Vec<_>>()
        .join(", ")
}
