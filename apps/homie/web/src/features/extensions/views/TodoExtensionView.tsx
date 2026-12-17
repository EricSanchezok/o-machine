import { AnimatePresence, motion } from 'motion/react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge, isTauriRuntime } from '@/bridge/client';
import type { BotSummary } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { copyToClipboard } from '@/design/clipboard';
import { cn } from '@/design/cn';
import { formatRelativeTime } from '@/design/format';
import {
  ArchiveIcon,
  CaretDownIcon,
  CaretRightIcon,
  CheckCircleIcon,
  CopyIcon,
  ExportIcon,
  ExternalLinkIcon,
  HistoryClockIcon,
  MinusIcon,
  TodoIcon,
  WarningIcon,
} from '@/design/icons';
import { SPRING_FLUID } from '@/design/motion';
import {
  Badge,
  Button,
  ConfirmDialog,
  EmptyState,
  FilterChips,
  IconButton,
  MenuItem,
  SegmentedTabs,
  Skeleton,
  Switch,
} from '@/design/primitives';
import { useBotWorkspaceStore } from '@/features/bots/botWorkspaceStore';
import { ExtensionExportDialog } from '@/features/extensions/components/ExtensionExportDialog';
import { ExtensionPageShell } from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson, useExtensionSignalRefresh } from '@/features/extensions/rpc';
import type { ExtensionViewProps } from '@/features/extensions/views/ExtensionViewHost';

type TodoTabId = 'live' | 'history';
type LiveFilterId = 'all' | 'blocked' | 'paused';
type ExportFormat = 'markdown' | 'json';
type TodoItemStatus = 'pending' | 'in_progress' | 'blocked' | 'done' | 'skipped';
type TodoListState = 'active' | 'paused' | 'completed';
type ArchiveReason = 'completed' | 'replaced' | 'cleared' | 'bot_closed' | 'operator_cleared';

interface TodoItemRow {
  id: number;
  title: string;
  status: TodoItemStatus;
  note?: string | null;
  refs?: string[];
  updated_at_ms?: number;
}

interface TodoProgress {
  total: number;
  pending: number;
  in_progress: number;
  blocked: number;
  done: number;
  skipped: number;
}

interface TodoListSummary {
  bot_id: string;
  goal?: string | null;
  revision: number;
  state: TodoListState;
  updated_by?: string;
  progress?: TodoProgress;
  current_item?: string | null;
  items?: TodoItemRow[];
  created_at_ms?: number;
  updated_at_ms?: number;
}

interface TodoStatusReport {
  counts: {
    active: number;
    paused: number;
    completed: number;
    archived: number;
  };
}

interface TodoListResponse {
  lists: TodoListSummary[];
  next_cursor?: string | null;
}

interface TodoArchiveRecord {
  archive_id: string;
  bot_id: string;
  reason: ArchiveReason;
  updated_by?: string;
  goal?: string | null;
  revision: number;
  items: TodoItemRow[];
  created_at_ms: number;
  archived_at_ms: number;
}

interface TodoHistoryListResponse {
  archives: TodoArchiveRecord[];
  next_cursor?: string | null;
}

interface TodoExportResponse {
  format: ExportFormat;
  live_count: number;
  history_count: number;
  truncated: boolean;
  content: string;
}

function listStateMeta(state: TodoListState | undefined): {
  label: string;
  tone: 'ok' | 'warn' | 'neutral';
} {
  switch (state) {
    case 'active':
      return { label: '进行中', tone: 'ok' };
    case 'paused':
      return { label: '已暂停', tone: 'warn' };
    case 'completed':
      return { label: '待归档', tone: 'neutral' };
    default:
      return { label: '进行中', tone: 'neutral' };
  }
}

function archiveReasonMeta(reason: ArchiveReason): {
  label: string;
  tone: 'ok' | 'neutral';
} {
  switch (reason) {
    case 'completed':
      return { label: '已完成', tone: 'ok' };
    case 'replaced':
      return { label: '已替换', tone: 'neutral' };
    case 'cleared':
    case 'operator_cleared':
      return { label: '已清空', tone: 'neutral' };
    case 'bot_closed':
      return { label: '分身关闭', tone: 'neutral' };
  }
}

