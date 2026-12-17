import type {
  JobRecord,
  MisfirePolicy,
  OverlapPolicy,
  Priority,
  QuietPolicy,
  TriggerInput,
  TriggerSpec,
} from '@/features/extensions/views/scheduler/types';

export type TriggerMode = 'cron' | 'at' | 'every' | 'condition';
export type CronPreset = 'daily' | 'weekdays' | 'weekly' | 'custom';
export type EveryUnit = 'm' | 'h' | 'd';
export type ConditionMode = 'idle' | 'signal';
export type TargetKind = 'foreground' | 'bot' | 'ephemeral_bot' | 'signal';

export interface JobDraft {
  title: string;
  triggerMode: TriggerMode;
  cronPreset: CronPreset;
  cronTime: string;
  cronDow: string;
  customCron: string;
  cronTz: string;
  atLocal: string;
  quickAfterSecs: number | null;
  everyAmount: string;
  everyUnit: EveryUnit;
  conditionMode: ConditionMode;
  idleMins: string;
  signalPattern: string;
  signalOneShot: boolean;
  signalTimeoutMins: string;
  targetKind: TargetKind;
  prompt: string;
  botId: string;
  ephemeralName: string;
  ephemeralRole: string;
  signalSlug: string;
  signalDataText: string;
  priority: Priority;
  quietPolicy: QuietPolicy;
  overlapPolicy: OverlapPolicy;
  misfirePolicy: MisfirePolicy;
  tagsText: string;
  maxRunsText: string;
}

export type JobDraftAction =
  | { type: 'reset'; draft: JobDraft }
  | { type: 'patch'; patch: Partial<JobDraft> };

export function jobDraftReducer(state: JobDraft, action: JobDraftAction): JobDraft {
  if (action.type === 'reset') return action.draft;
  return { ...state, ...action.patch };
}

