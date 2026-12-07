// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SQLite-backed [`Telemetry`] sink pairing a lock-free bounded hot-path channel + background
//! micro-batch group-commit flusher with read-your-own-writes flush barriers and indexed SQL
//! time-window queries & aggregations.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use kernel::telemetry::{
    MetricsPoint, MetricsSnapshot, Telemetry, TelemetryEntry, TelemetryPruneReport, TraceRecord,
    Usage, UsageRecord, UsageSummary,
};
use kernel::{KernelError, Result, StoreErrorKind};
use proto::Value;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Transaction, params, params_from_iter};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::warn;

use crate::sqlite::codec::{
    i64_to_u64_sat, map_json_err, map_sqlite_err, prefix_upper_bound, u64_to_i64_sat,
    usize_to_i64_sat,
};
use crate::sqlite::db::SqliteDb;

const TELEMETRY_CHANNEL_CAPACITY: usize = 4_096;
const TELEMETRY_BATCH_SIZE: usize = 64;
const TELEMETRY_FLUSH_INTERVAL: Duration = Duration::from_millis(200);
const TELEMETRY_PRUNE_BATCH_SIZE: usize = 2_000;

enum TelemetryCmd {
    Record(Box<TelemetryEntry>),
    Flush(oneshot::Sender<Result<()>>),
    Shutdown(oneshot::Sender<Result<()>>),
}

