import type { StatusDotTone } from '@/design/primitives';

/**
 * Exact wire TypeScript contracts mirroring `extensions/scheduler/src/contract.rs` (`scheduler@1.0`).
 * Keep all request & response keys strictly `snake_case` to satisfy `#[serde(deny_unknown_fields)]`.
 */

export type JobStatus = 'active' | 'paused' | 'completed' | 'cancelled';
export type JobStatusFilter =
  | 'active'
  | 'paused'
  | 'active_or_paused'
  | 'completed'
  | 'cancelled'
  | 'all';
export type Priority = 'low' | 'normal' | 'high' | 'urgent';
export type QuietPolicy = 'defer' | 'run_silent' | 'bypass';
export type OverlapPolicy = 'skip' | 'coalesce' | 'queue';
export type MisfirePolicy = 'skip_stale' | 'run_once' | 'skip_all';
export type OnBotClose = 'cancel' | 'pause';
export type RunOutcome =
  | 'dispatched'
  | 'skipped_overlap'
  | 'deferred_quiet'
  | 'skipped_misfire'
  | 'skipped_idle_inactive'
  | 'failed';
export type FiredReason =
  | 'timer_elapsed'
  | 'idle_elapsed'
  | 'signal_matched'
  | 'signal_timeout'
  | 'coalesced_ready'
  | 'manual_trigger';
export type SchedulerExportFormat = 'json' | 'markdown';

export type TriggerSpec =
  | { kind: 'at'; at_ms: number }
  | { kind: 'cron'; expr: string; tz: string }
  | { kind: 'every'; interval_secs: number; jitter_secs?: number | null }
  | { kind: 'idle'; idle_secs: number; cooldown_secs: number }
  | {
      kind: 'signal';
      pattern: string;
      payload_match?: Record<string, unknown> | null;
      one_shot: boolean;
      timeout_at_ms?: number | null;
      cooldown_secs?: number | null;
    };

export type TriggerInput =
  | { kind: 'at'; at?: string; after_secs?: number }
  | { kind: 'cron'; expr: string; tz?: string }
  | { kind: 'every'; interval_secs: number; jitter_secs?: number }
  | { kind: 'idle'; idle_secs: number; cooldown_secs?: number }
  | {
      kind: 'signal';
      pattern: string;
      payload_match?: Record<string, unknown>;
      one_shot?: boolean;
      timeout_secs?: number;
      timeout_at?: string;
      cooldown_secs?: number;
    };

export type TargetSpec =
  | { kind: 'foreground'; prompt: string }
  | { kind: 'bot'; bot_id: string; prompt: string; on_bot_close?: OnBotClose }
  | {
      kind: 'ephemeral_bot';
      name: string;
      role: string;
      instructions?: string | null;
      prompt: string;
      groups?: string[] | null;
      skills?: string[] | null;
    }
  | { kind: 'signal'; slug: string; data?: unknown };

