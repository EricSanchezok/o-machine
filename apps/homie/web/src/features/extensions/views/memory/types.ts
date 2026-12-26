/**
 * Exact wire TypeScript contracts mirroring `extensions/memory/src/contract.rs` (`memory@1.1`).
 * Keep field names strictly `snake_case` to honor `#[serde(deny_unknown_fields)]` on requests.
 */

export type MemoryKind = 'world' | 'experience' | 'observation';
export type MemoryOrigin = 'explicit' | 'extracted';
export type EdgeKind = 'entity' | 'temporal' | 'semantic' | 'causal' | 'derived' | 'supersedes';
export type BankPermission = 'read' | 'write' | 'read_write';

export type ProviderStatus =
  | { state: 'disabled' }
  | { state: 'pending_download' }
  | { state: 'loading' }
  | { state: 'ready' }
  | { state: 'unavailable'; reason: string };

export interface MemoryRecord {
  id: string;
  bank: string;
  kind: MemoryKind;
  content: string;
  tags: string[];
  origin: MemoryOrigin;
  source_actor: string;
  confidence: number;
  access_count: number;
  last_accessed_ms?: number | null;
  valid_from_ms?: number | null;
  valid_to_ms?: number | null;
  superseded_by?: string | null;
  ingested_at_ms: number;
  episode_id?: string | null;
  stream_key?: string | null;
  start_event_id?: number | null;
  end_event_id?: number | null;
  has_embedding: boolean;
}

export interface EpisodeRecord {
  id: string;
  stream_key: string;
  bot_id?: string | null;
  channel_id?: string | null;
  start_event_id: number;
  end_event_id: number;
  started_at_ms: number;
  ended_at_ms: number;
  summary: string;
  tags: string[];
  status: string;
}

export interface EntitySummary {
  id: string;
  canonical_name: string;
  kind: string;
  aliases: string[];
  mention_count: number;
}

export interface MemoryEdgeRecord {
  src_id: string;
  dst_id: string;
  edge_kind: EdgeKind;
  weight: number;
  created_at_ms: number;
}

export interface MemoryDetail {
  memory: MemoryRecord;
  entities: EntitySummary[];
  edges: MemoryEdgeRecord[];
  evidence: EpisodeRecord[];
}

export interface RecallExplain {
  vector_sim?: number | null;
  bm25_score?: number | null;
  lexical_coverage?: number | null;
  graph_activation?: number | null;
  rrf_score: number;
  rerank_score?: number | null;
  recency_modifier: number;
  final_score: number;
  admitted: boolean;
}

export interface MemoryHit {
  memory: MemoryRecord;
  score: number;
  explain?: RecallExplain | null;
}

export interface BankSummary {
  bank: string;
  active_count: number;
  historical_count: number;
  latest_ingested_ms?: number | null;
}

export interface MemoryStatusReport {
  backend: string;
  db_path: string;
  db_bytes: number;
  schema_version: number;
  active_memories: number;
  historical_memories: number;
  entities: number;
  edges: number;
  banks: number;
  episodes: number;
  cursors_tracked: number;
  mental_models: number;
  mental_models_dirty: number;
  last_dream_ms?: number | null;
  embeddings_ready: number;
  embeddings_pending: number;
  embedder_model: string;
  embedder_status: ProviderStatus;
  reranker_model: string;
  reranker_status: ProviderStatus;
  hf_endpoint_resolved?: string | null;
  config_revision: number;
}

export interface MemorySearchResponse {
  hits: MemoryHit[];
  abstained: boolean;
  abstain_reason?: string | null;
  candidates_evaluated: number;
  elapsed_ms: number;
}

export interface MemoryListResponse {
  memories: MemoryRecord[];
  has_more: boolean;
  total: number;
}

export interface MemoryInspectResponse {
  detail: MemoryDetail;
  peer_previews?: Record<string, string>;
}

export interface MemoryRememberResponse {
  memory: MemoryRecord;
  created: boolean;
  edges_created: number;
}

export interface MemoryForgetResponse {
  memory_id: string;
  bank: string;
  valid_to_ms: number;
  invalidated: boolean;
}

export interface BankAclRule {
  bot_id: string;
  bank_pattern: string;
  permission: BankPermission;
  source: string;
  updated_at_ms: number;
}

export interface MemoryAclGetResponse {
  bot_id: string;
  bot_owner?: string | null;
  default_deny: boolean;
  explicit_rules: BankAclRule[];
  effective_read_patterns: string[];
  effective_write_patterns: string[];
}

export interface MemoryAclSetResponse {
  bot_id: string;
  explicit_rules: BankAclRule[];
}

export interface MemoryBankListResponse {
  banks: BankSummary[];
}

export interface MentalModelRecord {
  slug: string;
  bank_pattern: string;
  exposure: string;
  query_prompt: string;
  max_bytes?: number;
  compiled_md: string;
  content_sha256: string;
  source_ids: string[];
  dirty: boolean;
  updated_at_ms: number;
}