/// Durable SQLite implementation of [`Telemetry`] with asynchronous micro-batch commits and
/// managed graceful drain/shutdown lifecycle.
#[derive(Clone)]
pub struct SqliteTelemetry {
    db: SqliteDb,
    tx: mpsc::Sender<TelemetryCmd>,
    dropped: Arc<AtomicU64>,
    enqueued_seq: Arc<AtomicU64>,
    flushed_seq: Arc<AtomicU64>,
    task: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl std::fmt::Debug for SqliteTelemetry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteTelemetry")
            .field("db", &self.db)
            .field("dropped", &self.dropped.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl SqliteTelemetry {
    /// Spawns the managed background micro-batch writer task bound to `db`.
    #[must_use]
    pub fn spawn(db: SqliteDb) -> Self {
        let (tx, rx) = mpsc::channel(TELEMETRY_CHANNEL_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let enqueued_seq = Arc::new(AtomicU64::new(0));
        let flushed_seq = Arc::new(AtomicU64::new(0));
        let handle = tokio::spawn(run_batcher_loop(db.clone(), rx, Arc::clone(&dropped)));
        Self {
            db,
            tx,
            dropped,
            enqueued_seq,
            flushed_seq,
            task: Arc::new(Mutex::new(Some(handle))),
        }
    }

    /// Number of telemetry records dropped due to channel saturation or failed batch commits.
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Flushes remaining buffered telemetry and terminates the background batcher task so no
    /// further writes occur after shutdown WAL checkpointing.
    pub async fn shutdown(&self) -> Result<()> {
        let target = self.enqueued_seq.load(Ordering::Acquire);
        let (reply_tx, reply_rx) = oneshot::channel();
        let outcome = if self.tx.send(TelemetryCmd::Shutdown(reply_tx)).await.is_ok() {
            match reply_rx.await {
                Ok(res) => res,
                Err(_) => Ok(()),
            }
        } else {
            Ok(())
        };
        if let Some(handle) = self.task.lock().await.take()
            && let Err(err) = handle.await
        {
            warn!(error = %err, "sqlite telemetry batcher task join error during shutdown");
        }
        if outcome.is_ok() {
            self.flushed_seq.fetch_max(target, Ordering::Release);
        }
        outcome
    }

    async fn flush_if_dirty(&self) -> Result<()> {
        if self.flushed_seq.load(Ordering::Acquire) < self.enqueued_seq.load(Ordering::Acquire) {
            self.flush().await?;
        }
        Ok(())
    }
}

#[async_trait]
impl Telemetry for SqliteTelemetry {
    fn record(&self, entry: TelemetryEntry) {
        self.enqueued_seq.fetch_add(1, Ordering::AcqRel);
        if self
            .tx
            .try_send(TelemetryCmd::Record(Box::new(entry)))
            .is_err()
        {
            let count = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if count == 1 || count.is_multiple_of(256) {
                warn!(
                    dropped_total = count,
                    "sqlite telemetry channel saturated or stopped; dropping telemetry record"
                );
            }
        }
    }

    async fn query_metrics(
        &self,
        start_ms: i64,
        end_ms: i64,
        limit: usize,
    ) -> Result<Vec<MetricsPoint>> {
        if limit == 0 || start_ms > end_ms {
            return Ok(Vec::new());
        }
        self.flush_if_dirty().await?;
        let lim = usize_to_i64_sat(limit);
        self.db
            .read(move |conn| {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT created_at, snapshot_json
                         FROM telemetry_metrics
                         WHERE created_at >= ?1 AND created_at <= ?2
                         ORDER BY created_at ASC, seq ASC
                         LIMIT ?3",
                    )
                    .map_err(|err| map_sqlite_err("prepare query_metrics", &err))?;
                let rows = stmt
                    .query_map(params![start_ms, end_ms, lim], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(|err| map_sqlite_err("query_metrics", &err))?;
                let mut out = Vec::new();
                for item in rows {
                    let (created_at, snap_json) =
                        item.map_err(|err| map_sqlite_err("read metrics row", &err))?;
                    let snapshot: MetricsSnapshot = serde_json::from_str(&snap_json)
                        .map_err(|err| map_json_err("deserialize metrics snapshot", &err))?;
                    out.push(MetricsPoint {
                        created_at,
                        snapshot,
                    });
                }
                Ok(out)
            })
            .await
    }

    async fn query_usage(
        &self,
        start_ms: i64,
        end_ms: i64,
        caller_prefix: Option<&str>,
        limit: usize,
    ) -> Result<Vec<UsageRecord>> {
        if limit == 0 || start_ms > end_ms {
            return Ok(Vec::new());
        }
        self.flush_if_dirty().await?;
        let prefix = caller_prefix.filter(|p| !p.is_empty()).map(str::to_owned);
        let lim = usize_to_i64_sat(limit);

        self.db
            .read(move |conn| {
                let mut sql = String::from(
                    "SELECT created_at, caller, model, vendor, input_tokens, cached_read_tokens,
                            cached_write_tokens, output_tokens, reasoning_tokens, cost_usd,
                            ttft_ms, latency_ms
                     FROM telemetry_usage
                     WHERE created_at >= ? AND created_at <= ?",
                );
                let mut binds = vec![SqlValue::Integer(start_ms), SqlValue::Integer(end_ms)];
                append_prefix_clause(&mut sql, &mut binds, "caller", prefix.as_deref());
                sql.push_str(" ORDER BY created_at ASC, seq ASC LIMIT ?");
                binds.push(SqlValue::Integer(lim));

                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|err| map_sqlite_err("prepare query_usage", &err))?;
                let rows = stmt
                    .query_map(params_from_iter(binds), |row| {
                        let ttft: Option<i64> = row.get(10)?;
                        Ok(UsageRecord {
                            created_at: row.get(0)?,
                            caller: row.get(1)?,
                            usage: Usage {
                                model: row.get(2)?,
                                vendor: row.get(3)?,
                                input_tokens: i64_to_u64_sat(row.get(4)?),
                                cached_read_tokens: i64_to_u64_sat(row.get(5)?),
                                cached_write_tokens: i64_to_u64_sat(row.get(6)?),
                                output_tokens: i64_to_u64_sat(row.get(7)?),
                                reasoning_tokens: i64_to_u64_sat(row.get(8)?),
                                cost_usd: row.get(9)?,
                                ttft_ms: ttft.map(i64_to_u64_sat),
                                latency_ms: i64_to_u64_sat(row.get(11)?),
                            },
                        })
                    })
                    .map_err(|err| map_sqlite_err("query_usage", &err))?;

                let mut out = Vec::new();
                for item in rows {
                    out.push(item.map_err(|err| map_sqlite_err("read usage row", &err))?);
                }
                Ok(out)
            })
            .await
    }

    async fn summarize_usage(
        &self,
        start_ms: i64,
        end_ms: i64,
        caller_prefix: Option<&str>,
    ) -> Result<UsageSummary> {
        if start_ms > end_ms {
            return Ok(UsageSummary::default());
        }
        self.flush_if_dirty().await?;
        let prefix = caller_prefix.filter(|p| !p.is_empty()).map(str::to_owned);

        self.db
            .read(move |conn| {
                let mut sql = String::from(
                    "SELECT COUNT(*),
                            COALESCE(SUM(input_tokens), 0),
                            COALESCE(SUM(cached_read_tokens), 0),
                            COALESCE(SUM(cached_write_tokens), 0),
                            COALESCE(SUM(output_tokens), 0),
                            COALESCE(SUM(reasoning_tokens), 0),
                            COALESCE(SUM(cost_usd_sanitized), 0.0)
                     FROM telemetry_usage
                     WHERE created_at >= ? AND created_at <= ?",
                );
                let mut binds = vec![SqlValue::Integer(start_ms), SqlValue::Integer(end_ms)];
                append_prefix_clause(&mut sql, &mut binds, "caller", prefix.as_deref());

                conn.query_row(&sql, params_from_iter(binds), |row| {
                    Ok(UsageSummary {
                        calls: i64_to_u64_sat(row.get(0)?),
                        input_tokens: i64_to_u64_sat(row.get(1)?),
                        cached_read_tokens: i64_to_u64_sat(row.get(2)?),
                        cached_write_tokens: i64_to_u64_sat(row.get(3)?),
                        output_tokens: i64_to_u64_sat(row.get(4)?),
                        reasoning_tokens: i64_to_u64_sat(row.get(5)?),
                        cost_usd: row.get(6)?,
                    })
                })
                .map_err(|err| map_sqlite_err("summarize_usage", &err))
            })
            .await
    }

    async fn query_traces(
        &self,
        start_ms: i64,
        end_ms: i64,
        kind_prefix: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TraceRecord>> {
        if limit == 0 || start_ms > end_ms {
            return Ok(Vec::new());
        }
        self.flush_if_dirty().await?;
        let prefix = kind_prefix.filter(|p| !p.is_empty()).map(str::to_owned);
        let lim = usize_to_i64_sat(limit);

        self.db
            .read(move |conn| {
                let mut sql = String::from(
                    "SELECT created_at, kind, payload_json
                     FROM telemetry_traces
                     WHERE created_at >= ? AND created_at <= ?",
                );
                let mut binds = vec![SqlValue::Integer(start_ms), SqlValue::Integer(end_ms)];
                append_prefix_clause(&mut sql, &mut binds, "kind", prefix.as_deref());
                sql.push_str(" ORDER BY created_at ASC, seq ASC LIMIT ?");
                binds.push(SqlValue::Integer(lim));

                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|err| map_sqlite_err("prepare query_traces", &err))?;
                let rows = stmt
                    .query_map(params_from_iter(binds), |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    })
                    .map_err(|err| map_sqlite_err("query_traces", &err))?;

                let mut out = Vec::new();
                for item in rows {
                    let (created_at, kind, payload_json) =
                        item.map_err(|err| map_sqlite_err("read trace row", &err))?;
                    let payload: Value = serde_json::from_str(&payload_json)
                        .map_err(|err| map_json_err("deserialize trace payload", &err))?;
                    out.push(TraceRecord {
                        created_at,
                        kind,
                        payload,
                    });
                }
                Ok(out)
            })
            .await
    }

    async fn prune_before(&self, cutoff_ms: i64) -> Result<TelemetryPruneReport> {
        self.flush_if_dirty().await?;
        let metrics_removed =
            prune_table_batched(&self.db, TelemetryTable::Metrics, cutoff_ms).await?;
        let usage_removed = prune_table_batched(&self.db, TelemetryTable::Usage, cutoff_ms).await?;
        let traces_removed =
            prune_table_batched(&self.db, TelemetryTable::Traces, cutoff_ms).await?;
        Ok(TelemetryPruneReport {
            metrics_removed,
            usage_removed,
            traces_removed,
        })
    }

    async fn flush(&self) -> Result<()> {
        let target = self.enqueued_seq.load(Ordering::Acquire);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(TelemetryCmd::Flush(reply_tx))
            .await
            .map_err(|_| {
                KernelError::store(
                    StoreErrorKind::Unavailable,
                    "sqlite telemetry batcher task is stopped",
                )
            })?;
        let res = reply_rx.await.map_err(|_| {
            KernelError::store(
                StoreErrorKind::Unavailable,
                "sqlite telemetry flush barrier dropped",
            )
        })?;
        if res.is_ok() {
            self.flushed_seq.fetch_max(target, Ordering::Release);
        }
        res
    }
}

fn append_prefix_clause(
    sql: &mut String,
    binds: &mut Vec<SqlValue>,
    col: &str,
    prefix: Option<&str>,
) {
    let Some(p) = prefix else {
        return;
    };
    if let Some(upper) = prefix_upper_bound(p) {
        sql.push_str(" AND ");
        sql.push_str(col);
        sql.push_str(" >= ? AND ");
        sql.push_str(col);
        sql.push_str(" < ?");
        binds.push(SqlValue::Text(p.to_owned()));
        binds.push(SqlValue::Text(upper));
    } else {
        sql.push_str(" AND ");
        sql.push_str(col);
        sql.push_str(" >= ?");
        binds.push(SqlValue::Text(p.to_owned()));
    }
}

async fn run_batcher_loop(
    db: SqliteDb,
    mut rx: mpsc::Receiver<TelemetryCmd>,
    dropped: Arc<AtomicU64>,
) {
    let mut pending: Vec<TelemetryEntry> = Vec::with_capacity(TELEMETRY_BATCH_SIZE);
    let mut waiters: Vec<oneshot::Sender<Result<()>>> = Vec::new();
    let mut tick = tokio::time::interval(TELEMETRY_FLUSH_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            maybe_cmd = rx.recv() => {
                match maybe_cmd {
                    Some(TelemetryCmd::Record(entry)) => {
                        pending.push(*entry);
                        let shutdown = drain_ready_commands(&mut rx, &mut pending, &mut waiters);
                        if shutdown || pending.len() >= TELEMETRY_BATCH_SIZE || !waiters.is_empty() {
                            commit_batch(&db, &mut pending, &mut waiters, &dropped).await;
                        }
                        if shutdown {
                            break;
                        }
                    }
                    Some(TelemetryCmd::Flush(reply)) => {
                        waiters.push(reply);
                        let shutdown = drain_ready_commands(&mut rx, &mut pending, &mut waiters);
                        commit_batch(&db, &mut pending, &mut waiters, &dropped).await;
                        if shutdown {
                            break;
                        }
                    }
                    Some(TelemetryCmd::Shutdown(reply)) => {
                        waiters.push(reply);
                        drain_all_on_shutdown(&mut rx, &mut pending, &mut waiters);
                        commit_batch(&db, &mut pending, &mut waiters, &dropped).await;
                        break;
                    }
                    None => {
                        if !pending.is_empty() || !waiters.is_empty() {
                            commit_batch(&db, &mut pending, &mut waiters, &dropped).await;
                        }
                        break;
                    }
                }
            }
            _ = tick.tick(), if !pending.is_empty() => {
                commit_batch(&db, &mut pending, &mut waiters, &dropped).await;
            }
        }
    }
}