function attentionBadgeMeta(
  status: TodoItemStatus,
): { label: string; tone: 'accent' | 'err' | 'neutral' } | null {
  switch (status) {
    case 'in_progress':
      return { label: '进行中', tone: 'accent' };
    case 'blocked':
      return { label: '阻塞', tone: 'err' };
    case 'skipped':
      return { label: '已跳过', tone: 'neutral' };
    case 'done':
    case 'pending':
      return null;
  }
}

function computeCounts(items: readonly TodoItemRow[], progress?: TodoProgress) {
  if (progress) {
    return {
      total: progress.total,
      finished: progress.done + progress.skipped,
      blocked: progress.blocked,
    };
  }
  let finished = 0;
  let blocked = 0;
  for (const item of items) {
    if (item.status === 'done' || item.status === 'skipped') finished += 1;
    if (item.status === 'blocked') blocked += 1;
  }
  return { total: items.length, finished, blocked };
}

function isHttpUrl(raw: string): boolean {
  return /^https?:\/\//i.test(raw.trim());
}

function StatusGlyph({ status }: { status: TodoItemStatus }) {
  switch (status) {
    case 'done':
      return <CheckCircleIcon className="h-4 w-4 text-ok" />;
    case 'in_progress':
      return (
        <span className="flex h-4 w-4 items-center justify-center rounded-pill bg-accent-wash">
          <span className="h-2 w-2 animate-pulse rounded-pill bg-accent" />
        </span>
      );
    case 'blocked':
      return <WarningIcon className="h-4 w-4 text-err" />;
    case 'skipped':
      return (
        <span className="flex h-4 w-4 items-center justify-center rounded-pill bg-wash text-muted">
          <MinusIcon className="h-2.5 w-2.5" />
        </span>
      );
    case 'pending':
      return (
        <span className="block h-3.5 w-3.5 rounded-pill border-[1.5px] border-muted/55 bg-transparent transition-colors group-hover/toggle:border-accent" />
      );
  }
}

function TodoItemRefChip({ value }: { value: string }) {
  const external = isHttpUrl(value);

  async function handleClick() {
    if (external) {
      if (isTauriRuntime()) {
        try {
          await homieBridge.openExternalUrl(value);
        } catch (err) {
          toast.error(formatBridgeError(err));
        }
      } else {
        window.open(value, '_blank', 'noopener,noreferrer');
      }
      return;
    }
    await copyToClipboard(value, '已复制引用');
  }

  return (
    <button
      type="button"
      title={value}
      onClick={() => void handleClick()}
      className="inline-flex max-w-full cursor-pointer items-center gap-1 rounded-sm bg-wash px-2 py-0.5 font-mono text-2xs text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
    >
      {external ? (
        <ExternalLinkIcon className="h-3 w-3 shrink-0 text-accent" />
      ) : (
        <CopyIcon className="h-3 w-3 shrink-0 text-muted" />
      )}
      <span className="truncate">{value}</span>
    </button>
  );
}

