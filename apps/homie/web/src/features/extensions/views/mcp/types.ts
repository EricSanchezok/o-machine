import type { StatusDotTone } from '@/design/primitives';

/**
 * Exact wire TypeScript contracts mirroring `extensions/mcp/src/contract.rs` (`mcp@1.0`).
 * Keep field names strictly `snake_case` to match the Rust Control Plane contract 1:1.
 */

export type AgentExposure = 'foreground' | 'bot' | 'both';
export type McpPinPolicy = 'warn' | 'strict' | 'off';
export type McpPinStatus = 'unpinned' | 'pinned' | 'drift_warned' | 'drift_blocked';
export type McpServerState =
  | 'disabled'
  | 'connecting'
  | 'ready'
  | 'needs_auth'
  | 'pin_mismatch'
  | 'degraded'
  | 'circuit_open';
export type McpSkillMountStatus = 'mounted' | 'blocked_by_pin' | 'skipped';
export type McpExportFormat = 'mcp_servers_json' | 'native_json' | 'toml';

export type McpCapabilityEffectKind = 'read_only' | 'deferrable' | 'immediate';

export type McpCapabilityEffect =
  | { type: 'read_only'; reads?: string[] }
  | { type: 'deferrable'; reads?: string[]; writes?: string[] }
  | { type: 'immediate'; reads?: string[]; writes?: string[] };

export interface McpOAuthSpec {
  client_id?: string | null;
  client_metadata_url?: string | null;
  scopes?: string[];
  allow_missing_issuer?: boolean;
}

export type McpTransportSpec =
  | {
      kind: 'stdio';
      command: string;
      args?: string[];
      cwd?: string | null;
      env?: Record<string, string>;
    }
  | {
      kind: 'http';
      url: string;
      headers?: Record<string, string>;
      oauth?: McpOAuthSpec | null;
      allow_private_oauth_addresses?: boolean;
    };

export interface McpServerSpec {
  name: string;
  enabled: boolean;
  transport: McpTransportSpec;
  exposure: AgentExposure;
  claim?: string | null;
  instructions?: string | null;
  allow_tools?: string[];
  deny_tools?: string[];
  mount_skills: boolean;
  allow_skills?: string[];
  deny_skills?: string[];
  pin_policy: McpPinPolicy;
  request_timeout_secs?: number | null;
  tool_effects?: Record<string, McpCapabilityEffect>;
}

export interface McpSecretUpdate {
  secret_env?: Record<string, string>;
  unset_secret_env?: string[];
  secret_headers?: Record<string, string>;
  unset_secret_headers?: string[];
  oauth_client_secret?: string | null;
}

export interface McpToolSummary {
  raw_name: string;
  capability_name: string;
  encoded_name: string;
  description: string;
  input_schema?: unknown;
  mounted: boolean;
  filter_reason?: string | null;
  effect?: McpCapabilityEffect;
}

export interface McpLogEntry {
  timestamp_ms: number;
  level: string;
  logger?: string | null;
  message: string;
}

export interface McpSkillSummary {
  raw_name: string;
  mounted_name: string;
  uri: string;
  description: string;
  file_count: number;
  total_bytes: number;
  status: McpSkillMountStatus;
  skip_reason?: string | null;
}

export interface McpServerSummary {
  name: string;
  enabled: boolean;
  transport_kind: string;
  target: string;
  exposure: AgentExposure;
  state: McpServerState;
  tools_count: number;
  filtered_tools_count: number;
  skills_count: number;
  pin_policy: McpPinPolicy;
  pin_status: McpPinStatus;
  has_oauth_tokens: boolean;
  connected_since_ms?: number | null;
  last_transition_ms?: number | null;
  consecutive_failures: number;
  next_retry_at_ms?: number | null;
  last_error?: string | null;
}

export interface McpServerDetail {
  spec: McpServerSpec;
  summary: McpServerSummary;
  secret_env_keys?: string[];
  secret_header_keys?: string[];
  has_oauth_client_secret: boolean;
  current_manifest_sha256?: string | null;
  pinned_manifest_sha256?: string | null;
  server_info?: string | null;
  tools?: McpToolSummary[];
  skills?: McpSkillSummary[];
  stderr_tail?: string[];
  recent_logs?: McpLogEntry[];
}