fn drain_ready_commands(
    rx: &mut mpsc::Receiver<TelemetryCmd>,
    pending: &mut Vec<TelemetryEntry>,
    waiters: &mut Vec<oneshot::Sender<Result<()>>>,
) -> bool {
    let mut shutdown = false;
    while pending.len() < TELEMETRY_BATCH_SIZE {
        match rx.try_recv() {
            Ok(TelemetryCmd::Record(entry)) => pending.push(*entry),
            Ok(TelemetryCmd::Flush(reply)) => waiters.push(reply),
            Ok(TelemetryCmd::Shutdown(reply)) => {
                waiters.push(reply);
                shutdown = true;
                break;
            }
            Err(_) => break,
        }
    }
    if shutdown {
        drain_all_on_shutdown(rx, pending, waiters);
    }
    shutdown
}

fn drain_all_on_shutdown(
    rx: &mut mpsc::Receiver<TelemetryCmd>,
    pending: &mut Vec<TelemetryEntry>,
    waiters: &mut Vec<oneshot::Sender<Result<()>>>,
) {
    while let Ok(cmd) = rx.try_recv() {
        match cmd {
            TelemetryCmd::Record(entry) => pending.push(*entry),
            TelemetryCmd::Flush(reply) | TelemetryCmd::Shutdown(reply) => waiters.push(reply),
        }
    }
}

