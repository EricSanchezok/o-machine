import { useEffect, useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { selectBots, useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { formatDateTime } from '@/design/format';
import { ArrowRightIcon, EntityTagIcon, HistoryClockIcon, TrashIcon } from '@/design/icons';
import { Badge, Button, Dialog, Disclosure, InlineConfirm, Skeleton } from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  EDGE_KIND_META,
  formatEntityKind,
  formatMemoryActor,
  MEMORY_KIND_META,
  type MemoryForgetResponse,
  type MemoryInspectResponse,
} from '@/features/extensions/views/memory/types';

export interface MemoryInspectSheetProps {
  namespace: string | null;
  memoryId: string | null;
  onClose: () => void;
  onSelectMemory: (memoryId: string) => void;
  onSearchEntity: (entityName: string) => void;
  onForgotten: () => void;
}

/**
 * Right-side slide-over inspection sheet backed by `memory.inspect`.
 * Surfaces full bi-temporal history, linked entities, navigable associative edges, L2 episode
 * evidence, and soft-invalidation (`memory.forget`) without cluttering the primary browse list.
 */
export function MemoryInspectSheet({
  namespace,
  memoryId,
  onClose,
  onSelectMemory,
  onSearchEntity,
  onForgotten,
}: MemoryInspectSheetProps) {
  const bots = useHomieStore(selectBots);
  const botNames = useMemo(() => new Map(bots.map((b) => [b.id, b.name || '分身'])), [bots]);
  const [inspection, setInspection] = useState<MemoryInspectResponse | null>(null);
  const detail = inspection?.detail.memory.id === memoryId ? inspection.detail : null;
  const [loading, setLoading] = useState(false);
  const [forgetting, setForgetting] = useState(false);
  const [historyStack, setHistoryStack] = useState<string[]>([]);

  useEffect(() => {
    if (!memoryId || !namespace) {
      setInspection(null);
      setHistoryStack([]);
      return;
    }
    let cancelled = false;
    setInspection(null);
    setLoading(true);
    void callExtensionJson<MemoryInspectResponse>(namespace, 'inspect', { memory_id: memoryId })
      .then((res) => {
        if (!cancelled) setInspection(res);
      })
      .catch((err) => {
        if (!cancelled) {
          toast.error(formatBridgeError(err));
          setInspection(null);
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [memoryId, namespace]);

  function handleJump(targetId: string) {
    if (!memoryId || targetId === memoryId) return;
    setHistoryStack((prev) => [...prev.slice(-8), memoryId]);
    onSelectMemory(targetId);
  }

  function handleBack() {
    const prevId = historyStack[historyStack.length - 1];
    if (!prevId) return;
    setHistoryStack((prev) => prev.slice(0, -1));
    onSelectMemory(prevId);
  }

  async function handleForget() {
    if (!namespace || !detail || forgetting) return;
    setForgetting(true);
    try {
      await callExtensionJson<MemoryForgetResponse>(namespace, 'forget', {
        memory_id: detail.memory.id,
        reason: 'operator_forget_from_homie',
      });
      toast.success('已遗忘该记忆');
      onForgotten();
      onClose();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setForgetting(false);
    }
  }

  const mem = detail?.memory ?? null;
  const kindMeta = mem ? MEMORY_KIND_META[mem.kind] : null;
  const isActive = mem ? !mem.valid_to_ms : false;

  return (
    <Dialog
      open={memoryId !== null}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      variant="sheet"
      title={kindMeta ? `${kindMeta.label}记忆` : '记忆详情'}
      description={mem ? formatDateTime(mem.ingested_at_ms) : undefined}
      footer={
        mem && isActive ? (
          <div className="flex w-full items-center justify-between gap-2">
            {historyStack.length > 0 ? (
              <Button size="sm" variant="ghost" onClick={handleBack}>
                返回上一条
              </Button>
            ) : (
              <span />
            )}
            <InlineConfirm
              resetKey={memoryId}
              confirmLabel="确认遗忘"
              busy={forgetting}
              onConfirm={handleForget}
              trigger={(arm) => (
                <Button size="sm" variant="ghost" onClick={arm}>
                  <TrashIcon className="h-3.5 w-3.5 text-err" />
                  <span className="text-err">遗忘</span>
                </Button>
              )}
            />
          </div>
        ) : historyStack.length > 0 ? (
          <Button size="sm" variant="ghost" onClick={handleBack}>
            返回上一条
          </Button>
        ) : undefined
      }
    >
      {loading ? (
        <div className="space-y-3">
          <Skeleton className="h-24 rounded-md" />
          <Skeleton className="h-14 rounded-md" />
          <Skeleton className="h-28 rounded-md" />
        </div>
      ) : !detail || !mem ? (
        <p className="py-10 text-center text-xs text-muted">未找到该记忆记录</p>
      ) : (
        <div className="space-y-5">
          {/* Statement */}
          <div className="homie-row-luminous space-y-3 rounded-lg p-4">
            <div className="flex flex-wrap items-center gap-1.5">
              {kindMeta ? (
                <Badge tone="neutral">
                  <span
                    className={cn('mr-1 inline-block h-1.5 w-1.5 rounded-pill', kindMeta.dotClass)}
                  />
                  {kindMeta.label}
                </Badge>
              ) : null}
              <Badge tone={isActive ? 'ok' : 'neutral'}>
                {isActive ? '生效中' : mem.superseded_by ? '已更新' : '已遗忘'}
              </Badge>
              <Badge tone="neutral">{mem.origin === 'explicit' ? '手动记录' : '自动提炼'}</Badge>
            </div>

            <p
              className={cn(
                'text-sm leading-relaxed whitespace-pre-wrap text-primary',
                !isActive && 'text-secondary line-through decoration-muted/50',
              )}
            >
              {mem.content}
            </p>

            {mem.tags.length > 0 ? (
              <div className="flex flex-wrap gap-1.5 pt-0.5">
                {mem.tags.map((tag) => (
                  <span
                    key={tag}
                    className="rounded-pill bg-wash px-2 py-0.5 font-mono text-2xs text-secondary"
                  >
                    #{tag}
                  </span>
                ))}
              </div>
            ) : null}
          </div>

          {/* Bi-temporal supersession jump */}
          {mem.superseded_by ? (
            <button
              type="button"
              onClick={() => handleJump(mem.superseded_by as string)}
              className="flex w-full cursor-pointer items-center justify-between gap-2 rounded-md bg-warn-wash px-3.5 py-2.5 text-left text-xs text-warn transition-opacity outline-none hover:opacity-90"
            >
              <span className="flex items-center gap-2">
                <HistoryClockIcon className="h-3.5 w-3.5 shrink-0" />
                <span>此记忆已被更新版本替代</span>
              </span>
              <span className="inline-flex shrink-0 items-center gap-1 font-mono text-2xs">
                <span>查看新版</span>
                <ArrowRightIcon className="h-3 w-3" />
              </span>
            </button>
          ) : null}

          {/* Compact Bi-temporal & Provenance Facts */}
          <div className="grid grid-cols-2 gap-2 text-2xs">
            <div className="rounded-md bg-wash px-3 py-2">
              <p className="text-muted">写入时间</p>
              <p className="mt-0.5 font-mono text-primary tabular-nums">
                {formatDateTime(mem.ingested_at_ms)}
              </p>
            </div>
            <div className="rounded-md bg-wash px-3 py-2">
              <p className="text-muted">置信度 · 召回</p>
              <p className="mt-0.5 font-mono text-primary tabular-nums">
                {Math.round(mem.confidence * 100)}% · {mem.access_count} 次
              </p>
            </div>
            <div className="rounded-md bg-wash px-3 py-2">
              <p className="text-muted">生效起始</p>
              <p className="mt-0.5 font-mono text-primary tabular-nums">
                {formatDateTime(mem.valid_from_ms ?? mem.ingested_at_ms)}
              </p>
            </div>
            <div className="rounded-md bg-wash px-3 py-2">
              <p className="text-muted">{mem.valid_to_ms ? '失效时间' : '来源角色'}</p>
              <p className="mt-0.5 truncate font-mono text-primary">
                {mem.valid_to_ms
                  ? formatDateTime(mem.valid_to_ms)
                  : formatMemoryActor(mem.source_actor, botNames)}
              </p>
            </div>
          </div>

          {/* Linked Entities */}
          {detail.entities.length > 0 ? (
            <div className="space-y-2">
              <h3 className="text-2xs font-semibold text-secondary">关联实体</h3>
              <div className="flex flex-wrap gap-1.5">
                {detail.entities.map((ent) => (
                  <button
                    key={ent.id}
                    type="button"
                    onClick={() => {
                      onSearchEntity(ent.canonical_name);
                      onClose();
                    }}
                    className="inline-flex cursor-pointer items-center gap-1.5 rounded-pill bg-wash px-2.5 py-1 text-xs text-primary transition-colors outline-none hover:bg-wash-hover"
                  >
                    <EntityTagIcon className="h-3 w-3 text-muted" />
                    <span>{ent.canonical_name}</span>
                    <span className="text-2xs text-muted">{formatEntityKind(ent.kind)}</span>
                  </button>
                ))}
              </div>
            </div>
          ) : null}

          {/* Associative Edges */}
          {detail.edges.length > 0 ? (
            <div className="space-y-2">
              <h3 className="text-2xs font-semibold text-secondary">
                关联记忆（{detail.edges.length}）
              </h3>
              <div className="homie-row-luminous divide-y divide-hairline overflow-hidden rounded-md">
                {detail.edges.slice(0, 12).map((edge, index) => {
                  const isOutgoing = edge.src_id === mem.id;
                  const peerId = isOutgoing ? edge.dst_id : edge.src_id;
                  const meta = EDGE_KIND_META[edge.edge_kind];
                  return (
                    <button
                      key={`${edge.src_id}-${edge.dst_id}-${edge.edge_kind}`}
                      type="button"
                      onClick={() => handleJump(peerId)}
                      className="flex w-full cursor-pointer items-center justify-between gap-2 px-3 py-2 text-left text-xs transition-colors outline-none hover:bg-wash"
                    >
                      <span className="flex min-w-0 items-center gap-2">
                        <Badge tone="neutral">{meta.label}</Badge>
                        <span className="line-clamp-2 break-words text-primary">
                          {inspection?.peer_previews?.[peerId] || `关联记忆 ${index + 1}`}
                        </span>
                      </span>
                      <span className="inline-flex shrink-0 items-center gap-1 font-mono text-2xs text-muted tabular-nums">
                        <span>{isOutgoing ? '→' : '←'}</span>
                        <span>{Math.round(edge.weight * 100)}%</span>
                      </span>
                    </button>
                  );
                })}
              </div>
            </div>
          ) : null}

          {/* L2 Tape Episode Evidence */}
          {detail.evidence.length > 0 ? (
            <div className="space-y-2">
              <h3 className="text-2xs font-semibold text-secondary">来源对话</h3>
              <div className="space-y-2">
                {detail.evidence.map((ep) => (
                  <div key={ep.id} className="rounded-md bg-wash px-3.5 py-2.5 text-xs">
                    <p className="leading-relaxed text-primary">{ep.summary}</p>
                    <div className="mt-1.5 flex flex-wrap items-center justify-between gap-2 font-mono text-2xs text-muted">
                      <span>
                        {formatDateTime(ep.started_at_ms)} ~ {formatDateTime(ep.ended_at_ms)}
                      </span>
                    </div>
                  </div>
                ))}
              </div>
            </div>
          ) : null}
          <Disclosure title="技术详情" key={mem.id}>
            <div className="space-y-1 break-all rounded-md bg-wash px-3 py-2 font-mono text-2xs text-muted">
              <p>
                {mem.bank} · {mem.id}
              </p>
              <p>{mem.source_actor}</p>
              <p>{mem.has_embedding ? '向量已就绪' : '尚未向量化'}</p>
              {detail.evidence.length ? (
                detail.evidence.map((ep) => (
                  <p key={ep.id}>
                    {ep.stream_key}:{ep.start_event_id}–{ep.end_event_id}
                  </p>
                ))
              ) : mem.stream_key && mem.start_event_id != null ? (
                <p>
                  {mem.stream_key}:{mem.start_event_id}
                  {mem.end_event_id != null && mem.end_event_id !== mem.start_event_id
                    ? `–${mem.end_event_id}`
                    : ''}
                </p>
              ) : null}
            </div>
          </Disclosure>
        </div>
      )}
    </Dialog>
  );
}
