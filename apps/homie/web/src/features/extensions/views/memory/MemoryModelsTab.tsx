import { useCallback, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { cn } from '@/design/cn';
import { formatBytes, formatRelativeTime } from '@/design/format';
import { CaretDownIcon, CaretRightIcon, DreamIcon, ProfileDocIcon } from '@/design/icons';
import { Markdown } from '@/design/Markdown';
import { Badge, Button, EmptyState, Skeleton } from '@/design/primitives';
import { MetricStrip } from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  formatMentalModelTitle,
  type MemoryModelsResponse,
  type MentalModelRecord,
} from '@/features/extensions/views/memory/types';

const UTF8_ENCODER = new TextEncoder();

export interface MemoryModelsTabProps {
  namespace: string | null;
  refreshTick: number;
  dreaming: boolean;
  onTriggerDream: (forceCompile?: boolean) => void;
  onInspectMemory: (memoryId: string) => void;
}

function ModelCard({
  model,
  onInspectMemory,
}: {
  model: MentalModelRecord;
  onInspectMemory: (id: string) => void;
}) {
  const [sourcesOpen, setSourcesOpen] = useState(false);
  const byteLen = UTF8_ENCODER.encode(model.compiled_md).length;

  return (
    <article className="homie-row-luminous overflow-hidden rounded-lg">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-hairline px-4 py-3">
        <div className="flex min-w-0 items-center gap-2">
          <h3 className="truncate text-sm font-semibold text-primary">
            {formatMentalModelTitle(model.slug)}
          </h3>
          <span className="rounded-pill bg-wash px-2 py-0.5 font-mono text-2xs text-muted">
            {model.bank_pattern}
          </span>
          {model.dirty ? <Badge tone="warn">待整理</Badge> : null}
        </div>
        <div className="flex shrink-0 items-center gap-2 font-mono text-2xs text-muted tabular-nums">
          <span>{formatBytes(byteLen)}</span>
          {model.updated_at_ms > 0 ? (
            <span>· {formatRelativeTime(model.updated_at_ms)}</span>
          ) : null}
        </div>
      </div>

      <div className="px-4 py-3.5">
        {model.compiled_md.trim().length > 0 ? (
          <Markdown>{model.compiled_md}</Markdown>
        ) : (
          <p className="py-4 text-center text-xs text-muted">
            暂无内容，对话积累或点击「整理」后生成
          </p>
        )}
      </div>

      {model.source_ids.length > 0 ? (
        <div className="border-t border-hairline px-4 py-2">
          <button
            type="button"
            onClick={() => setSourcesOpen((v) => !v)}
            className="inline-flex cursor-pointer items-center gap-1.5 text-2xs font-medium text-muted transition-colors outline-none hover:text-primary"
          >
            {sourcesOpen ? (
              <CaretDownIcon className="h-3 w-3" />
            ) : (
              <CaretRightIcon className="h-3 w-3" />
            )}
            <span>支撑记忆（{model.source_ids.length}）</span>
          </button>

          {sourcesOpen ? (
            <div className="mt-2 flex flex-wrap gap-1.5 pb-1">
              {model.source_ids.map((id) => (
                <button
                  key={id}
                  type="button"
                  onClick={() => onInspectMemory(id)}
                  className="cursor-pointer rounded-pill bg-wash px-2 py-0.5 font-mono text-2xs text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
                >
                  {id}
                </button>
              ))}
            </div>
          ) : null}
        </div>
      ) : null}
    </article>
  );
}

/**
 * L0 Standing Mental Models (`memory.models`) tab: renders compiled Markdown profiles
 * (`self_private` / `self_prefs`), StaticSlot byte utilization, dirty indicator, and one-click
 * Cold Path Dreamer consolidation (`memory.dream`).
 */
export function MemoryModelsTab({
  namespace,
  refreshTick,
  dreaming,
  onTriggerDream,
  onInspectMemory,
}: MemoryModelsTabProps) {
  const [data, setData] = useState<MemoryModelsResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const reqIdRef = useRef(0);

  const loadModels = useCallback(async () => {
    const reqId = ++reqIdRef.current;
    if (!namespace) {
      setData(null);
      setLoading(false);
      return;
    }
    setLoading(true);
    try {
      const res = await callExtensionJson<MemoryModelsResponse>(namespace, 'models');
      if (reqId !== reqIdRef.current) return;
      setData(res);
    } catch (err) {
      if (reqId === reqIdRef.current) {
        toast.error(formatBridgeError(err));
      }
    } finally {
      if (reqId === reqIdRef.current) {
        setLoading(false);
      }
    }
  }, [namespace]);

  useEffect(() => {
    void refreshTick;
    void loadModels();
    return () => {
      reqIdRef.current += 1;
    };
  }, [loadModels, refreshTick]);

  const models = data?.models ?? [];
  const dirtyCount = models.filter((m) => m.dirty).length;
  const pct =
    data && data.max_slot_bytes > 0
      ? Math.min(100, Math.round((data.total_slot_bytes / data.max_slot_bytes) * 100))
      : 0;

  return (
    <div className="space-y-4">
      {data ? (
        <MetricStrip
          items={[
            { value: models.length, label: '份画像' },
            {
              value: `${formatBytes(data.total_slot_bytes)} / ${formatBytes(data.max_slot_bytes)}`,
              label: '常驻上下文',
            },
          ]}
          right={
            <div className="flex items-center gap-3">
              <div className="h-1.5 w-20 overflow-hidden rounded-pill bg-wash">
                <div
                  className={cn(
                    'h-full rounded-pill transition-all',
                    pct >= 90 ? 'bg-warn' : 'bg-accent',
                  )}
                  style={{ width: `${pct}%` }}
                />
              </div>
              {dirtyCount > 0 ? (
                <Button
                  size="sm"
                  variant="soft"
                  disabled={dreaming}
                  onClick={() => onTriggerDream(false)}
                >
                  <DreamIcon className="h-3.5 w-3.5" />
                  <span>{dreaming ? '整理中…' : `更新 ${dirtyCount} 份画像`}</span>
                </Button>
              ) : null}
            </div>
          }
        />
      ) : null}

      {loading && !data ? (
        <div className="space-y-3">
          <Skeleton className="h-44 rounded-lg" />
          <Skeleton className="h-36 rounded-lg" />
        </div>
      ) : models.length === 0 ? (
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<ProfileDocIcon className="h-7 w-7" />}
            label="暂无常驻心智画像"
            action={
              <Button
                size="sm"
                variant="soft"
                disabled={dreaming}
                onClick={() => onTriggerDream(true)}
              >
                <DreamIcon className="h-3.5 w-3.5" />
                <span>{dreaming ? '整理中…' : '立即生成画像'}</span>
              </Button>
            }
            className="py-14"
          />
        </div>
      ) : (
        <div className="space-y-4">
          {models.map((model) => (
            <ModelCard key={model.slug} model={model} onInspectMemory={onInspectMemory} />
          ))}
        </div>
      )}
    </div>
  );
}
