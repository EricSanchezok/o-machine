import { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { cn } from '@/design/cn';
import { CheckCircleIcon, TodoIcon } from '@/design/icons';
import { Badge, EmptyState, SectionGroup } from '@/design/primitives';
import {
  ExtensionPageShell,
  MetricStrip,
} from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson, useExtensionSignalRefresh } from '@/features/extensions/rpc';
import type { ExtensionViewProps } from '@/features/extensions/views/registry';

interface TodoItemRow {
  id?: string;
  content?: string;
  status?: string;
}

interface BotTodoListRow {
  bot_id?: string;
  state?: string;
  goal?: string;
  items?: TodoItemRow[];
}

/**
 * First-party L1 view for O-Machine's `todo@1.0` contract:
 * renders active Bot task checklists cleanly via `todo.list` with managed schema configuration.
 */
export default function TodoExtensionView({ extension, services }: ExtensionViewProps) {
  const [lists, setLists] = useState<BotTodoListRow[]>([]);
  const [loading, setLoading] = useState(false);

  const primaryNamespace = services[0]?.namespace ?? null;

  const loadTodos = useCallback(async () => {
    if (!primaryNamespace) {
      setLists([]);
      return;
    }
    setLoading(true);
    try {
      const parsed = await callExtensionJson<{ lists?: BotTodoListRow[] }>(
        primaryNamespace,
        'list',
        { include_items: true, limit: 30 },
      );
      setLists(parsed.lists ?? []);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setLoading(false);
    }
  }, [primaryNamespace]);

  useEffect(() => {
    void loadTodos();
  }, [loadTodos]);

  useExtensionSignalRefresh('todo.', () => {
    void loadTodos();
  });

  const totalItems = lists.reduce((sum, entry) => sum + (entry.items?.length ?? 0), 0);
  const completedItems = lists.reduce(
    (sum, entry) => sum + (entry.items?.filter((item) => item.status === 'completed').length ?? 0),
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
            const doneCount = items.filter((i) => i.status === 'completed').length;
            return (
              <SectionGroup
                key={entry.bot_id ?? `list-${idx}`}
                title={entry.bot_id ?? 'Bot'}
                description={entry.goal || undefined}
                action={
                  <div className="flex items-center gap-1.5">
                    <Badge tone={entry.state === 'active' ? 'ok' : 'neutral'}>
                      {entry.state ?? 'active'}
                    </Badge>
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
                    const done = item.status === 'completed';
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
                          <span
                            className={cn(
                              'truncate',
                              done ? 'text-muted line-through' : 'text-primary',
                            )}
                          >
                            {item.content ?? '未命名事项'}
                          </span>
                        </div>
                        <Badge tone={done ? 'ok' : item.status === 'blocked' ? 'err' : 'neutral'}>
                          {item.status ?? 'pending'}
                        </Badge>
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