export interface McpStatusCounts {
  total: number;
  enabled: number;
  disabled: number;
  ready: number;
  connecting: number;
  degraded: number;
  needs_auth: number;
  pin_mismatch: number;
  circuit_open: number;
}

export interface McpAttentionItem {
  server: string;
  state: McpServerState;
  pin_status: McpPinStatus;
  reason: string;
  suggested_action: string;
}

export interface McpStatusReport {
  config_revision: number;
  counts: McpStatusCounts;
  total_tools: number;
  total_filtered_tools: number;
  total_skills: number;
  attention?: McpAttentionItem[];
}

export interface McpListResponse {
  servers: McpServerSummary[];
}

export interface McpGetResponse {
  server: McpServerDetail;
}

export interface McpPutResult {
  server: McpServerSummary;
  created: boolean;
}

export interface McpServerActionResponse {
  server: McpServerSummary;
}

export interface McpDeleteResult {
  name: string;
  removed: boolean;
}

export interface McpExportResponse {
  format: McpExportFormat;
  server_count: number;
  content: string;
}

export interface McpAuthBeginResult {
  auth_id: string;
  authorize_url: string;
  redirect_uri: string;
  expires_in_secs: number;
  scopes?: string[];
}

export interface McpAuthCompleteResult {
  server: McpServerSummary;
}

export interface McpRevokeAuthResult {
  name: string;
  cleared: boolean;
}

export interface McpStatePresentation {
  label: string;
  dotTone: StatusDotTone;
  badgeTone: 'ok' | 'warn' | 'err' | 'neutral';
}

export const MCP_STATE_META: Record<McpServerState, McpStatePresentation> = {
  ready: { label: '已连接', dotTone: 'ok', badgeTone: 'ok' },
  connecting: { label: '连接中', dotTone: 'warn', badgeTone: 'neutral' },
  needs_auth: { label: '待授权', dotTone: 'warn', badgeTone: 'warn' },
  pin_mismatch: { label: '清单变更', dotTone: 'err', badgeTone: 'err' },
  degraded: { label: '重连中', dotTone: 'warn', badgeTone: 'warn' },
  circuit_open: { label: '熔断', dotTone: 'err', badgeTone: 'err' },
  disabled: { label: '已停用', dotTone: 'idle', badgeTone: 'neutral' },
};

export const MCP_PIN_POLICY_LABELS: Record<McpPinPolicy, string> = {
  warn: '仅警告',
  strict: '严格锁定',
  off: '关闭',
};

export const MCP_PIN_STATUS_LABELS: Record<McpPinStatus, string> = {
  unpinned: '未锁定',
  pinned: '已验证',
  drift_warned: '有变动',
  drift_blocked: '已拦截',
};

export const MCP_EXPOSURE_LABELS: Record<AgentExposure, string> = {
  foreground: '仅主脑',
  bot: '仅分身',
  both: '主脑与分身',
};

export const MCP_EFFECT_META: Record<
  McpCapabilityEffectKind,
  { shortLabel: string; label: string; tone: 'ok' | 'neutral' }
> = {
  read_only: { shortLabel: '只读', label: '只读', tone: 'ok' },
  deferrable: { shortLabel: '延迟', label: '延迟提交', tone: 'neutral' },
  immediate: { shortLabel: '立即', label: '立即执行', tone: 'neutral' },
};

export function hasSecretUpdate(secrets: McpSecretUpdate): boolean {
  return Boolean(
    (secrets.secret_env && Object.keys(secrets.secret_env).length > 0) ||
      (secrets.unset_secret_env && secrets.unset_secret_env.length > 0) ||
      (secrets.secret_headers && Object.keys(secrets.secret_headers).length > 0) ||
      (secrets.unset_secret_headers && secrets.unset_secret_headers.length > 0) ||
      secrets.oauth_client_secret !== undefined,
  );
}