function TodoChecklistRow({
  item,
  interactive,
  busy,
  onToggle,
}: {
  item: TodoItemRow;
  interactive: boolean;
  busy: boolean;
  onToggle?: (item: TodoItemRow) => void;
}) {
  const [expanded, setExpanded] = useState(false);

  const note = item.note?.trim() || '';
  const refs = item.refs ?? [];
  const hasDetail = note.length > 0 || refs.length > 0;
  const terminal = item.status === 'done' || item.status === 'skipped';
  const attention = attentionBadgeMeta(item.status);

  return (
    <div className="px-4 py-2.5 text-xs">
      <div className="flex items-start gap-2.5">
        {interactive && onToggle ? (
          <button
            type="button"
            disabled={busy}
            aria-label={item.status === 'done' ? '标记为待开始' : '标记为已完成'}
            title={item.status === 'done' ? '恢复待开始' : '标记已完成'}
            onClick={() => onToggle(item)}
            className="group/toggle mt-0.5 flex h-4 w-4 shrink-0 cursor-pointer items-center justify-center rounded-pill transition-transform outline-none hover:scale-110 disabled:cursor-wait disabled:opacity-50"
          >
            <StatusGlyph status={item.status} />
          </button>
        ) : (
          <span className="mt-0.5 flex h-4 w-4 shrink-0 items-center justify-center">
            <StatusGlyph status={item.status} />
          </span>
        )}

        <div className="min-w-0 flex-1">
          {hasDetail ? (
            <button
              type="button"
              onClick={() => setExpanded((v) => !v)}
              className="group flex w-full cursor-pointer items-start justify-between gap-3 text-left outline-none"
            >
              <div className="min-w-0 flex-1">
                <p
                  className={cn(
                    'leading-snug break-words',
                    terminal ? 'text-muted line-through' : 'text-primary',
                  )}
                >
                  {item.title || '未命名事项'}
                </p>
                {!expanded ? (
                  <div className="mt-0.5 flex items-center gap-2 text-2xs text-muted">
                    {note ? <span className="min-w-0 truncate">{note}</span> : null}
                    {refs.length > 0 ? (
                      <span className="shrink-0 whitespace-nowrap font-mono text-2xs text-muted">
                        {refs.length} 条引用
                      </span>
                    ) : null}
                  </div>
                ) : null}
              </div>

              <div className="flex shrink-0 items-center gap-1.5 pt-0.5">
                {attention ? <Badge tone={attention.tone}>{attention.label}</Badge> : null}
                {expanded ? (
                  <CaretDownIcon className="h-3.5 w-3.5 text-muted" />
                ) : (
                  <CaretRightIcon className="h-3.5 w-3.5 text-muted opacity-60 transition-opacity group-hover:opacity-100" />
                )}
              </div>
            </button>
          ) : (
            <div className="flex items-start justify-between gap-3">
              <p
                className={cn(
                  'min-w-0 flex-1 leading-snug break-words',
                  terminal ? 'text-muted line-through' : 'text-primary',
                )}
              >
                {item.title || '未命名事项'}
              </p>
              {attention ? (
                <div className="shrink-0 pt-0.5">
                  <Badge tone={attention.tone}>{attention.label}</Badge>
                </div>
              ) : null}
            </div>
          )}

          <AnimatePresence initial={false}>
            {expanded && hasDetail ? (
              <motion.div
                key="todo-item-detail"
                initial={{ opacity: 0, height: 0 }}
                animate={{ opacity: 1, height: 'auto' }}
                exit={{ opacity: 0, height: 0 }}
                transition={SPRING_FLUID}
                className="overflow-hidden"
              >
                <div className="mt-2 space-y-2 rounded-sm bg-wash/65 px-3 py-2">
                  {note ? (
                    <p className="text-2xs leading-relaxed whitespace-pre-wrap break-words text-secondary select-text">
                      {note}
                    </p>
                  ) : null}
                  {refs.length > 0 ? (
                    <div className="flex flex-wrap gap-1.5">
                      {refs.map((ref) => (
                        <TodoItemRefChip key={ref} value={ref} />
                      ))}
                    </div>
                  ) : null}
                </div>
              </motion.div>
            ) : null}
          </AnimatePresence>
        </div>
      </div>
    </div>
  );
}

function ProgressBar({ finished, total }: { finished: number; total: number }) {
  const pct = total > 0 ? Math.min(100, Math.round((finished / total) * 100)) : 0;
  return (
    <div aria-hidden="true" className="h-1.5 w-14 shrink-0 overflow-hidden rounded-pill bg-wash">
      <div
        className="h-full rounded-pill bg-ok transition-[width] duration-300 ease-out"
        style={{ width: `${pct}%` }}
      />
    </div>
  );
}