async fn commit_batch(
    db: &SqliteDb,
    pending: &mut Vec<TelemetryEntry>,
    waiters: &mut Vec<oneshot::Sender<Result<()>>>,
    dropped: &AtomicU64,
) {
    let batch_len = u64::try_from(pending.len()).unwrap_or(u64::MAX);
    let outcome = if pending.is_empty() {
        Ok(())
    } else {
        let batch = std::mem::take(pending);
        db.write_tx(move |tx| insert_telemetry_batch(tx, &batch))
            .await
    };

    if let Err(ref err) = outcome {
        if batch_len > 0 {
            let total = dropped.fetch_add(batch_len, Ordering::Relaxed) + batch_len;
            warn!(
                error = %err,
                dropped_batch = batch_len,
                dropped_total = total,
                "sqlite telemetry batch commit failed"
            );
        } else {
            warn!(error = %err, "sqlite telemetry batch commit failed");
        }
    }
    for waiter in waiters.drain(..) {
        let _ = waiter.send(match &outcome {
            Ok(()) => Ok(()),
            Err(err) => Err(KernelError::store(
                StoreErrorKind::Internal,
                format!("telemetry batch flush failed: {err}"),
            )),
        });
    }
}

fn insert_telemetry_batch(tx: &Transaction<'_>, batch: &[TelemetryEntry]) -> Result<()> {
    let mut metrics_stmt = tx
        .prepare_cached("INSERT INTO telemetry_metrics (created_at, snapshot_json) VALUES (?1, ?2)")
        .map_err(|err| map_sqlite_err("prepare insert metrics", &err))?;
    let mut usage_stmt = tx
        .prepare_cached(
            "INSERT INTO telemetry_usage (
                created_at, caller, model, vendor, input_tokens, cached_read_tokens,
                cached_write_tokens, output_tokens, reasoning_tokens, cost_usd,
                cost_usd_sanitized, ttft_ms, latency_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        )
        .map_err(|err| map_sqlite_err("prepare insert usage", &err))?;
    let mut trace_stmt = tx
        .prepare_cached(
            "INSERT INTO telemetry_traces (created_at, kind, payload_json) VALUES (?1, ?2, ?3)",
        )
        .map_err(|err| map_sqlite_err("prepare insert trace", &err))?;

    for entry in batch {
        match entry {
            TelemetryEntry::Metrics {
                snapshot,
                created_at,
            } => {
                let json = serde_json::to_string(snapshot)
                    .map_err(|err| map_json_err("serialize metrics snapshot", &err))?;
                metrics_stmt
                    .execute(params![created_at, json])
                    .map_err(|err| map_sqlite_err("insert metrics", &err))?;
            }
            TelemetryEntry::Usage {
                caller,
                usage,
                created_at,
            } => {
                let raw_cost = usage.cost_usd.filter(|c| c.is_finite());
                let sanitized_cost = usage.sanitized_cost_usd();
                usage_stmt
                    .execute(params![
                        created_at,
                        caller,
                        usage.model,
                        usage.vendor,
                        u64_to_i64_sat(usage.input_tokens),
                        u64_to_i64_sat(usage.cached_read_tokens),
                        u64_to_i64_sat(usage.cached_write_tokens),
                        u64_to_i64_sat(usage.output_tokens),
                        u64_to_i64_sat(usage.reasoning_tokens),
                        raw_cost,
                        sanitized_cost,
                        usage.ttft_ms.map(u64_to_i64_sat),
                        u64_to_i64_sat(usage.latency_ms),
                    ])
                    .map_err(|err| map_sqlite_err("insert usage", &err))?;
            }
            TelemetryEntry::Trace {
                kind,
                payload,
                created_at,
            } => {
                let json = serde_json::to_string(payload)
                    .map_err(|err| map_json_err("serialize trace payload", &err))?;
                trace_stmt
                    .execute(params![created_at, kind, json])
                    .map_err(|err| map_sqlite_err("insert trace", &err))?;
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum TelemetryTable {
    Metrics,
    Usage,
    Traces,
}

impl TelemetryTable {
    const fn delete_batch_sql(self) -> &'static str {
        match self {
            Self::Metrics => {
                "DELETE FROM telemetry_metrics
                 WHERE seq IN (
                     SELECT seq FROM telemetry_metrics
                     WHERE created_at < ?1
                     ORDER BY created_at ASC, seq ASC
                     LIMIT ?2
                 )"
            }
            Self::Usage => {
                "DELETE FROM telemetry_usage
                 WHERE seq IN (
                     SELECT seq FROM telemetry_usage
                     WHERE created_at < ?1
                     ORDER BY created_at ASC, seq ASC
                     LIMIT ?2
                 )"
            }
            Self::Traces => {
                "DELETE FROM telemetry_traces
                 WHERE seq IN (
                     SELECT seq FROM telemetry_traces
                     WHERE created_at < ?1
                     ORDER BY created_at ASC, seq ASC
                     LIMIT ?2
                 )"
            }
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Metrics => "prune telemetry_metrics",
            Self::Usage => "prune telemetry_usage",
            Self::Traces => "prune telemetry_traces",
        }
    }
}

async fn prune_table_batched(db: &SqliteDb, table: TelemetryTable, cutoff_ms: i64) -> Result<u64> {
    let batch_limit = usize_to_i64_sat(TELEMETRY_PRUNE_BATCH_SIZE);
    let mut total_removed = 0_u64;
    loop {
        let removed = db
            .write_tx(move |tx| {
                let mut stmt = tx
                    .prepare_cached(table.delete_batch_sql())
                    .map_err(|err| map_sqlite_err(table.label(), &err))?;
                stmt.execute(params![cutoff_ms, batch_limit])
                    .map_err(|err| map_sqlite_err(table.label(), &err))
            })
            .await?;
        total_removed = total_removed.saturating_add(u64::try_from(removed).unwrap_or(u64::MAX));
        if removed < TELEMETRY_PRUNE_BATCH_SIZE {
            return Ok(total_removed);
        }
        tokio::task::yield_now().await;
    }
}
