import type { StatusDotTone } from '@/design/primitives';

/**
 * Exact wire TypeScript contracts mirroring `extensions/embodied/src/contract/` (`embodied@1.0`).
 * Keep all request & response keys strictly `snake_case` to satisfy `#[serde(deny_unknown_fields)]`.
 */

export type ActionMode = 'discrete_choice' | 'structured_command' | 'action_chunk';

export type CerebellumProtocol =
  | 'openrouter_decisions'
  | 'typesafe_systemone'
  | 'gemini_decisions'
  | 'open_ai_decisions'
  | 'decision_evaluate'
  | 'open_ai_chat'
  | 'action_chunk'
  | 'http_custom';

export type CerebellumProtocolCategory = 'decision' | 'generative' | 'action_chunk' | 'custom';

export type ReasoningEffort = 'off' | 'low' | 'medium' | 'high' | 'max';

export type EscalationUrgency = 'normal' | 'high' | 'urgent';

export type SessionState =
  | 'detached'
  | 'safety_locked'
  | 'ready_idle'
  | 'cerebellum_active'
  | 'brain_tool_active'
  | 'emergency_hold'
  | 'paused_by_human';

export type HysteresisDecisionKind =
  | 'executed'
  | 'held_by_commit_window'
  | 'held_by_non_interruptible'
  | 'preempted'
  | 'halted_by_escalation'
  | 'suppressed_by_brain_tool'
  | 'dropped_stale_revision'
  | 'step_failed'
  | 'steady_state_continued';

export type BodyExecuteStatus = 'deferred' | 'accepted' | 'stale_dropped' | 'safety_rejected';

export type DisconnectPolicy = 'stop' | 'local_protection';

export type BodyTransportSpec =
  | { kind: 'reverse_ws' }
  | {
      kind: 'stdio';
      command: string;
      args?: string[];
      cwd?: string | null;
      env?: Record<string, string>;
    }
  | {
      kind: 'forward_ws';
      url: string;
    };

export interface HysteresisHint {
  switch_margin?: number | null;
  min_commit_ms?: number | null;
}