export interface JobRecord {
  id: string;
  owner_scope: string;
  created_by_actor: string;
  key?: string | null;
  title: string;
  status: JobStatus;
  pause_reason?: string | null;
  managed_by?: string | null;
  trigger: TriggerSpec;
  target: TargetSpec;
  priority: Priority;
  quiet_policy?: QuietPolicy | null;
  overlap_policy: OverlapPolicy;
  misfire_policy: MisfirePolicy;
  tags?: string[];
  metadata?: Record<string, unknown>;
  max_runs?: number | null;
  expires_at_ms?: number | null;
  next_fire_at_ms?: number | null;
  next_fire_at?: string | null;
  next_fire_in_secs?: number | null;
  pending_coalesce: boolean;
  active_ephemeral_bot_id?: string | null;
  run_count: number;
  consecutive_failures: number;
  last_fired_at_ms?: number | null;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface JobRunRecord {
  run_id: string;
  job_id: string;
  scheduled_for_ms: number;
  fired_at_ms: number;
  outcome: RunOutcome;
  fired_reason: FiredReason;
  idempotency_key: string;
  receipt?: unknown;
  signal_summary?: unknown;
  error_message?: string | null;
  duration_ms: number;
}

export interface HeartbeatStatusView {
  enabled: boolean;
  job_id?: string | null;
  cron: string;
  skip_if_idle_days: number;
  next_fire_at?: string | null;
  last_fired_at_ms?: number | null;
  last_outcome?: RunOutcome | null;
}

export interface JobStatusCounts {
  active: number;
  paused: number;
  circuit_open: number;
  completed: number;
  cancelled: number;
  signal_watches: number;
}

export interface NextJobBrief {
  job_id: string;
  title: string;
  target_kind: string;
  next_fire_at: string;
  next_fire_in_secs: number;
}

export interface SchedulerStatusReport {
  timezone: string;
  local_time: string;
  now_ms: number;
  quiet_hours_enabled: boolean;
  quiet_hours_active: boolean;
  quiet_hours_window: string;
  quiet_hours_next_change?: string | null;
  heartbeat: HeartbeatStatusView;
  counts: JobStatusCounts;
  next_job?: NextJobBrief | null;
  last_external_fg_activity_ms?: number | null;
  schema_version: number;
  db_size_bytes: number;
  config_revision: number;
}

export interface CalendarOccurrence {
  job_id: string;
  key?: string | null;
  title: string;
  tags?: string[];
  target_kind: string;
  priority: Priority;
  managed_by?: string | null;
  scheduled_at_ms: number;
  scheduled_at: string;
  effective_at_ms: number;
  effective_at: string;
  quiet_deferred: boolean;
}

export interface CalendarResponse {
  timezone: string;
  from_ms: number;
  to_ms: number;
  occurrences: CalendarOccurrence[];
  truncated: boolean;
}

export interface JobListResponse {
  timezone: string;
  jobs: JobRecord[];
  has_more: boolean;
  next_cursor?: string | null;
}

export interface PreviewFire {
  scheduled_at_ms: number;
  scheduled_at: string;
  effective_at_ms: number;
  effective_at: string;
  quiet_deferred: boolean;
  dst_note?: string | null;
}

export interface JobGetResponse {
  timezone: string;
  job: JobRecord;
  upcoming_fires: PreviewFire[];
  recent_runs: JobRunRecord[];
}

export interface JobCreateResponse {
  action: string;
  job: JobRecord;
}

export interface JobUpdateResponse {
  job: JobRecord;
}

export interface JobCancelResponse {
  job_id: string;
  key?: string | null;
  status: JobStatus;
}

export interface JobPreviewResponse {
  valid: boolean;
  normalized_trigger: TriggerSpec;
  timezone: string;
  description: string;
  upcoming_fires: PreviewFire[];
}

export interface JobTriggerResponse {
  job_id: string;
  dry_run: boolean;
  run?: JobRunRecord | null;
  rendered_payload: string;
}

export interface RunListResponse {
  runs: JobRunRecord[];
  has_more: boolean;
  next_cursor?: string | null;
}

export interface SchedulerExportResponse {
  format: SchedulerExportFormat;
  timezone: string;
  exported_at_ms: number;
  job_count: number;
  jobs: JobRecord[];
  markdown?: string | null;
}

export const HEARTBEAT_MANAGED_BY = 'config:heartbeat';
export const HEARTBEAT_JOB_KEY = 'system:heartbeat';

export const JOB_STATUS_META: Record<
  JobStatus,
  { label: string; dotTone: StatusDotTone; badgeTone: 'ok' | 'warn' | 'err' | 'neutral' }
> = {
  active: { label: '运行中', dotTone: 'ok', badgeTone: 'ok' },
  paused: { label: '已暂停', dotTone: 'warn', badgeTone: 'neutral' },
  completed: { label: '已完成', dotTone: 'idle', badgeTone: 'neutral' },
  cancelled: { label: '已取消', dotTone: 'idle', badgeTone: 'neutral' },
};

export const RUN_OUTCOME_META: Record<
  RunOutcome,
  { label: string; dotTone: StatusDotTone; badgeTone: 'ok' | 'warn' | 'err' | 'neutral' }
> = {
  dispatched: { label: '已执行', dotTone: 'ok', badgeTone: 'ok' },
  deferred_quiet: { label: '静默顺延', dotTone: 'warn', badgeTone: 'warn' },
  skipped_overlap: { label: '重叠跳过', dotTone: 'idle', badgeTone: 'neutral' },
  skipped_misfire: { label: '漏跑跳过', dotTone: 'idle', badgeTone: 'neutral' },
  skipped_idle_inactive: { label: '久未活跃跳过', dotTone: 'idle', badgeTone: 'neutral' },
  failed: { label: '失败', dotTone: 'err', badgeTone: 'err' },
};

export const FIRED_REASON_LABELS: Record<FiredReason, string> = {
  timer_elapsed: '定时触发',
  idle_elapsed: '空闲触发',
  signal_matched: '信号命中',
  signal_timeout: '信号超时',
  coalesced_ready: '合并补发',
  manual_trigger: '手动执行',
};

export const PRIORITY_LABELS: Record<Priority, string> = {
  low: '低',
  normal: '普通',
  high: '高',
  urgent: '紧急',
};

export const QUIET_POLICY_LABELS: Record<QuietPolicy, string> = {
  defer: '顺延至结束',
  run_silent: '静默执行',
  bypass: '强提醒（忽略静默）',
};

export const OVERLAP_POLICY_LABELS: Record<OverlapPolicy, string> = {
  skip: '跳过本次',
  coalesce: '空闲后补发一次',
  queue: '排队等待',
};

export const MISFIRE_POLICY_LABELS: Record<MisfirePolicy, string> = {
  skip_stale: '超时跳过',
  run_once: '补跑一次',
  skip_all: '全部跳过',
};

export const TARGET_KIND_LABELS: Record<string, string> = {
  foreground: '主脑',
  bot: '分身',
  ephemeral_bot: '一次性分身',
  signal: '信号',
};

const WEEKDAY_NAMES: Record<string, string> = {
  '0': '周日',
  '1': '周一',
  '2': '周二',
  '3': '周三',
  '4': '周四',
  '5': '周五',
  '6': '周六',
  '7': '周日',
};

export function formatDurationHuman(secs: number): string {
  if (!Number.isFinite(secs) || secs <= 0) return '0 秒';
  if (secs % 86400 === 0) return `${secs / 86400} 天`;
  if (secs % 3600 === 0) return `${secs / 3600} 小时`;
  if (secs % 60 === 0) return `${secs / 60} 分钟`;
  if (secs < 60) return `${Math.round(secs)} 秒`;
  const h = Math.floor(secs / 3600);
  const m = Math.floor((secs % 3600) / 60);
  return h > 0 ? `${h} 小时 ${m} 分钟` : `${m} 分钟`;
}

export function formatCountdown(secs: number | null | undefined): string {
  if (secs === null || secs === undefined || !Number.isFinite(secs)) return '';
  if (secs <= 30) return '即将触发';
  if (secs < 60) return `${Math.round(secs)} 秒后`;
  const mins = Math.round(secs / 60);
  if (mins < 60) return `${mins} 分钟后`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  if (hours < 24) return remMins > 0 ? `${hours} 小时 ${remMins} 分后` : `${hours} 小时后`;
  const days = Math.floor(hours / 24);
  return `${days} 天后`;
}

export function formatCronSummary(expr: string): string {
  const parts = expr.trim().split(/\s+/);
  if (parts.length !== 5) return expr;
  const [min, hour, dom, mon, dow] = parts;
  if (!min || !hour || !dom || !mon || !dow) return expr;
  const pad2 = (s: string) => s.padStart(2, '0');

  if (dom === '*' && mon === '*' && /^\d+$/.test(min) && /^\d+$/.test(hour)) {
    const hhmm = `${pad2(hour)}:${pad2(min)}`;
    if (dow === '*') return `每天 ${hhmm}`;
    if (dow === '1-5') return `工作日 ${hhmm}`;
    if (dow === '0,6' || dow === '6,0') return `周末 ${hhmm}`;
    if (WEEKDAY_NAMES[dow]) return `每${WEEKDAY_NAMES[dow]} ${hhmm}`;
  }
  if (dom === '*' && mon === '*' && dow === '*' && min === '0' && /^[\d,]+$/.test(hour)) {
    const times = hour
      .split(',')
      .map((h) => `${pad2(h)}:00`)
      .join(' / ');
    return `每天 ${times}`;
  }
  if (dom === '*' && mon === '*' && dow === '*' && /^\*\/(\d+)$/.test(min) && hour === '*') {
    return `每 ${min.slice(2)} 分钟`;
  }
  if (dom === '*' && mon === '*' && dow === '*' && min === '0' && /^\*\/(\d+)$/.test(hour)) {
    return `每 ${hour.slice(2)} 小时`;
  }
  return expr;
}

export function formatTriggerSummary(trigger: TriggerSpec): string {
  switch (trigger.kind) {
    case 'at':
      return new Date(trigger.at_ms).toLocaleString('zh-CN', {
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
      });
    case 'cron':
      return formatCronSummary(trigger.expr);
    case 'every':
      return `每 ${formatDurationHuman(trigger.interval_secs)}`;
    case 'idle':
      return `空闲 ${formatDurationHuman(trigger.idle_secs)}后`;
    case 'signal':
      return `${trigger.one_shot ? '等待' : '监听'} ${trigger.pattern}`;
  }
}

export function formatTargetLabel(target: TargetSpec, botNames?: Map<string, string>): string {
  switch (target.kind) {
    case 'foreground':
      return '主脑';
    case 'bot':
      return botNames?.get(target.bot_id) ?? target.bot_id;
    case 'ephemeral_bot':
      return `临时 · ${target.name}`;
    case 'signal':
      return `信号 · ${target.slug}`;
  }
}

export function formatJobDisplayTitle(
  title: string,
  managedBy?: string | null,
  key?: string | null,
): string {
  if (
    managedBy === HEARTBEAT_MANAGED_BY ||
    key === HEARTBEAT_JOB_KEY ||
    title === 'Proactive Heartbeat'
  ) {
    return '主动心跳';
  }
  return title;
}

export function formatTimezoneLabel(tz: string): string {
  return tz.replace(/^Etc\//, '');
}

/** Formats a UTC epoch ms timestamp in the user's local timezone as `今天 HH:MM`, `明天 HH:MM`, or `MM-DD HH:MM`. */
export function formatLocalScheduleSlot(tsMs: number): string {
  if (!Number.isFinite(tsMs)) return '—';
  const d = new Date(tsMs);
  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, '0');
  const hhmm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  const dayKey = (x: Date) => `${x.getFullYear()}-${x.getMonth()}-${x.getDate()}`;
  const tomorrow = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
  if (dayKey(d) === dayKey(now)) return `今天 ${hhmm}`;
  if (dayKey(d) === dayKey(tomorrow)) return `明天 ${hhmm}`;
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${hhmm}`;
}

export function formatLocalHHMM(tsMs: number): string {
  const d = new Date(tsMs);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

export function formatLocalDateKey(tsMs: number): string {
  const d = new Date(tsMs);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
}

export function formatLocalDateTimeCompact(rfc3339: string): string {
  const parsed = Date.parse(rfc3339);
  if (!Number.isNaN(parsed)) return formatLocalScheduleSlot(parsed);
  const match = /^\d{4}-(\d{2}-\d{2})T(\d{2}:\d{2})/.exec(rfc3339);
  if (match?.[1] && match[2]) return `${match[1]} ${match[2]}`;
  return rfc3339;
}

export function resolveJobDotState(job: JobRecord): {
  tone: StatusDotTone;
  label: string;
} {
  if (job.status === 'paused' && job.pause_reason === 'circuit_open') {
    return { tone: 'err', label: '熔断已暂停' };
  }
  if (job.status === 'paused' && job.pause_reason === 'bot_closed') {
    return { tone: 'warn', label: '目标分身已关闭' };
  }
  const meta = JOB_STATUS_META[job.status];
  return { tone: meta.dotTone, label: meta.label };
}
