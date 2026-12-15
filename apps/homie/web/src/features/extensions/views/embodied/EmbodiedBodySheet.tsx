import { useCallback, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { ArrowRightIcon, CameraIcon, ConfigIcon } from '@/design/icons';
import { Button, Dialog, InlineConfirm, SegmentedTabs, Skeleton } from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  type BodyConfigDraft,
  buildBodyPatchPayload,
  EmbodiedBodyConfigTab,
  hydrateBodyConfigDraft,
} from '@/features/extensions/views/embodied/EmbodiedBodyConfigTab';
import {
  EmbodiedBodyLiveTab,
  type ZoomedSenseFrame,
} from '@/features/extensions/views/embodied/EmbodiedBodyLiveTab';
import {
  type BodySummary,
  type CerebellumSummary,
  type EmbodiedStatusReport,
  type RemoveResponse,
  resolveBodyDisplayName,
  TRANSPORT_LABELS,
} from '@/features/extensions/views/embodied/types';

export type BodySheetTab = 'live' | 'config';

export interface EmbodiedBodySheetProps {
  namespace: string | null;
  status: EmbodiedStatusReport | null;
  bodyId: string | null;
  initialTab: BodySheetTab;
  autoSenseRequest: { bodyId: string; nonce: number } | null;
  onConsumeAutoSense: () => void;
  cerebellums: CerebellumSummary[];
  refreshTick: number;
  onClose: () => void;
  onOpenTraceForBody: (bodyId: string) => void;
  onMutated: () => void;
}

/**
 * Right-side slide-over inspector & editor for a single Body (`现场` | `配置`).
 * Trace intentionally lives strictly on the top-level `决策流` tab to avoid duplicate surfaces.
 */
