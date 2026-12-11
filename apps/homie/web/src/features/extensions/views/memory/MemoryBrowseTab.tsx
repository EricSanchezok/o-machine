import { useCallback, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { cn } from '@/design/cn';
import { formatRelativeTime } from '@/design/format';
import { CloseIcon, HistoryClockIcon, MemoryIcon, SearchIcon, TrashIcon } from '@/design/icons';
import {
  Badge,
  Button,
  ConfirmDialog,
  EmptyState,
  FilterChips,
  IconButton,
  Input,
  Select,
  Skeleton,
} from '@/design/primitives';
import { MetricStrip } from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  type BankSummary,
  MEMORY_KIND_META,
  type MemoryForgetResponse,
  type MemoryHit,
  type MemoryKind,
  type MemoryListResponse,
  type MemoryRecord,
  type MemorySearchResponse,
  type MemoryStatusReport,
  summarizeProviderStatus,
} from '@/features/extensions/views/memory/types';

export interface MemoryBrowseTabProps {
  namespace: string | null;
  status: MemoryStatusReport | null;
  banks: readonly BankSummary[];
  refreshTick: number;
  selectedBank: string;
  onSelectBank: (bank: string) => void;
  searchQuery: string;
  onSearchQueryChange: (q: string) => void;
  onInspectMemory: (memoryId: string) => void;
  onMutated: () => void;
}

const PAGE_SIZE = 30;

function formatChannelScore(label: string, val: number | null | undefined): string | null {
  if (val === null || val === undefined || !Number.isFinite(val)) return null;
  return `${label} ${val.toFixed(2)}`;
}

/**
 * Primary `记忆` tab: calm single-line MetricStrip, unified semantic search (`memory.search`)
 * seamlessly falling back to newest-first browsing (`memory.list`), bank/kind/historical filters,
 * and tactile single-column memory cards with hover-only forget actions.
 */