function BotLinkTitle({
  botId,
  label,
  onOpenBot,
}: {
  botId: string;
  label: string;
  onOpenBot: (botId: string) => void;
}) {
  return (
    <button
      type="button"
      onClick={(ev) => {
        ev.stopPropagation();
        onOpenBot(botId);
      }}
      className="group/bot inline-flex max-w-full cursor-pointer items-center gap-1 text-left text-xs font-semibold text-primary transition-colors outline-none hover:text-accent"
    >
      <span className="truncate">{label}</span>
      <ExternalLinkIcon className="h-3 w-3 shrink-0 text-muted opacity-0 transition-opacity group-hover/bot:opacity-100" />
    </button>
  );
}

function HistoryArchiveCard({
  record,
  botLabel,
  onOpenBot,
}: {
  record: TodoArchiveRecord;
  botLabel: string;
  onOpenBot: (botId: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const counts = computeCounts(record.items);
  const reason = archiveReasonMeta(record.reason);

  return (
    <section className="homie-row-luminous overflow-hidden rounded-lg">
      <div className="flex items-start justify-between gap-3 px-4 py-3 transition-colors hover:bg-wash/50">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
            <BotLinkTitle botId={record.bot_id} label={botLabel} onOpenBot={onOpenBot} />
            <span className="text-2xs text-muted">{formatRelativeTime(record.archived_at_ms)}</span>
          </div>
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen((v) => !v)}
            className="mt-0.5 block w-full cursor-pointer text-left outline-none"
          >
            <p className="line-clamp-2 text-2xs leading-relaxed text-secondary">
              {record.goal || `共 ${counts.total} 项步骤`}
            </p>
          </button>
        </div>

        <button
          type="button"
          aria-expanded={open}
          aria-label={open ? '收起归档步骤' : '展开归档步骤'}
          onClick={() => setOpen((v) => !v)}
          className="flex shrink-0 cursor-pointer items-center gap-2 pt-0.5 outline-none"
        >
          <span className="font-mono text-2xs text-muted tabular-nums">
            {counts.finished}/{counts.total}
          </span>
          <Badge tone={reason.tone}>{reason.label}</Badge>
          {open ? (
            <CaretDownIcon className="h-3.5 w-3.5 text-muted" />
          ) : (
            <CaretRightIcon className="h-3.5 w-3.5 text-muted" />
          )}
        </button>
      </div>

      <AnimatePresence initial={false}>
        {open ? (
          <motion.div
            key="archive-items"
            initial={{ opacity: 0, height: 0 }}
            animate={{ opacity: 1, height: 'auto' }}
            exit={{ opacity: 0, height: 0 }}
            transition={SPRING_FLUID}
            className="overflow-hidden border-t border-hairline"
          >
            {record.items.length === 0 ? (
              <p className="px-4 py-3 text-xs text-muted">暂无条目</p>
            ) : (
              <div className="divide-y divide-hairline">
                {record.items.map((item) => (
                  <TodoChecklistRow key={item.id} item={item} interactive={false} busy={false} />
                ))}
              </div>
            )}
          </motion.div>
        ) : null}
      </AnimatePresence>
    </section>
  );
}

/**
 * First-party L1 view for O-Machine's `todo@1.0` contract.
 * Intentionally calm and lightweight: live Bot checklists with 5-state semantic icons, expandable
 * notes & artifact refs, 1-click Bot thread jump, CAS status toggle/clear, archived history, and
 * Markdown/JSON export.
 */
export default function TodoExtensionView({ extension, services }: ExtensionViewProps) {
  const bots = useHomieStore((s) => s.bots.bots);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);

  const primaryNamespace = services[0]?.namespace ?? null;

  const [tab, setTab] = useState<TodoTabId>('live');
  const [liveFilter, setLiveFilter] = useState<LiveFilterId>('all');
  const [status, setStatus] = useState<TodoStatusReport | null>(null);
  const [lists, setLists] = useState<TodoListSummary[]>([]);
  const [archives, setArchives] = useState<TodoArchiveRecord[]>([]);
  const [historyCursor, setHistoryCursor] = useState<string | null>(null);
  const [loadingLive, setLoadingLive] = useState(false);
  const [loadingHistory, setLoadingHistory] = useState(false);
  const [loadingMoreHistory, setLoadingMoreHistory] = useState(false);
  const [mutatingKey, setMutatingKey] = useState<string | null>(null);

  const [clearTarget, setClearTarget] = useState<TodoListSummary | null>(null);
  const [clearing, setClearing] = useState(false);

  const [exportOpen, setExportOpen] = useState(false);
  const [exportFormat, setExportFormat] = useState<ExportFormat>('markdown');
  const [exportIncludeHistory, setExportIncludeHistory] = useState(false);

  const liveReqIdRef = useRef(0);
  const historyReqIdRef = useRef(0);
  const historyLoadedRef = useRef(false);

  const botById = useMemo(() => {
    const map = new Map<string, BotSummary>();
    for (const bot of bots) {
      map.set(bot.id, bot);
    }
    return map;
  }, [bots]);

  const resolveBotLabel = useCallback(
    (botId: string) => botById.get(botId)?.name || botId,
    [botById],
  );

  const openBotThread = useCallback(
    (botId: string) => {
      const bot = botById.get(botId);
      const botStore = useBotWorkspaceStore.getState();
      if (!bot || bot.status === 'closed') {
        botStore.openArchivedView(false);
      } else {
        botStore.closeArchivedView();
      }
      botStore.selectBot(botId);
      setActiveTab('bots');
    },
    [botById, setActiveTab],
  );

  const loadLive = useCallback(async () => {
    const reqId = ++liveReqIdRef.current;
    if (!primaryNamespace) {
      setStatus(null);
      setLists([]);
      setLoadingLive(false);
      return;
    }
    setLoadingLive(true);
    try {
      const [statusRes, listRes] = await Promise.all([
        callExtensionJson<TodoStatusReport>(primaryNamespace, 'status'),
        callExtensionJson<TodoListResponse>(primaryNamespace, 'list', {
          include_items: true,
          limit: 50,
        }),
      ]);
      if (reqId !== liveReqIdRef.current) return;
      setStatus(statusRes);
      setLists(listRes.lists ?? []);
    } catch (err) {
      if (reqId === liveReqIdRef.current) {
        toast.error(formatBridgeError(err));
      }
    } finally {
      if (reqId === liveReqIdRef.current) {
        setLoadingLive(false);
      }
    }
  }, [primaryNamespace]);

  const loadHistory = useCallback(async () => {
    const reqId = ++historyReqIdRef.current;
    if (!primaryNamespace) {
      setArchives([]);
      setHistoryCursor(null);
      setLoadingHistory(false);
      return;
    }
    setLoadingHistory(true);
    try {
      const res = await callExtensionJson<TodoHistoryListResponse>(
        primaryNamespace,
        'history.list',
        { limit: 20 },
      );
      if (reqId !== historyReqIdRef.current) return;
      setArchives(res.archives ?? []);
      setHistoryCursor(res.next_cursor ?? null);
      historyLoadedRef.current = true;
    } catch (err) {
      if (reqId === historyReqIdRef.current) {
        toast.error(formatBridgeError(err));
      }
    } finally {
      if (reqId === historyReqIdRef.current) {
        setLoadingHistory(false);
      }
    }
  }, [primaryNamespace]);

  const loadMoreHistory = useCallback(async () => {
    if (!primaryNamespace || !historyCursor || loadingMoreHistory) return;
    setLoadingMoreHistory(true);
    try {
      const res = await callExtensionJson<TodoHistoryListResponse>(
        primaryNamespace,
        'history.list',
        { limit: 20, cursor: historyCursor },
      );
      setArchives((prev) => {
        const seen = new Set(prev.map((entry) => entry.archive_id));
        const next = (res.archives ?? []).filter((entry) => !seen.has(entry.archive_id));
        return [...prev, ...next];
      });
      setHistoryCursor(res.next_cursor ?? null);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setLoadingMoreHistory(false);
    }
  }, [historyCursor, loadingMoreHistory, primaryNamespace]);

  useEffect(() => {
    historyLoadedRef.current = false;
    void loadLive();
    return () => {
      liveReqIdRef.current += 1;
      historyReqIdRef.current += 1;
    };
  }, [loadLive]);

  useEffect(() => {
    if (tab === 'history' && !historyLoadedRef.current) {
      void loadHistory();
    }
  }, [loadHistory, tab]);

  const refreshActive = useCallback(() => {
    void loadLive();
    if (tab === 'history' || historyLoadedRef.current) {
      void loadHistory();
    }
  }, [loadHistory, loadLive, tab]);

  useExtensionSignalRefresh('todo.', refreshActive);

  async function handleToggleItem(list: TodoListSummary, item: TodoItemRow) {
    if (!primaryNamespace) return;
    const key = `${list.bot_id}:${item.id}`;
    if (mutatingKey) return;
    const nextStatus: TodoItemStatus = item.status === 'done' ? 'pending' : 'done';
    setMutatingKey(key);
    try {
      await callExtensionJson(primaryNamespace, 'update', {
        bot_id: list.bot_id,
        expected_revision: list.revision,
        updates: [{ id: item.id, status: nextStatus }],
      });
      await loadLive();
    } catch (err) {
      const msg = formatBridgeError(err);
      if (msg.toLowerCase().includes('conflict') || msg.includes('revision')) {
        toast.info('分身刚刚更新了清单，已同步最新进度');
        await loadLive();
      } else {
        toast.error(msg);
      }
    } finally {
      setMutatingKey(null);
    }
  }

  async function handleConfirmClear() {
    if (!primaryNamespace || !clearTarget || clearing) return;
    setClearing(true);
    try {
      await callExtensionJson(primaryNamespace, 'clear', {
        bot_id: clearTarget.bot_id,
        expected_revision: clearTarget.revision,
      });
      toast.success(`已归档清空「${resolveBotLabel(clearTarget.bot_id)}」的待办清单`);
      setClearTarget(null);
      refreshActive();
    } catch (err) {
      const msg = formatBridgeError(err);
      if (msg.toLowerCase().includes('conflict') || msg.includes('revision')) {
        toast.info('分身刚刚更新了清单，请确认最新状态后再清空');
        setClearTarget(null);
        await loadLive();
      } else {
        toast.error(msg);
      }
    } finally {
      setClearing(false);
    }
  }

  const blockedListsCount = useMemo(
    () =>
      lists.filter((entry) => computeCounts(entry.items ?? [], entry.progress).blocked > 0).length,
    [lists],
  );
  const pausedListsCount = useMemo(
    () => lists.filter((entry) => entry.state === 'paused').length,
    [lists],
  );

  const visibleLists = useMemo(() => {
    if (liveFilter === 'blocked') {
      return lists.filter((entry) => computeCounts(entry.items ?? [], entry.progress).blocked > 0);
    }
    if (liveFilter === 'paused') {
      return lists.filter((entry) => entry.state === 'paused');
    }
    return lists;
  }, [lists, liveFilter]);

  const showFilterChips =
    tab === 'live' && (lists.length > 1 || blockedListsCount > 0 || pausedListsCount > 0);

  const liveTotalCount = status
    ? status.counts.active + status.counts.paused + status.counts.completed
    : lists.length;
  const archivedTotalCount = status?.counts.archived ?? archives.length;

  const refreshing = tab === 'live' ? loadingLive : loadingHistory;

  return (
    <ExtensionPageShell
      extension={extension}
      toolbarLeft={
        <SegmentedTabs
          value={tab}
          onValueChange={setTab}
          options={[
            {
              value: 'live',
              label: '进行中',
              icon: <TodoIcon className="h-3.5 w-3.5" />,
              badge:
                liveTotalCount > 0 ? (
                  <span className="font-mono text-2xs text-muted tabular-nums">
                    {liveTotalCount}
                  </span>
                ) : undefined,
            },
            {
              value: 'history',
              label: '历史',
              icon: <HistoryClockIcon className="h-3.5 w-3.5" />,
              badge:
                archivedTotalCount > 0 ? (
                  <span className="font-mono text-2xs text-muted tabular-nums">
                    {archivedTotalCount}
                  </span>
                ) : undefined,
            },
          ]}
        />
      }
      onRefresh={refreshActive}
      refreshing={refreshing}
      overflowMenu={(close) => (
        <MenuItem
          icon={<ExportIcon className="h-3.5 w-3.5" />}
          onClick={() => {
            close();
            setExportOpen(true);
          }}
        >
          导出清单
        </MenuItem>
      )}
      configDialogDescription="条数上限、上下文注入预算与归档保留周期"
      onConfigSaved={refreshActive}
    >
      {tab === 'live' ? (
        <div className="space-y-4">
          {showFilterChips ? (
            <FilterChips
              value={liveFilter}
              onValueChange={setLiveFilter}
              options={[
                { value: 'all', label: '全部', count: lists.length },
                ...(blockedListsCount > 0
                  ? [{ value: 'blocked' as const, label: '有阻塞', count: blockedListsCount }]
                  : []),
                ...(pausedListsCount > 0
                  ? [{ value: 'paused' as const, label: '已暂停', count: pausedListsCount }]
                  : []),
              ]}
            />
          ) : null}

          {loadingLive && lists.length === 0 ? (
            <div className="space-y-3">
              <Skeleton className="h-40 w-full rounded-lg" />
            </div>
          ) : visibleLists.length === 0 ? (
            <div className="homie-row-luminous rounded-lg">
              <EmptyState
                icon={<TodoIcon className="h-7 w-7" />}
                label={
                  liveFilter === 'all'
                    ? '当前没有进行中的分身待办清单'
                    : '当前筛选下没有匹配的待办清单'
                }
                className="py-12"
              />
            </div>
          ) : (
            <div className="space-y-4">
              {visibleLists.map((entry) => {
                const items = entry.items ?? [];
                const counts = computeCounts(items, entry.progress);
                const stateBadge = listStateMeta(entry.state);
                const botLabel = resolveBotLabel(entry.bot_id);

                return (
                  <section
                    key={entry.bot_id}
                    className="homie-row-luminous overflow-hidden rounded-lg"
                  >
                    <header className="flex items-start justify-between gap-3 border-b border-hairline px-4 py-3">
                      <div className="min-w-0 flex-1">
                        <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
                          <BotLinkTitle
                            botId={entry.bot_id}
                            label={botLabel}
                            onOpenBot={openBotThread}
                          />
                          {entry.updated_at_ms ? (
                            <span className="text-2xs text-muted">
                              {formatRelativeTime(entry.updated_at_ms)}
                            </span>
                          ) : null}
                        </div>
                        {entry.goal ? (
                          <p className="mt-1 line-clamp-2 text-2xs leading-relaxed text-secondary">
                            {entry.goal}
                          </p>
                        ) : null}
                      </div>

                      <div className="flex shrink-0 items-center gap-2 pt-0.5">
                        <ProgressBar finished={counts.finished} total={counts.total} />
                        <span className="font-mono text-2xs text-muted tabular-nums">
                          {counts.finished}/{counts.total}
                        </span>
                        {counts.blocked > 0 ? (
                          <Badge tone="err">{counts.blocked} 阻塞</Badge>
                        ) : null}
                        <Badge tone={stateBadge.tone}>{stateBadge.label}</Badge>
                        <IconButton
                          label="归档并清空清单"
                          tooltipSide="left"
                          onClick={() => setClearTarget(entry)}
                          className="h-6 w-6"
                        >
                          <ArchiveIcon className="h-3.5 w-3.5" />
                        </IconButton>
                      </div>
                    </header>

                    {items.length === 0 ? (
                      <p className="px-4 py-3 text-xs text-muted">暂无条目</p>
                    ) : (
                      <div className="divide-y divide-hairline">
                        {items.map((item) => (
                          <TodoChecklistRow
                            key={item.id}
                            item={item}
                            interactive
                            busy={mutatingKey === `${entry.bot_id}:${item.id}`}
                            onToggle={(target) => void handleToggleItem(entry, target)}
                          />
                        ))}
                      </div>
                    )}
                  </section>
                );
              })}
            </div>
          )}
        </div>
      ) : (
        <div className="space-y-3">
          {loadingHistory && archives.length === 0 ? (
            <div className="space-y-2.5">
              <Skeleton className="h-16 w-full rounded-lg" />
              <Skeleton className="h-16 w-full rounded-lg" />
            </div>
          ) : archives.length === 0 ? (
            <div className="homie-row-luminous rounded-lg">
              <EmptyState
                icon={<HistoryClockIcon className="h-7 w-7" />}
                label="暂无已归档的待办历史"
                className="py-12"
              />
            </div>
          ) : (
            <>
              <div className="space-y-2.5">
                {archives.map((record) => (
                  <HistoryArchiveCard
                    key={record.archive_id}
                    record={record}
                    botLabel={resolveBotLabel(record.bot_id)}
                    onOpenBot={openBotThread}
                  />
                ))}
              </div>

              {historyCursor ? (
                <div className="flex justify-center pt-1">
                  <Button
                    variant="ghost"
                    size="sm"
                    disabled={loadingMoreHistory}
                    onClick={() => void loadMoreHistory()}
                  >
                    {loadingMoreHistory ? '加载中…' : '加载更多'}
                  </Button>
                </div>
              ) : null}
            </>
          )}
        </div>
      )}

      <ConfirmDialog
        open={clearTarget !== null}
        onOpenChange={(open) => {
          if (!open) setClearTarget(null);
        }}
        title="归档并清空清单"
        confirmLabel="确认清空"
        busyLabel="清空中…"
        tone="danger"
        busy={clearing}
        onConfirm={handleConfirmClear}
      >
        {clearTarget ? (
          <p className="text-xs leading-relaxed text-secondary">
            确定归档并清空{' '}
            <span className="font-medium text-primary">{resolveBotLabel(clearTarget.bot_id)}</span>{' '}
            的当前待办清单？现有条目将保留在「历史」归档中，该分身后续推理将不再收到此清单注入。
          </p>
        ) : null}
      </ConfirmDialog>

      <ExtensionExportDialog
        open={exportOpen}
        onOpenChange={setExportOpen}
        title="导出待办清单"
        reloadKey={`${primaryNamespace ?? 'none'}:${exportFormat}:${exportIncludeHistory}`}
        wrapText={exportFormat === 'markdown'}
        copyLabel={exportFormat === 'markdown' ? '复制 Markdown' : '复制 JSON'}
        copySuccessMessage={exportFormat === 'markdown' ? '已复制 Markdown' : '已复制 JSON'}
        controls={
          <div className="flex flex-wrap items-center justify-between gap-3">
            <SegmentedTabs
              value={exportFormat}
              onValueChange={setExportFormat}
              options={[
                { value: 'markdown', label: 'Markdown' },
                { value: 'json', label: 'JSON' },
              ]}
            />
            <div className="flex items-center gap-2 text-xs text-secondary">
              <span>包含历史归档</span>
              <Switch
                label="包含历史归档"
                checked={exportIncludeHistory}
                onCheckedChange={setExportIncludeHistory}
              />
            </div>
          </div>
        }
        load={async () => {
          if (!primaryNamespace) return null;
          const res = await callExtensionJson<TodoExportResponse>(primaryNamespace, 'export', {
            format: exportFormat,
            include_history: exportIncludeHistory,
          });
          const summary = res.truncated
            ? `进行中 ${res.live_count} 份 · 历史 ${res.history_count} 份（已截断）`
            : `进行中 ${res.live_count} 份 · 历史 ${res.history_count} 份`;
          return { content: res.content, description: summary };
        }}
      />
    </ExtensionPageShell>
  );
}