export function EmbodiedBodySheet({
  namespace,
  status,
  bodyId,
  initialTab,
  autoSenseRequest,
  onConsumeAutoSense,
  cerebellums,
  refreshTick,
  onClose,
  onOpenTraceForBody,
  onMutated,
}: EmbodiedBodySheetProps) {
  const [tab, setTab] = useState<BodySheetTab>(initialTab);
  const [body, setBody] = useState<BodySummary | null>(null);
  const [draft, setDraft] = useState<BodyConfigDraft | null>(null);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [zoomedFrame, setZoomedFrame] = useState<ZoomedSenseFrame | null>(null);

  const reqIdRef = useRef(0);
  const dirtyRef = useRef(false);
  const hydratedBodyRef = useRef<string | null>(null);

  useEffect(() => {
    if (bodyId) setTab(initialTab);
  }, [initialTab, bodyId]);

  const loadBody = useCallback(
    async (targetId: string, silent = false) => {
      const reqId = ++reqIdRef.current;
      if (!namespace) return;
      if (!silent) setLoading(true);
      try {
        const res = await callExtensionJson<BodySummary>(namespace, 'body.get', {
          body_id: targetId,
        });
        if (reqId !== reqIdRef.current) return;
        setBody(res);
        if (hydratedBodyRef.current !== targetId || !dirtyRef.current) {
          hydratedBodyRef.current = targetId;
          dirtyRef.current = false;
          setDraft(hydrateBodyConfigDraft(res));
        }
      } catch (err) {
        if (reqId === reqIdRef.current && !silent) {
          toast.error(formatBridgeError(err));
        }
      } finally {
        if (reqId === reqIdRef.current) {
          setLoading(false);
        }
      }
    },
    [namespace],
  );

  useEffect(() => {
    if (!bodyId) {
      setBody(null);
      setDraft(null);
      setZoomedFrame(null);
      hydratedBodyRef.current = null;
      dirtyRef.current = false;
      return;
    }
    const isSameBody = hydratedBodyRef.current === bodyId;
    void refreshTick;
    void loadBody(bodyId, isSameBody);
    return () => {
      reqIdRef.current += 1;
    };
  }, [bodyId, loadBody, refreshTick]);

  function handleDraftChange(updater: (prev: BodyConfigDraft) => BodyConfigDraft) {
    dirtyRef.current = true;
    setDraft((prev) => (prev ? updater(prev) : prev));
  }

  async function handleSaveConfig() {
    if (!namespace || !body || !draft) return;
    if (draft.transportKind === 'stdio' && !draft.stdioCommand.trim()) {
      toast.error('请填写本地子进程可执行命令');
      return;
    }
    if (draft.transportKind === 'forward_ws' && !draft.forwardWsUrl.trim()) {
      toast.error('请填写正向 WebSocket 地址');
      return;
    }

    const payload = buildBodyPatchPayload(body, draft);
    if (Object.keys(payload).length <= 1) {
      dirtyRef.current = false;
      toast.success('配置无变更');
      return;
    }

    setSaving(true);
    try {
      const updated = await callExtensionJson<BodySummary>(namespace, 'body.patch', payload);
      setBody(updated);
      dirtyRef.current = false;
      setDraft(hydrateBodyConfigDraft(updated));
      toast.success('身体配置已保存');
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSaving(false);
    }
  }

  async function handleDeleteBody() {
    if (!namespace || !body) return;
    setDeleting(true);
    try {
      await callExtensionJson<RemoveResponse>(namespace, 'body.remove', {
        body_id: body.spec.id,
      });
      toast.success(`已删除 ${resolveBodyDisplayName(body)}`);
      onClose();
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setDeleting(false);
    }
  }

  const title = body ? resolveBodyDisplayName(body) : (bodyId ?? '');
  const description = body
    ? `${body.spec.id} · ${TRANSPORT_LABELS[body.spec.transport.kind]}`
    : undefined;

  return (
    <>
      <Dialog
        open={bodyId !== null}
        onOpenChange={(open) => {
          if (!open) {
            setZoomedFrame(null);
            onClose();
          }
        }}
        variant="sheet"
        title={title}
        description={description}
        headerExtra={
          body && namespace ? (
            <SegmentedTabs
              value={tab}
              onValueChange={setTab}
              options={[
                { value: 'live', label: '现场', icon: <CameraIcon className="h-3.5 w-3.5" /> },
                { value: 'config', label: '配置', icon: <ConfigIcon className="h-3.5 w-3.5" /> },
              ]}
            />
          ) : undefined
        }
        footer={
          body ? (
            tab === 'live' ? (
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  const targetId = body.spec.id;
                  onClose();
                  onOpenTraceForBody(targetId);
                }}
              >
                <span>在决策流中查看</span>
                <ArrowRightIcon className="h-3.5 w-3.5" />
              </Button>
            ) : (
              <div className="flex w-full items-center justify-between gap-2">
                <InlineConfirm
                  resetKey={body.spec.id}
                  confirmLabel="确认删除"
                  busy={deleting}
                  onConfirm={handleDeleteBody}
                  trigger={(arm) => (
                    <Button size="sm" variant="danger" disabled={deleting} onClick={arm}>
                      删除身体
                    </Button>
                  )}
                />
                <Button
                  size="sm"
                  variant="primary"
                  disabled={saving || !draft}
                  onClick={() => void handleSaveConfig()}
                >
                  {saving ? '保存中…' : '保存更改'}
                </Button>
              </div>
            )
          ) : undefined
        }
      >
        {loading && !body ? (
          <div className="space-y-3">
            <Skeleton className="h-8 w-40 rounded-pill" />
            <Skeleton className="h-32 w-full rounded-md" />
            <Skeleton className="h-40 w-full rounded-md" />
          </div>
        ) : body && namespace ? (
          tab === 'live' ? (
            <EmbodiedBodyLiveTab
              key={body.spec.id}
              namespace={namespace}
              body={body}
              cerebellums={cerebellums}
              autoSenseNonce={
                autoSenseRequest && autoSenseRequest.bodyId === body.spec.id
                  ? autoSenseRequest.nonce
                  : null
              }
              onConsumeAutoSense={onConsumeAutoSense}
              onZoomFrame={setZoomedFrame}
              onCloseSheet={onClose}
              onMutated={onMutated}
            />
          ) : draft ? (
            <EmbodiedBodyConfigTab
              namespace={namespace}
              status={status}
              body={body}
              cerebellums={cerebellums}
              draft={draft}
              onChangeDraft={handleDraftChange}
              onMutated={onMutated}
            />
          ) : null
        ) : null}
      </Dialog>

      {/* Sibling elevated lightbox so Base UI renders an independent z-60 scrim above the open Sheet */}
      <Dialog
        open={zoomedFrame !== null}
        onOpenChange={(open) => {
          if (!open) setZoomedFrame(null);
        }}
        layer="elevated"
        title={zoomedFrame?.frame.stream_id ?? '实时画面'}
        description={
          zoomedFrame?.frame.width && zoomedFrame.frame.height
            ? `${zoomedFrame.frame.width}×${zoomedFrame.frame.height} · ${zoomedFrame.frame.mime}`
            : zoomedFrame?.frame.mime
        }
        className="w-[min(780px,calc(100%-32px))]"
      >
        {zoomedFrame ? (
          <img
            src={zoomedFrame.url}
            alt={zoomedFrame.frame.stream_id}
            className="max-h-[70vh] w-full rounded-sm object-contain"
          />
        ) : null}
      </Dialog>
    </>
  );
}