export function MemoryBrowseTab({
  namespace,
  status,
  banks,
  refreshTick,
  selectedBank,
  onSelectBank,
  searchQuery,
  onSearchQueryChange,
  onInspectMemory,
  onMutated,
}: MemoryBrowseTabProps) {
  const [kindFilter, setKindFilter] = useState<'all' | MemoryKind>('all');
  const [includeHistorical, setIncludeHistorical] = useState(false);
  const [showExplain, setShowExplain] = useState(false);

  const [debouncedQuery, setDebouncedQuery] = useState(searchQuery);
  const [memories, setMemories] = useState<MemoryRecord[]>([]);
  const [total, setTotal] = useState(0);
  const [hasMore, setHasMore] = useState(false);
  const [loading, setLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);

  const [searchHits, setSearchHits] = useState<MemoryHit[]>([]);
  const [abstained, setAbstained] = useState(false);
  const [abstainReason, setAbstainReason] = useState<string | null>(null);
  const [searchLatencyMs, setSearchLatencyMs] = useState<number | null>(null);
  const [forgetTarget, setForgetTarget] = useState<MemoryRecord | null>(null);
  const [forgetting, setForgetting] = useState(false);

  const reqIdRef = useRef(0);
  const hasLoadedRef = useRef(false);
  const prevQueryKeyRef = useRef('');

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedQuery(searchQuery.trim());
    }, 220);
    return () => window.clearTimeout(timer);
  }, [searchQuery]);

  const isSearching = debouncedQuery.length > 0;

  const loadData = useCallback(
    async (offset = 0, append = false, silent = false) => {
      const reqId = ++reqIdRef.current;
      if (!namespace) {
        setMemories([]);
        setSearchHits([]);
        setLoading(false);
        return;
      }
      if (append) {
        setLoadingMore(true);
      } else if (!silent || !hasLoadedRef.current) {
        setLoading(true);
      }
      try {
        const bankParam = selectedBank === '__all__' ? undefined : selectedBank;
        const kindParam = kindFilter === 'all' ? undefined : kindFilter;

        if (debouncedQuery.length > 0) {
          const res = await callExtensionJson<MemorySearchResponse>(namespace, 'search', {
            query: debouncedQuery,
            bank: bankParam,
            kind: kindParam,
            include_historical: includeHistorical,
            limit: 24,
            explain: showExplain,
          });
          if (reqId !== reqIdRef.current) return;
          hasLoadedRef.current = true;
          setSearchHits(res.hits);
          setAbstained(res.abstained);
          setAbstainReason(res.abstain_reason ?? null);
          setSearchLatencyMs(res.elapsed_ms);
          setHasMore(false);
        } else {
          const res = await callExtensionJson<MemoryListResponse>(namespace, 'list', {
            bank: bankParam,
            kind: kindParam,
            include_historical: includeHistorical,
            limit: PAGE_SIZE,
            offset,
          });
          if (reqId !== reqIdRef.current) return;
          hasLoadedRef.current = true;
          setMemories((prev) => (append ? [...prev, ...res.memories] : res.memories));
          setTotal(res.total);
          setHasMore(res.has_more);
          setSearchHits([]);
          setAbstained(false);
          setAbstainReason(null);
          setSearchLatencyMs(null);
        }
      } catch (err) {
        if (reqId === reqIdRef.current) {
          toast.error(formatBridgeError(err));
        }
      } finally {
        if (reqId === reqIdRef.current) {
          setLoading(false);
          setLoadingMore(false);
        }
      }
    },
    [debouncedQuery, includeHistorical, kindFilter, namespace, selectedBank, showExplain],
  );

  // Trigger reload on filters, debounced query, or parent refreshTick (silent on background signals).
  useEffect(() => {
    const queryKey = `${namespace ?? ''}:${selectedBank}:${kindFilter}:${includeHistorical}:${debouncedQuery}:${showExplain}`;
    const isQueryChange = prevQueryKeyRef.current !== queryKey;
    prevQueryKeyRef.current = queryKey;
    void refreshTick;
    void loadData(0, false, !isQueryChange);
    return () => {
      reqIdRef.current += 1;
    };
  }, [
    debouncedQuery,
    includeHistorical,
    kindFilter,
    loadData,
    namespace,
    refreshTick,
    selectedBank,
    showExplain,
  ]);

  async function handleConfirmForget() {
    if (!namespace || !forgetTarget || forgetting) return;
    setForgetting(true);
    try {
      await callExtensionJson<MemoryForgetResponse>(namespace, 'forget', {
        memory_id: forgetTarget.id,
        reason: 'operator_quick_forget_from_homie',
      });
      toast.success('已遗忘该记忆');
      setForgetTarget(null);
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setForgetting(false);
    }
  }

  const providerHint = summarizeProviderStatus(status?.embedder_status);
  const bankOptions = [
    {
      value: '__all__',
      label: '全部',
      count: status
        ? includeHistorical
          ? status.active_memories + status.historical_memories
          : status.active_memories
        : undefined,
    },
    ...banks.map((b) => ({
      value: b.bank,
      label: b.bank,
      count: includeHistorical ? b.active_count + b.historical_count : b.active_count,
    })),
  ];

  const rows: Array<{ mem: MemoryRecord; hit?: MemoryHit }> = isSearching
    ? searchHits.map((hit) => ({ mem: hit.memory, hit }))
    : memories.map((mem) => ({ mem }));

  return (
    <div className="space-y-4">
      {/* Calm Single-Line Telemetry Strip */}
      {status ? (
        <MetricStrip
          items={[
            { value: status.active_memories, label: '条记忆' },
            { value: status.entities, label: '实体' },
            { value: status.banks, label: '库' },
            ...(status.historical_memories > 0
              ? [{ value: status.historical_memories, label: '历史', muted: true }]
              : []),
          ]}
          right={
            providerHint ? (
              <span className="inline-flex items-center gap-1.5 text-2xs text-muted">
                <span
                  className={cn(
                    'h-1.5 w-1.5 rounded-pill',
                    providerHint.tone === 'ok'
                      ? 'bg-ok'
                      : providerHint.tone === 'warn'
                        ? 'bg-warn'
                        : 'bg-wash-hover',
                  )}
                />
                <span>{providerHint.label}</span>
              </span>
            ) : null
          }
        />
      ) : null}

      {/* Unified Semantic Search & Kind / Historical Controls */}
      <div className="flex flex-wrap items-center gap-2">
        <div className="relative min-w-[220px] flex-1">
          <SearchIcon className="pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
          <Input
            value={searchQuery}
            onChange={(ev) => onSearchQueryChange(ev.target.value)}
            placeholder="语义检索或按关键词过滤记忆…"
            className="h-8.5 rounded-pill pr-8 pl-8.5 text-xs"
          />
          {searchQuery ? (
            <button
              type="button"
              aria-label="清空搜索"
              onClick={() => onSearchQueryChange('')}
              className="absolute top-1/2 right-2.5 flex h-4.5 w-4.5 -translate-y-1/2 cursor-pointer items-center justify-center rounded-pill text-muted outline-none hover:bg-wash-hover hover:text-primary"
            >
              <CloseIcon className="h-3 w-3" />
            </button>
          ) : null}
        </div>

        <Select
          value={kindFilter}
          onValueChange={(v) => setKindFilter(v as 'all' | MemoryKind)}
          label="记忆类型"
          className="h-8.5 w-28 min-w-0 shrink-0 rounded-pill"
          options={[
            { value: 'all', label: '全部类型' },
            { value: 'world', label: '事实' },
            { value: 'experience', label: '经历' },
            { value: 'observation', label: '洞察' },
          ]}
        />

        <button
          type="button"
          aria-pressed={includeHistorical}
          onClick={() => setIncludeHistorical((v) => !v)}
          className={cn(
            'inline-flex h-8.5 cursor-pointer items-center gap-1.5 rounded-pill px-3 text-xs font-medium transition-colors outline-none',
            includeHistorical
              ? 'homie-tactile-accent text-accent-fg'
              : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
          )}
        >
          <HistoryClockIcon className="h-3.5 w-3.5" />
          <span>含历史</span>
        </button>

        {isSearching ? (
          <button
            type="button"
            aria-pressed={showExplain}
            onClick={() => setShowExplain((v) => !v)}
            className={cn(
              'inline-flex h-8.5 cursor-pointer items-center gap-1 rounded-pill px-3 text-xs font-medium transition-colors outline-none',
              showExplain
                ? 'bg-accent-wash text-accent'
                : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
            )}
          >
            <span>评分依据</span>
          </button>
        ) : null}
      </div>

      {/* Bank Filter Chips */}
      {banks.length > 0 ? (
        <FilterChips
          size="xs"
          value={selectedBank}
          onValueChange={onSelectBank}
          options={bankOptions}
        />
      ) : null}

      {/* Search Meta Line (only when actively searching) */}
      {isSearching && !loading ? (
        <div className="flex items-center justify-between px-1 text-2xs text-muted">
          <span>
            {abstained
              ? `未命中高相关记忆${abstainReason ? `（${abstainReason}）` : ''}`
              : `召回 ${searchHits.length} 条相关记忆`}
          </span>
          {searchLatencyMs !== null ? (
            <span className="font-mono tabular-nums">{searchLatencyMs} ms</span>
          ) : null}
        </div>
      ) : null}

      {/* Memory Cards Stream */}
      {loading ? (
        <div className="space-y-2.5">
          <Skeleton className="h-24 rounded-lg" />
          <Skeleton className="h-24 rounded-lg" />
          <Skeleton className="h-24 rounded-lg" />
        </div>
      ) : rows.length === 0 ? (
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<MemoryIcon className="h-7 w-7" />}
            label={isSearching ? '没有匹配的记忆' : '暂无记忆记录'}
            className="py-14"
          />
        </div>
      ) : (
        <div className="space-y-2.5">
          {rows.map(({ mem, hit }) => {
            const kindMeta = MEMORY_KIND_META[mem.kind];
            const isActive = !mem.valid_to_ms;
            const explain = showExplain ? hit?.explain : null;
            const explainParts = explain
              ? [
                  formatChannelScore('向量', explain.vector_sim),
                  formatChannelScore('关键词', explain.bm25_score),
                  formatChannelScore('图谱', explain.graph_activation),
                  formatChannelScore('重排', explain.rerank_score),
                ].filter((part): part is string => part !== null)
              : [];

            return (
              <div
                key={mem.id}
                className={cn(
                  'group homie-row-luminous relative rounded-lg transition-colors hover:bg-wash',
                  !isActive && 'opacity-65',
                )}
              >
                <button
                  type="button"
                  onClick={() => onInspectMemory(mem.id)}
                  className="block w-full cursor-pointer px-4 py-3.5 pr-11 text-left outline-none"
                >
                  <p
                    className={cn(
                      'line-clamp-4 text-sm leading-relaxed text-primary',
                      !isActive && 'text-secondary line-through decoration-muted/50',
                    )}
                  >
                    {mem.content}
                  </p>

                  <div className="mt-2.5 flex flex-wrap items-center gap-x-2.5 gap-y-1 text-2xs text-muted">
                    <span className="inline-flex items-center gap-1.5 font-medium text-secondary">
                      <span className={cn('h-1.5 w-1.5 rounded-pill', kindMeta.dotClass)} />
                      <span>{kindMeta.label}</span>
                    </span>
                    <span className="font-mono">{mem.bank}</span>
                    <span>{formatRelativeTime(mem.ingested_at_ms)}</span>
                    {!isActive ? (
                      <Badge tone="neutral">{mem.superseded_by ? '已更新' : '已遗忘'}</Badge>
                    ) : null}
                    {mem.tags.slice(0, 3).map((tag) => (
                      <span key={tag} className="rounded-pill bg-wash px-1.5 py-0.5 font-mono">
                        #{tag}
                      </span>
                    ))}
                    {hit ? (
                      <span className="ml-auto font-mono text-secondary tabular-nums">
                        {hit.score.toFixed(2)}
                      </span>
                    ) : null}
                  </div>

                  {explain && explainParts.length > 0 ? (
                    <div className="mt-2 flex flex-wrap items-center gap-2 border-t border-hairline pt-2 font-mono text-2xs text-muted tabular-nums">
                      {explainParts.map((part) => (
                        <span key={part}>{part}</span>
                      ))}
                      <span>近因 ×{explain.recency_modifier.toFixed(2)}</span>
                    </div>
                  ) : null}
                </button>

                {isActive ? (
                  <div className="absolute top-3 right-3 opacity-0 transition-opacity group-hover:opacity-100">
                    <IconButton
                      label="遗忘这条记忆"
                      tooltipSide="left"
                      disabled={forgetting}
                      onClick={() => setForgetTarget(mem)}
                      className="h-7 w-7 text-muted hover:text-err"
                    >
                      <TrashIcon className="h-3.5 w-3.5" />
                    </IconButton>
                  </div>
                ) : null}
              </div>
            );
          })}

          {hasMore && !isSearching ? (
            <div className="flex items-center justify-center pt-1">
              <Button
                size="sm"
                variant="soft"
                disabled={loadingMore}
                onClick={() => void loadData(memories.length, true)}
              >
                {loadingMore ? '加载中…' : `加载更多（${memories.length}/${total}）`}
              </Button>
            </div>
          ) : null}
        </div>
      )}

      <ConfirmDialog
        open={forgetTarget !== null}
        onOpenChange={(next) => {
          if (!next) setForgetTarget(null);
        }}
        title="遗忘记忆"
        confirmLabel="确认遗忘"
        busy={forgetting}
        onConfirm={handleConfirmForget}
      >
        {forgetTarget ? (
          <div className="space-y-2 text-xs text-secondary">
            <p className="line-clamp-3 rounded-sm bg-wash px-3 py-2 leading-relaxed text-primary">
              {forgetTarget.content}
            </p>
            <p>遗忘后将不再参与后续召回，仅可在「含历史」视图中回看。</p>
          </div>
        ) : null}
      </ConfirmDialog>
    </div>
  );
}