export interface BodySpec {
  id: string;
  display_name?: string | null;
  transport: BodyTransportSpec;
  enabled: boolean;
  default_cerebellum_id?: string | null;
  cerebellum_disabled: boolean;
  force_require_safety_unlock: boolean;
  hysteresis_override?: HysteresisHint | null;
  max_rate_hz_override?: number | null;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface MediaStreamSpec {
  stream_id: string;
  media_kind: string;
  mime: string;
  width?: number | null;
  height?: number | null;
  max_rate_hz: number;
}

export interface ActionDimensionSpec {
  name: string;
  unit: string;
  min: number;
  max: number;
}

export interface ActionSpaceSpec {
  action_space_id: string;
  coordinate_frame?: string | null;
  dt_ms: number;
  horizon: number;
  dimensions: ActionDimensionSpec[];
}

export interface BodyHandshake {
  protocol_version: string;
  body_id: string;
  display_name: string;
  kind_label?: string | null;
  description?: string | null;
  domain_interface?: string | null;
  supported_action_modes: ActionMode[];
  supports_projection_context?: boolean;
  default_activity?: string | null;
  action_space_spec?: ActionSpaceSpec | null;
  media_streams?: MediaStreamSpec[];
  require_safety_unlock?: boolean;
  disconnect_policy?: DisconnectPolicy;
}

export interface Directive {
  directive_revision: number;
  intent: string;
  rules?: string[];
  params?: Record<string, unknown>;
  ttl_secs?: number | null;
  created_at_ms: number;
  expires_at_ms?: number | null;
}

export interface SessionSnapshot {
  body_id: string;
  display_name: string;
  kind_label?: string | null;
  online: boolean;
  state: SessionState;
  bound_bot_id?: string | null;
  require_safety_unlock: boolean;
  safety_locked: boolean;
  operator_safety_locked?: boolean;
  body_safety_locked?: boolean;
  disconnect_policy?: DisconnectPolicy;
  active_cerebellum_id?: string | null;
  directive_revision: number;
  directive?: Directive | null;
  dynamic_group_name?: string | null;
  namespaced_group_name?: string | null;
  last_perception_sequence: number;
  last_perception_at_ms?: number | null;
  last_summary_preview?: string | null;
  total_steps: number;
  steady_state_continued_ticks?: number;
  stale_dropped_steps: number;
  total_escalations: number;
  hold_reason?: string | null;
}

export interface BodySummary {
  spec: BodySpec;
  has_token: boolean;
  secret_env_keys?: string[];
  online: boolean;
  handshake?: BodyHandshake | null;
  dynamic_group_name?: string | null;
  session: SessionSnapshot;
  grace_expires_at_ms?: number | null;
}

export interface EmbodiedStatusReport {
  source_id: string;
  control_namespace?: string | null;
  config_revision: number;
  ws_listen_addr?: string | null;
  base_group: string;
  cerebellum_count: number;
  body_count: number;
  online_body_count: number;
  active_session_count: number;
  dynamic_group_count: number;
  mode_defaults: Partial<Record<ActionMode, string>>;
  disconnect_grace_secs: number;
  default_max_rate_hz: number;
  force_require_safety_unlock: boolean;
}

export interface BodyListResponse {
  bodies: BodySummary[];
}

export interface BodyTokenCreateResponse {
  body_id: string;
  bearer_token: string;
  ws_url?: string | null;
}

export interface RemoveResponse {
  id: string;
  removed: boolean;
}

export interface NamedTensor {
  name: string;
  shape: number[];
  values: number[];
}

export interface SensoryCue {
  source: string;
  text: string;
  age_ms: number;
}

export interface ActiveExecution {
  action_id: string;
  elapsed_ms: number;
  progress?: number | null;
  interruptible: boolean;
  stalled: boolean;
}

export interface DiscreteOption {
  id: string;
  label: string;
  tags?: string[];
  target_ref?: string | null;
  interruptible: boolean;
  preempt_hysteresis: boolean;
  estimated_duration_ms?: number | null;
}

export interface EmbodiedSenseFrame {
  stream_id: string;
  frame_id: string;
  blob_id: string;
  mime: string;
  width?: number | null;
  height?: number | null;
  size_bytes: number;
  timestamp_ms: number;
}

export interface BodySenseRpcResponse {
  body_id: string;
  sequence: number;
  timestamp_ms: number;
  summary_text: string;
  state: unknown;
  tensors?: NamedTensor[];
  frames?: EmbodiedSenseFrame[];
  missing_frames?: string[];
  cues?: SensoryCue[];
  active_execution?: ActiveExecution | null;
  options?: DiscreteOption[];
}

export interface CerebellumSpec {
  id: string;
  display_name?: string | null;
  protocol: CerebellumProtocol;
  endpoint: string;
  model?: string | null;
  supported_action_modes: ActionMode[];
  supports_vision: boolean;
  action_space_id?: string | null;
  stateful_session: boolean;
  timeout_ms?: number | null;
  max_tokens?: number | null;
  reasoning_effort?: ReasoningEffort | null;
  fallback_id?: string | null;
  auth_secret_ref?: string | null;
  auth_header_name?: string | null;
  extra?: Record<string, unknown>;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface CerebellumSummary {
  spec: CerebellumSpec;
  has_secret: boolean;
  consecutive_failures: number;
  circuit_open: boolean;
  last_latency_ms?: number | null;
  last_error?: string | null;
}

export interface CerebellumListResponse {
  cerebellums: CerebellumSummary[];
  mode_defaults: Partial<Record<ActionMode, string>>;
}

export interface CerebellumTestReport {
  cerebellum_id?: string | null;
  protocol: CerebellumProtocol;
  resolved_endpoint: string;
  resolved_model?: string | null;
  ok: boolean;
  latency_ms: number;
  message: string;
}

export interface CerebellumCatalogPresetModel {
  id: string;
  name: string;
  supports_vision: boolean;
  context_length?: number | null;
  prompt_price_per_million_usd?: number | null;
  summary: string;
}

export interface CerebellumCatalogProtocol {
  protocol: CerebellumProtocol;
  display_name: string;
  category: CerebellumProtocolCategory;
  description: string;
  default_endpoint?: string | null;
  default_model?: string | null;
  default_auth_header?: string | null;
  default_env_vars: string[];
  default_action_modes: ActionMode[];
  requires_endpoint: boolean;
  requires_model: boolean;
  supports_vision_by_default: boolean;
  supports_live_model_discovery: boolean;
  recommended_models: CerebellumCatalogPresetModel[];
}

export interface CerebellumCatalogResponse {
  protocols: CerebellumCatalogProtocol[];
}

export interface DiscoveredCerebellumModel {
  id: string;
  name: string;
  context_length: number;
  input_modalities: string[];
  supports_vision: boolean;
  prompt_price_per_million_usd: number;
  is_free: boolean;
  created_at_secs?: number | null;
}

export interface CerebellumDiscoverModelsResponse {
  protocol: CerebellumProtocol;
  source_url: string;
  cached: boolean;
  fetched_at_ms: number;
  models: DiscoveredCerebellumModel[];
}

export interface CerebellumUsage {
  model: string;
  input_tokens: number;
}

export interface SessionTraceEntry {
  timestamp_ms: number;
  body_id: string;
  directive_revision: number;
  step_sequence: number;
  perception_sequence: number;
  frame_age_ms?: number | null;
  cerebellum_id: string;
  latency_ms: number;
  option_count: number;
  selected_option_id?: string | null;
  axis_choices?: Record<string, string>;
  top1_probability?: number | null;
  normalized_entropy?: number | null;
  disposition: HysteresisDecisionKind;
  execute_status?: BodyExecuteStatus | null;
  execute_sequence?: number | null;
  escalation_code?: string | null;
  note?: string | null;
  usage?: CerebellumUsage | null;
}

export interface SessionTraceResponse {
  body_id: string;
  entries: SessionTraceEntry[];
  latest_step_sequence: number;
  has_more: boolean;
}

export interface SessionEmergencyStopResponse {
  stopped_bodies: string[];
}

// ---------------------------------------------------------------------------
// Presentation Metadata & Pure Formatting Helpers
// ---------------------------------------------------------------------------

export const ALL_ACTION_MODES: readonly ActionMode[] = [
  'discrete_choice',
  'structured_command',
  'action_chunk',
];

export const ACTION_MODE_LABELS: Record<ActionMode, string> = {
  discrete_choice: '离散决策',
  structured_command: '结构化指令',
  action_chunk: '连续动作块',
};

export const TRANSPORT_LABELS: Record<BodyTransportSpec['kind'], string> = {
  reverse_ws: '反向 WS',
  stdio: '本地子进程',
  forward_ws: '正向 WS',
};

export const REASONING_EFFORT_LABELS: Record<ReasoningEffort, string> = {
  off: '关闭',
  low: '低',
  medium: '中',
  high: '高',
  max: '最大',
};

export interface BodyVisualStatus {
  label: string;
  dotTone: StatusDotTone;
  badgeTone: 'neutral' | 'accent' | 'ok' | 'warn' | 'err';
  pulse?: boolean;
}

export const SESSION_STATE_META: Record<SessionState, BodyVisualStatus> = {
  detached: { label: '待命', dotTone: 'ok', badgeTone: 'neutral' },
  safety_locked: { label: '需安全解锁', dotTone: 'warn', badgeTone: 'warn' },
  ready_idle: { label: '已接管', dotTone: 'ok', badgeTone: 'accent' },
  cerebellum_active: { label: '小脑运行中', dotTone: 'ok', badgeTone: 'ok', pulse: true },
  brain_tool_active: { label: '大脑执行中', dotTone: 'ok', badgeTone: 'accent', pulse: true },
  emergency_hold: { label: '急停保持', dotTone: 'err', badgeTone: 'err' },
  paused_by_human: { label: '人工接管', dotTone: 'warn', badgeTone: 'warn' },
};

export function resolveBodyVisualStatus(body: BodySummary): BodyVisualStatus {
  if (!body.spec.enabled) {
    return { label: '已停用', dotTone: 'idle', badgeTone: 'neutral' };
  }
  if (!body.online) {
    if (body.grace_expires_at_ms && body.grace_expires_at_ms > Date.now()) {
      return { label: '断线宽限中', dotTone: 'warn', badgeTone: 'warn' };
    }
    return { label: '未连接', dotTone: 'idle', badgeTone: 'neutral' };
  }
  return SESSION_STATE_META[body.session.state] ?? SESSION_STATE_META.detached;
}

export function isBodyActive(body: BodySummary): boolean {
  return (
    body.online &&
    (body.session.state === 'cerebellum_active' || body.session.state === 'brain_tool_active')
  );
}

export function canUnlockBody(body: BodySummary): boolean {
  return (
    body.online &&
    (body.session.safety_locked ||
      body.session.state === 'emergency_hold' ||
      body.session.state === 'paused_by_human')
  );
}

export function isBodyAttentionNeeded(body: BodySummary): boolean {
  return body.spec.enabled && canUnlockBody(body);
}

export function resolveBodyDisplayName(body: BodySummary): string {
  const fromHandshake = body.handshake?.display_name?.trim();
  if (fromHandshake) return fromHandshake;
  const fromSpec = body.spec.display_name?.trim();
  if (fromSpec) return fromSpec;
  const fromSession = body.session.display_name?.trim();
  if (fromSession) return fromSession;
  return body.spec.id;
}

export function resolveCerebellumDisplayName(c: CerebellumSummary): string {
  const name = c.spec.display_name?.trim();
  return name && name.length > 0 ? name : c.spec.id;
}

export interface TraceDispositionMeta {
  label: string;
  dotTone: StatusDotTone;
  badgeTone: 'neutral' | 'accent' | 'ok' | 'warn' | 'err';
  /** Whether to highlight this disposition as a quiet pill on collapsed rows. */
  showPill: boolean;
}

export const HYSTERESIS_DISPOSITION_META: Record<HysteresisDecisionKind, TraceDispositionMeta> = {
  executed: { label: '已执行', dotTone: 'ok', badgeTone: 'ok', showPill: false },
  held_by_commit_window: {
    label: '窗口保持',
    dotTone: 'idle',
    badgeTone: 'neutral',
    showPill: false,
  },
  held_by_non_interruptible: {
    label: '执行中保持',
    dotTone: 'idle',
    badgeTone: 'neutral',
    showPill: false,
  },
  preempted: { label: '抢占切换', dotTone: 'ok', badgeTone: 'accent', showPill: true },
  halted_by_escalation: { label: '上报大脑', dotTone: 'warn', badgeTone: 'warn', showPill: true },
  suppressed_by_brain_tool: {
    label: '大脑占用',
    dotTone: 'ok',
    badgeTone: 'neutral',
    showPill: true,
  },
  dropped_stale_revision: {
    label: '过期丢弃',
    dotTone: 'idle',
    badgeTone: 'neutral',
    showPill: true,
  },
  step_failed: { label: '步骤失败', dotTone: 'err', badgeTone: 'err', showPill: true },
  steady_state_continued: {
    label: '稳态续行',
    dotTone: 'idle',
    badgeTone: 'neutral',
    showPill: false,
  },
};

export function resolveTraceDispositionMeta(disposition: string): TraceDispositionMeta {
  const known = HYSTERESIS_DISPOSITION_META[disposition as HysteresisDecisionKind];
  if (known) return known;
  return {
    label: disposition || '未知',
    dotTone: 'idle',
    badgeTone: 'neutral',
    showPill: true,
  };
}

export const EXECUTE_STATUS_LABELS: Record<BodyExecuteStatus, string> = {
  accepted: '已接受',
  deferred: '延迟',
  stale_dropped: '过期丢弃',
  safety_rejected: '安全拦截',
};

export function resolveExecuteStatusLabel(status: string): string {
  return EXECUTE_STATUS_LABELS[status as BodyExecuteStatus] ?? status;
}

export function formatWsUrl(listenAddr: string | null | undefined): string | null {
  const trimmed = listenAddr?.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith('ws://') || trimmed.startsWith('wss://')) return trimmed;
  return `ws://${trimmed}/v1/body`;
}

export function formatDurationMs(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)} ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`;
  const mins = Math.floor(ms / 60_000);
  const secs = Math.floor((ms % 60_000) / 1000);
  return `${mins}m ${secs}s`;
}

export function formatPricePerMillion(usd: number | null | undefined): string | null {
  if (usd === null || usd === undefined || Number.isNaN(usd)) return null;
  if (usd <= 0) return '免费';
  if (usd < 0.01) return `$${usd.toFixed(4)}/1M`;
  return `$${usd.toFixed(2)}/1M`;
}

export function formatContextLength(tokens: number | null | undefined): string | null {
  if (!tokens || tokens <= 0) return null;
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1000) return `${Math.round(tokens / 1000)}K`;
  return `${tokens}`;
}

export function formatEndpointHost(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

export function resolveBodyCerebellumSelectValue(spec: BodySpec): string {
  if (spec.cerebellum_disabled) return '__brain_only__';
  if (spec.default_cerebellum_id) return spec.default_cerebellum_id;
  return '__follow_default__';
}

export const CEREBELLUM_FOLLOW_DEFAULT = '__follow_default__';
export const CEREBELLUM_BRAIN_ONLY = '__brain_only__';