export interface MemoryDreamReport {
  ingested_warm: boolean;
  conflicts_evaluated: number;
  memories_superseded: number;
  entities_consolidated: number;
  observations_created: number;
  models_recompiled: number;
  slots_updated: number;
  slots_deleted: number;
  elapsed_ms: number;
}

export interface MemoryModelsResponse {
  models: MentalModelRecord[];
  total_slot_bytes: number;
  reserved_slot_bytes?: number;
  max_slot_bytes: number;
}

export interface MemoryExportResponse {
  markdown: string;
  active_count: number;
  historical_count: number;
  models_count: number;
}

export interface MemoryEntityLink {
  memory_id: string;
  entity_id: string;
}

export interface MemoryGraphResponse {
  nodes: MemoryRecord[];
  edges: MemoryEdgeRecord[];
  entities: EntitySummary[];
  memory_entities: MemoryEntityLink[];
  truncated: boolean;
  total_nodes: number;
}

export interface MemoryEntityListResponse {
  entities: EntitySummary[];
  has_more: boolean;
  total: number;
}

export const MEMORY_KIND_META: Record<
  MemoryKind,
  { label: string; dotClass: string; colorVar: string }
> = {
  world: { label: '事实', dotClass: 'bg-chart-4', colorVar: '--chart-4' },
  experience: { label: '经历', dotClass: 'bg-chart-1', colorVar: '--chart-1' },
  observation: { label: '洞察', dotClass: 'bg-chart-2', colorVar: '--chart-2' },
};

export const EDGE_KIND_META: Record<
  EdgeKind,
  { label: string; dotClass: string; colorVar: string; dashed?: boolean }
> = {
  entity: { label: '同实体', dotClass: 'bg-chart-4', colorVar: '--chart-4' },
  causal: { label: '因果', dotClass: 'bg-chart-1', colorVar: '--chart-1' },
  derived: { label: '衍生', dotClass: 'bg-chart-2', colorVar: '--chart-2' },
  supersedes: { label: '替代', dotClass: 'bg-chart-3', colorVar: '--chart-3', dashed: true },
  semantic: { label: '语义', dotClass: 'bg-muted', colorVar: '--ink-muted' },
  temporal: { label: '时序', dotClass: 'bg-muted/65', colorVar: '--ink-muted' },
};

export const ALL_EDGE_KINDS: readonly EdgeKind[] = [
  'entity',
  'causal',
  'derived',
  'supersedes',
  'semantic',
  'temporal',
] as const;

export const BANK_PERMISSION_LABELS: Record<BankPermission, string> = {
  read: '只读',
  write: '只写',
  read_write: '读写',
};

const ENTITY_KIND_LABELS: Record<string, string> = {
  person: '人物',
  project: '项目',
  organization: '组织',
  org: '组织',
  tool: '工具',
  software: '工具',
  service: '服务',
  place: '地点',
  location: '地点',
  concept: '概念',
  device: '设备',
  host: '设备',
  node: '设备',
  topic: '主题',
};

export function formatEntityKind(kind: string): string {
  const normalized = kind.trim().toLowerCase();
  return ENTITY_KIND_LABELS[normalized] ?? kind;
}

export function formatMemoryActor(actor: string, botNames?: ReadonlyMap<string, string>): string {
  const trimmed = actor.trim();
  if (!trimmed) return '—';
  if (trimmed === 'foreground') return '主脑';
  if (trimmed === 'operator' || trimmed.startsWith('control:')) return '手动';
  if (trimmed === 'system') return '系统';
  if (trimmed.startsWith('bot:')) {
    const id = trimmed.slice(4);
    return botNames?.get(id) ?? '分身';
  }
  if (trimmed.startsWith('bot_')) {
    return botNames?.get(trimmed) ?? '分身';
  }
  if (trimmed.startsWith('ext:')) {
    return '扩展';
  }
  return '其他';
}

export function formatMentalModelTitle(slug: string): string {
  if (slug === 'self_private') return '个人画像';
  if (slug === 'peer_profiles') return '人物档案';
  if (slug === 'self_prefs') return '偏好摘要';
  return slug;
}

export function summarizeProviderStatus(status: ProviderStatus | undefined): {
  label: string;
  tone: 'ok' | 'warn' | 'muted';
} | null {
  if (!status) return null;
  switch (status.state) {
    case 'ready':
      return { label: '语义检索就绪', tone: 'ok' };
    case 'pending_download':
      return { label: '嵌入模型下载中', tone: 'warn' };
    case 'loading':
      return { label: '嵌入引擎加载中', tone: 'warn' };
    case 'disabled':
      return { label: '仅关键词召回', tone: 'muted' };
    case 'unavailable':
      return { label: '语义引擎降级', tone: 'warn' };
  }
}