export function toDatetimeLocalValue(ms: number): string {
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function nextMorningNineMs(): number {
  const d = new Date();
  d.setDate(d.getDate() + 1);
  d.setHours(9, 0, 0, 0);
  return d.getTime();
}

function buildCronExpr(preset: CronPreset, hhmm: string, dow: string, customExpr: string): string {
  if (preset === 'custom') return customExpr.trim();
  const [hStr, mStr] = hhmm.split(':');
  const hour = Number.parseInt(hStr ?? '9', 10);
  const minute = Number.parseInt(mStr ?? '0', 10);
  const m = Number.isFinite(minute) ? minute : 0;
  const h = Number.isFinite(hour) ? hour : 9;
  if (preset === 'daily') return `${m} ${h} * * *`;
  if (preset === 'weekdays') return `${m} ${h} * * 1-5`;
  return `${m} ${h} * * ${dow}`;
}

function parseCronToDraft(expr: string): {
  preset: CronPreset;
  hhmm: string;
  dow: string;
  custom: string;
} {
  const parts = expr.trim().split(/\s+/);
  if (parts.length === 5 && parts[2] === '*' && parts[3] === '*') {
    const [m, h, , , dow] = parts;
    if (m && h && /^\d+$/.test(m) && /^\d+$/.test(h)) {
      const hhmm = `${h.padStart(2, '0')}:${m.padStart(2, '0')}`;
      if (dow === '*') return { preset: 'daily', hhmm, dow: '1', custom: expr };
      if (dow === '1-5') return { preset: 'weekdays', hhmm, dow: '1', custom: expr };
      if (dow && /^[0-7]$/.test(dow)) {
        return { preset: 'weekly', hhmm, dow: dow === '7' ? '0' : dow, custom: expr };
      }
    }
  }
  return { preset: 'custom', hhmm: '09:00', dow: '1', custom: expr };
}

export function createInitialJobDraft(
  editingJob: JobRecord | null,
  defaultBotId: string,
): JobDraft {
  const base: JobDraft = {
    title: '',
    triggerMode: 'cron',
    cronPreset: 'daily',
    cronTime: '09:00',
    cronDow: '1',
    customCron: '0 9 * * *',
    cronTz: '',
    atLocal: toDatetimeLocalValue(Date.now() + 30 * 60 * 1000),
    quickAfterSecs: null,
    everyAmount: '2',
    everyUnit: 'h',
    conditionMode: 'idle',
    idleMins: '15',
    signalPattern: '',
    signalOneShot: true,
    signalTimeoutMins: '',
    targetKind: 'foreground',
    prompt: '',
    botId: defaultBotId,
    ephemeralName: '',
    ephemeralRole: '',
    signalSlug: '',
    signalDataText: '',
    priority: 'normal',
    quietPolicy: 'defer',
    overlapPolicy: 'skip',
    misfirePolicy: 'skip_stale',
    tagsText: '',
    maxRunsText: '',
  };

  if (!editingJob) return base;

  const draft: JobDraft = {
    ...base,
    title: editingJob.title,
    priority: editingJob.priority,
    quietPolicy: editingJob.quiet_policy ?? 'defer',
    overlapPolicy: editingJob.overlap_policy,
    misfirePolicy: editingJob.misfire_policy,
    tagsText: (editingJob.tags ?? []).join(', '),
    maxRunsText: editingJob.max_runs ? String(editingJob.max_runs) : '',
  };

  const t = editingJob.trigger;
  if (t.kind === 'cron') {
    const parsed = parseCronToDraft(t.expr);
    draft.triggerMode = 'cron';
    draft.cronPreset = parsed.preset;
    draft.cronTime = parsed.hhmm;
    draft.cronDow = parsed.dow;
    draft.customCron = parsed.custom;
    draft.cronTz = t.tz;
  } else if (t.kind === 'at') {
    draft.triggerMode = 'at';
    draft.quickAfterSecs = null;
    draft.atLocal = toDatetimeLocalValue(t.at_ms);
  } else if (t.kind === 'every') {
    draft.triggerMode = 'every';
    if (t.interval_secs % 86400 === 0) {
      draft.everyAmount = String(t.interval_secs / 86400);
      draft.everyUnit = 'd';
    } else if (t.interval_secs % 3600 === 0) {
      draft.everyAmount = String(t.interval_secs / 3600);
      draft.everyUnit = 'h';
    } else {
      draft.everyAmount = String(Math.max(1, Math.round(t.interval_secs / 60)));
      draft.everyUnit = 'm';
    }
  } else if (t.kind === 'idle') {
    draft.triggerMode = 'condition';
    draft.conditionMode = 'idle';
    draft.idleMins = String(Math.max(1, Math.round(t.idle_secs / 60)));
  } else {
    draft.triggerMode = 'condition';
    draft.conditionMode = 'signal';
    draft.signalPattern = t.pattern;
    draft.signalOneShot = t.one_shot;
  }

  const tgt = editingJob.target;
  draft.targetKind = tgt.kind;
  if (tgt.kind === 'foreground') {
    draft.prompt = tgt.prompt;
  } else if (tgt.kind === 'bot') {
    draft.botId = tgt.bot_id;
    draft.prompt = tgt.prompt;
  } else if (tgt.kind === 'ephemeral_bot') {
    draft.ephemeralName = tgt.name;
    draft.ephemeralRole = tgt.role;
    draft.prompt = tgt.prompt;
  } else {
    draft.signalSlug = tgt.slug;
    draft.signalDataText = tgt.data !== undefined ? JSON.stringify(tgt.data, null, 2) : '';
  }

  return draft;
}

export const TRIGGER_DRAFT_KEYS: ReadonlySet<keyof JobDraft> = new Set([
  'triggerMode',
  'cronPreset',
  'cronTime',
  'cronDow',
  'customCron',
  'cronTz',
  'atLocal',
  'quickAfterSecs',
  'everyAmount',
  'everyUnit',
  'conditionMode',
  'idleMins',
  'signalPattern',
  'signalOneShot',
  'signalTimeoutMins',
]);

export function buildTriggerInput(
  draft: JobDraft,
  existingTrigger?: TriggerSpec | null,
): TriggerInput | null {
  if (draft.triggerMode === 'cron') {
    const expr = buildCronExpr(draft.cronPreset, draft.cronTime, draft.cronDow, draft.customCron);
    if (!expr) return null;
    return draft.cronTz.trim()
      ? { kind: 'cron', expr, tz: draft.cronTz.trim() }
      : { kind: 'cron', expr };
  }
  if (draft.triggerMode === 'at') {
    if (draft.quickAfterSecs !== null) {
      return { kind: 'at', after_secs: draft.quickAfterSecs };
    }
    if (!draft.atLocal) return null;
    const parsed = Date.parse(draft.atLocal);
    if (Number.isNaN(parsed)) return null;
    return { kind: 'at', at: new Date(parsed).toISOString() };
  }
  if (draft.triggerMode === 'every') {
    const amount = Number.parseInt(draft.everyAmount, 10);
    if (!Number.isFinite(amount) || amount <= 0) return null;
    const mult = draft.everyUnit === 'd' ? 86400 : draft.everyUnit === 'h' ? 3600 : 60;
    const out: TriggerInput = { kind: 'every', interval_secs: amount * mult };
    if (
      existingTrigger?.kind === 'every' &&
      existingTrigger.jitter_secs !== undefined &&
      existingTrigger.jitter_secs !== null
    ) {
      out.jitter_secs = existingTrigger.jitter_secs;
    }
    return out;
  }
  if (draft.conditionMode === 'idle') {
    const mins = Number.parseInt(draft.idleMins, 10);
    if (!Number.isFinite(mins) || mins <= 0) return null;
    const out: TriggerInput = { kind: 'idle', idle_secs: mins * 60 };
    if (existingTrigger?.kind === 'idle') {
      out.cooldown_secs = existingTrigger.cooldown_secs;
    }
    return out;
  }
  const pat = draft.signalPattern.trim();
  if (!pat) return null;
  const out: TriggerInput = { kind: 'signal', pattern: pat, one_shot: draft.signalOneShot };
  if (existingTrigger?.kind === 'signal') {
    if (existingTrigger.payload_match) {
      out.payload_match = existingTrigger.payload_match;
    }
    if (existingTrigger.cooldown_secs !== undefined && existingTrigger.cooldown_secs !== null) {
      out.cooldown_secs = existingTrigger.cooldown_secs;
    }
  }
  const timeoutM = Number.parseInt(draft.signalTimeoutMins, 10);
  if (draft.signalOneShot && Number.isFinite(timeoutM) && timeoutM > 0) {
    out.timeout_secs = timeoutM * 60;
  } else if (
    draft.signalOneShot &&
    draft.signalTimeoutMins.trim() === '' &&
    existingTrigger?.kind === 'signal' &&
    existingTrigger.timeout_at_ms !== undefined &&
    existingTrigger.timeout_at_ms !== null
  ) {
    out.timeout_at = new Date(existingTrigger.timeout_at_ms).toISOString();
  }
  return out;
}
