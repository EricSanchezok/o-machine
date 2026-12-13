import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { CheckCircleIcon, TodoIcon } from '@/design/icons';
import { Badge, EmptyState, SectionGroup } from '@/design/primitives';
import {
  ExtensionPageShell,
  MetricStrip,
} from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson, useExtensionSignalRefresh } from '@/features/extensions/rpc';
import type { ExtensionViewProps } from '@/features/extensions/views/ExtensionViewHost';

interface TodoItemRow {
  id?: number;
  title?: string;
  status?: string;
  note?: string;
}

interface BotTodoListRow {
  bot_id?: string;
  state?: string;
  goal?: string;
  items?: TodoItemRow[];
}

function listStateMeta(state: string | undefined): {
  label: string;
  tone: 'ok' | 'warn' | 'neutral';
} {
  switch (state) {
    case 'active':
      return { label: '进行中', tone: 'ok' };
    case 'paused':
      return { label: '已暂停', tone: 'warn' };
    case 'completed':
      return { label: '已完成', tone: 'neutral' };
    default:
      return { label: state || '进行中', tone: 'neutral' };
  }
}

function itemStatusMeta(status: string | undefined): {
  label: string;
  tone: 'ok' | 'accent' | 'err' | 'neutral';
} {
  switch (status) {
    case 'done':
      return { label: '已完成', tone: 'ok' };
    case 'in_progress':
      return { label: '进行中', tone: 'accent' };
    case 'blocked':
      return { label: '阻塞', tone: 'err' };
    case 'skipped':
      return { label: '已跳过', tone: 'neutral' };
    case 'pending':
      return { label: '待开始', tone: 'neutral' };
    default:
      return { label: status || '待开始', tone: 'neutral' };
  }
}

/**
 * First-party L1 view for O-Machine's `todo@1.0` contract:
 * renders active Bot task checklists cleanly via `todo.list` with managed schema configuration.
 */
export default function TodoExtensionView({ extension, services }: ExtensionViewProps) {
  const bots = useHomieStore((s) => s.bots.bots);
  const [lists, setLists] = useState<BotTodoListRow[]>([]);
  const [loading, setLoading] = useState(false);

  const primaryNamespace = services[0]?.namespace ?? null;
  const reqIdRef = useRef(0);

  const botNameById = useMemo(() => {
    const map = new Map<string, string>();
    for (const bot of bots) {
      map.set(bot.id, bot.name || bot.id);
    }
    return map;
  }, [bots]);

  const loadTodos = useCallback(async () => {
    const reqId = ++reqIdRef.current;
    if (!primaryNamespace) {
      setLists([]);
      setLoading(false);
      return;
    }
    setLoading(true);
    try {
      const parsed = await callExtensionJson<{ lists?: BotTodoListRow[] }>(
        primaryNamespace,
        'list',
        { include_items: true, limit: 30 },
      );
      if (reqId !== reqIdRef.current) return;
      setLists(parsed.lists ?? []);
    } catch (err) {
      if (reqId === reqIdRef.current) {
        toast.error(formatBridgeError(err));
      }
    } finally {
      if (reqId === reqIdRef.current) {
        setLoading(false);
      }
    }
  }, [primaryNamespace]);

  useEffect(() => {
    void loadTodos();
    return () => {
      reqIdRef.current += 1;
    };
  }, [loadTodos]);

  useExtensionSignalRefresh('todo.', () => {
    void loadTodos();
  });

  const totalItems = lists.reduce((sum, entry) => sum + (entry.items?.length ?? 0), 0);
  const completedItems = lists.reduce(
    (sum, entry) => sum + (entry.items?.filter((item) => item.status === 'done').length ?? 0),
    0,
  );

  return (
    <ExtensionPageShell
      extension={extension}
      toolbarLeft={
        <MetricStrip
          className="py-1.5"
          items={[
            { value: lists.length, label: '份清单' },
            { value: `${completedItems}/${totalItems}`, label: '已完成' },
          ]}
        />
      }
      onRefresh={() => void loadTodos()}
      refreshing={loading}
      configDialogDescription="条数上限、上下文注入预算与归档保留周期"
    >
      {lists.length === 0 ? (
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<TodoIcon className="h-7 w-7" />}
            label="当前没有活跃中的分身待办清单"
            className="py-12"
          />
        </div>
      ) : (
        <div className="space-y-4">
          {lists.map((entry, idx) => {
            const items = entry.items ?? [];
            const doneCount = items.filter((i) => i.status === 'done').length;
            const stateBadge = listStateMeta(entry.state);
            const title = entry.bot_id ? (botNameById.get(entry.bot_id) ?? entry.bot_id) : '分身';
            return (
              <SectionGroup
                key={entry.bot_id ?? `list-${idx}`}
                title={title}
                description={entry.goal || undefined}
                action={
                  <div className="flex items-center gap-1.5">
                    <Badge tone={stateBadge.tone}>{stateBadge.label}</Badge>
                    <span className="font-mono text-2xs text-muted tabular-nums">
                      {doneCount}/{items.length}
                    </span>
                  </div>
                }
              >
                {items.length === 0 ? (
                  <p className="px-4 py-3 text-xs text-muted">暂无条目</p>
                ) : (
                  items.map((item, itemIdx) => {
                    const done = item.status === 'done';
                    const badge = itemStatusMeta(item.status);
                    return (
                      <div
                        key={item.id ?? `item-${itemIdx}`}
                        className="flex items-center justify-between gap-3 px-4 py-2.5 text-xs"
                      >
                        <div className="flex min-w-0 items-center gap-2.5">
                          <CheckCircleIcon
                            className={cn(
                              'h-4 w-4 shrink-0',
                              done ? 'text-ok' : 'text-muted opacity-50',
                            )}
                          />
                          <div className="min-w-0">
                            <p
                              className={cn(
                                'truncate',
                                done ? 'text-muted line-through' : 'text-primary',
                              )}
                            >
                              {item.title || '未命名事项'}
                            </p>
                            {item.note ? (
                              <p className="mt-0.5 truncate text-2xs text-muted">{item.note}</p>
                            ) : null}
                          </div>
                        </div>
                        <Badge tone={badge.tone}>{badge.label}</Badge>
                      </div>
                    );
                  })
                )}
              </SectionGroup>
            );
          })}
        </div>
      )}
    </ExtensionPageShell>
  );
}
