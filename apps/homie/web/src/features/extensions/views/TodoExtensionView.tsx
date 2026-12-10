import { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { cn } from '@/design/cn';
import { CheckCircleIcon, ConfigIcon, RefreshIcon, TodoIcon } from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  EmptyState,
  IconButton,
  ScrollArea,
  SectionGroup,
} from '@/design/primitives';
import { ExtensionConfigForm } from '@/features/extensions/ExtensionConfigForm';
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
 * renders active Bot task checklists cleanly via `todo.list` with schema-driven configuration.
 */
export default function TodoExtensionView({ extension, services }: ExtensionViewProps) {
  const [lists, setLists] = useState<BotTodoListRow[]>([]);
  const [loading, setLoading] = useState(false);
  const [configOpen, setConfigOpen] = useState(false);

  const primaryNamespace = services[0]?.namespace ?? null;

  const loadTodos = useCallback(async () => {
    if (!primaryNamespace) {
      setLists([]);
      return;
    }
    setLoading(true);
    try {
      const res = await homieBridge.callExtensionControl({
        namespace: primaryNamespace,
        action: 'list',
        payloadJson: JSON.stringify({ include_items: true, limit: 30 }),
      });
      const parsed = JSON.parse(res.payloadJson) as { lists?: BotTodoListRow[] };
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

  return (
    <ScrollArea className="h-full" viewportClassName="px-6 py-5">
      <div className="mx-auto max-w-4xl space-y-5 pb-4">
        <div className="flex items-center justify-between gap-3">
          <p className="text-xs text-muted">实时查看各分身正在追踪的任务进度</p>
          <div className="flex items-center gap-1.5">
            {extension ? (
              <Button size="sm" variant="soft" onClick={() => setConfigOpen(true)}>
                <ConfigIcon className="h-3.5 w-3.5" />
                <span>参数配置</span>
              </Button>
            ) : null}
            <IconButton
              label="刷新清单"
              tooltipSide="bottom"
              disabled={loading}
              onClick={() => void loadTodos()}
            >
              <RefreshIcon className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
            </IconButton>
          </div>
        </div>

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

        <Dialog
          open={configOpen}
          onOpenChange={setConfigOpen}
          title="待办清单配置"
          description="条数上限、上下文注入预算与归档保留周期"
        >
          {extension ? (
            <ExtensionConfigForm extensionId={extension.id} onSaved={() => setConfigOpen(false)} />
          ) : null}
        </Dialog>
      </div>
    </ScrollArea>
  );
}
