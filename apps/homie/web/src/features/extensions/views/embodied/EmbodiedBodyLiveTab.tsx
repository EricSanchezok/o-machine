import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { formatRelativeTime } from '@/design/format';
import {
  ArrowRightIcon,
  BotsIcon,
  CameraIcon,
  CaretDownIcon,
  CaretRightIcon,
  ExpandDetailIcon,
  LockOpenIcon,
  WarningIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  EmptyState,
  InlineConfirm,
  SectionGroup,
  Skeleton,
  Switch,
} from '@/design/primitives';
import { useBotWorkspaceStore } from '@/features/bots/botWorkspaceStore';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  type BodySenseRpcResponse,
  type BodySummary,
  type CerebellumSummary,
  canUnlockBody,
  type EmbodiedSenseFrame,
  formatDurationMs,
  resolveBodyDisplayName,
  resolveBodyVisualStatus,
  resolveCerebellumDisplayName,
} from '@/features/extensions/views/embodied/types';

export interface ZoomedSenseFrame {
  frame: EmbodiedSenseFrame;
  url: string;
}

export interface EmbodiedBodyLiveTabProps {
  namespace: string;
  body: BodySummary;
  cerebellums: CerebellumSummary[];
  autoSenseNonce: number | null;
  onConsumeAutoSense: () => void;
  onZoomFrame: (frame: ZoomedSenseFrame) => void;
  onCloseSheet: () => void;
  onMutated: () => void;
}

interface ResolvedFrame {
  frame: EmbodiedSenseFrame;
  url: string | null;
  error: boolean;
}

function hasNonEmptyObject(val: unknown): boolean {
  return Boolean(
    val && typeof val === 'object' && !Array.isArray(val) && Object.keys(val).length > 0,
  );
}

export function EmbodiedBodyLiveTab({
  namespace,
  body,
  cerebellums,
  autoSenseNonce,
  onConsumeAutoSense,
  onZoomFrame,
  onCloseSheet,
  onMutated,
}: EmbodiedBodyLiveTabProps) {
  const bots = useHomieStore((s) => s.bots.bots);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const selectBot = useBotWorkspaceStore((s) => s.selectBot);

  const cerebellumNames = useMemo(
    () => new Map(cerebellums.map((c) => [c.spec.id, resolveCerebellumDisplayName(c)])),
    [cerebellums],
  );

  const mediaStreams = body.handshake?.media_streams ?? [];
  const hasMediaStreams = mediaStreams.length > 0;

  const [includeMedia, setIncludeMedia] = useState(hasMediaStreams);
  const [sensing, setSensing] = useState(false);
  const [senseData, setSenseData] = useState<BodySenseRpcResponse | null>(null);
  const [resolvedFrames, setResolvedFrames] = useState<ResolvedFrame[]>([]);
  const [presigning, setPresigning] = useState(false);
  const [paramsOpen, setParamsOpen] = useState(false);
  const [telemetryOpen, setTelemetryOpen] = useState(false);
  const [unlocking, setUnlocking] = useState(false);

  const session = useHomieStore((s) => s.machine.session);
  const senseReqRef = useRef(0);
  const lastAutoNonceRef = useRef(0);
  const senseSectionRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    void session;
    senseReqRef.current++;
    setSensing(false);
    setPresigning(false);
    setResolvedFrames([]);
    setSenseData(null);
  }, [session]);

  // Sync default media toggle when handshake arrives
  useEffect(() => {
    setIncludeMedia(hasMediaStreams);
  }, [hasMediaStreams]);

  const runSense = useCallback(
    async (captureMedia: boolean) => {
      if (!body.online || !session) return;
      const reqId = ++senseReqRef.current;
      setSensing(true);
      try {
        const res = await callExtensionJson<BodySenseRpcResponse>(namespace, 'body.sense', {
          body_id: body.spec.id,
          include_media: captureMedia && hasMediaStreams,
        });
        if (reqId !== senseReqRef.current) return;
        setSenseData(res);

        const frames = res.frames ?? [];
        if (frames.length === 0) {
          setResolvedFrames([]);
          return;
        }
        setPresigning(true);
        const hydrated = await Promise.all(
          frames.map(async (frame): Promise<ResolvedFrame> => {
            try {
              const signed = await homieBridge.presignBlob({
                session,
                blobId: frame.blob_id,
                forceRefresh: false,
              });
              return { frame, url: signed.presignedUrl, error: false };
            } catch {
              return { frame, url: null, error: true };
            }
          }),
        );
        if (reqId !== senseReqRef.current) return;
        setResolvedFrames(hydrated);
        window.requestAnimationFrame(() => {
          senseSectionRef.current?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
        });
      } catch (err) {
        if (reqId === senseReqRef.current) {
          toast.error(formatBridgeError(err));
        }
      } finally {
        if (reqId === senseReqRef.current) {
          setSensing(false);
          setPresigning(false);
        }
      }
    },
    [body.online, body.spec.id, hasMediaStreams, namespace, session],
  );

  useEffect(() => {
    if (
      autoSenseNonce !== null &&
      autoSenseNonce > 0 &&
      autoSenseNonce !== lastAutoNonceRef.current &&
      body.online
    ) {
      lastAutoNonceRef.current = autoSenseNonce;
      onConsumeAutoSense();
      void runSense(hasMediaStreams);
    }
  }, [autoSenseNonce, body.online, hasMediaStreams, onConsumeAutoSense, runSense]);

  async function handleUnlockBody() {
    setUnlocking(true);
    try {
      await callExtensionJson(namespace, 'body.unlock', {
        body_id: body.spec.id,
        reason: 'Homie 操作员解锁',
      });
      toast.success(`已解锁 ${resolveBodyDisplayName(body)}`);
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setUnlocking(false);
    }
  }

  const visual = resolveBodyVisualStatus(body);
  const boundBotId = body.session.bound_bot_id ?? null;
  const boundBotName = useMemo(() => {
    if (!boundBotId) return null;
    return bots.find((b) => b.id === boundBotId)?.name || boundBotId;
  }, [bots, boundBotId]);

  const directive = body.session.directive ?? null;
  const directiveRules = directive?.rules ?? [];
  const hasDirectiveParams = hasNonEmptyObject(directive?.params);

  const hasDeepTelemetry =
    senseData !== null &&
    (hasNonEmptyObject(senseData.state) ||
      (senseData.tensors?.length ?? 0) > 0 ||
      (senseData.cues?.length ?? 0) > 0);

  function handleJumpToBot() {
    if (!boundBotId) return;
    selectBot(boundBotId);
    onCloseSheet();
    setActiveTab('bots');
  }

  const unlockable = canUnlockBody(body);

  return (
    <div className="space-y-4">
      {/* Safety lock / Emergency hold / Human-pause recovery notice */}
      {unlockable ? (
        <div
          className={cn(
            'flex items-start justify-between gap-3 rounded-md px-3.5 py-2.5 text-xs',
            body.session.state === 'emergency_hold'
              ? 'bg-err-wash text-err'
              : 'bg-warn-wash text-warn',
          )}
        >
          <div className="flex min-w-0 items-start gap-2">
            <WarningIcon className="mt-0.5 h-4 w-4 shrink-0" />
            <div className="min-w-0">
              <p className="font-medium">{visual.label}</p>
              <p className="mt-0.5 opacity-90">
                {body.session.hold_reason ||
                  (body.session.state === 'emergency_hold'
                    ? '当前处于急停保持状态，解锁后可恢复分身与小脑动作控制。'
                    : body.session.state === 'paused_by_human'
                      ? '当前处于人工接管暂停状态，解锁后可交还分身与小脑控制。'
                      : '当前已启用安全锁，解锁后可允许分身与小脑控制此身体。')}
              </p>
            </div>
          </div>
          <InlineConfirm
            resetKey={`${body.spec.id}:${body.session.state}`}
            confirmLabel="确认解锁"
            busy={unlocking}
            onConfirm={handleUnlockBody}
            trigger={(arm) => (
              <Button
                size="sm"
                variant="soft"
                disabled={unlocking}
                onClick={arm}
                className="shrink-0"
              >
                <LockOpenIcon className="h-3.5 w-3.5" />
                <span>安全解锁</span>
              </Button>
            )}
          />
        </div>
      ) : null}

      {/* Current Session & Brain Directive */}
      <SectionGroup title="当前态势">
        <div className="flex items-center justify-between gap-3 px-4 py-2.5 text-xs">
          <span className="text-muted">运行状态</span>
          <div className="flex items-center gap-2">
            <Badge tone={visual.badgeTone} className="text-2xs">
              {visual.label}
            </Badge>
            {body.session.active_cerebellum_id ? (
              <span className="truncate text-2xs text-secondary">
                {cerebellumNames.get(body.session.active_cerebellum_id) ??
                  body.session.active_cerebellum_id}
              </span>
            ) : body.spec.cerebellum_disabled ? (
              <span className="text-2xs text-muted">仅大脑模式</span>
            ) : null}
          </div>
        </div>

        <div className="flex items-center justify-between gap-3 px-4 py-2.5 text-xs">
          <span className="text-muted">控制分身</span>
          {boundBotId && boundBotName ? (
            <button
              type="button"
              onClick={handleJumpToBot}
              className="inline-flex cursor-pointer items-center gap-1 font-medium text-accent transition-opacity outline-none hover:opacity-80"
            >
              <BotsIcon className="h-3.5 w-3.5" />
              <span className="max-w-[180px] truncate">{boundBotName}</span>
              <ArrowRightIcon className="h-3 w-3" />
            </button>
          ) : (
            <span className="text-muted">暂无分身接管</span>
          )}
        </div>

        {directive ? (
          <div className="space-y-2 px-4 py-3">
            <div className="flex items-center justify-between gap-2">
              <span className="text-2xs font-medium text-muted">大脑指令</span>
              <span className="font-mono text-2xs text-muted">v{directive.directive_revision}</span>
            </div>
            <p className="text-xs leading-relaxed text-primary">{directive.intent}</p>
            {directiveRules.length > 0 ? (
              <ul className="space-y-1 pl-3.5 text-2xs leading-relaxed text-secondary list-disc">
                {directiveRules.map((rule) => (
                  <li key={rule}>{rule}</li>
                ))}
              </ul>
            ) : null}
            {hasDirectiveParams ? (
              <div>
                <button
                  type="button"
                  onClick={() => setParamsOpen((prev) => !prev)}
                  className="inline-flex cursor-pointer items-center gap-1 text-2xs text-muted transition-colors outline-none hover:text-primary"
                >
                  {paramsOpen ? (
                    <CaretDownIcon className="h-3 w-3" />
                  ) : (
                    <CaretRightIcon className="h-3 w-3" />
                  )}
                  <span>结构化参数</span>
                </button>
                {paramsOpen ? (
                  <pre className="homie-scroll mt-1.5 max-h-40 overflow-auto rounded-sm bg-wash p-2.5 font-mono text-2xs text-secondary">
                    {JSON.stringify(directive.params, null, 2)}
                  </pre>
                ) : null}
              </div>
            ) : null}
          </div>
        ) : body.session.last_summary_preview ? (
          <div className="space-y-1 px-4 py-3">
            <span className="text-2xs text-muted">最近感知摘要</span>
            <p className="text-xs leading-relaxed text-secondary">
              {body.session.last_summary_preview}
            </p>
          </div>
        ) : null}
      </SectionGroup>

      {/* On-Demand Live Sensory Capture */}
      <div ref={senseSectionRef}>
        <SectionGroup
          title="现场感知"
          action={
            <div className="flex items-center gap-2.5">
              {hasMediaStreams ? (
                <div className="flex items-center gap-1.5 text-2xs text-secondary">
                  <span>含画面</span>
                  <Switch
                    checked={includeMedia}
                    disabled={!body.online || sensing}
                    label="现场感知包含画面帧"
                    onCheckedChange={setIncludeMedia}
                  />
                </div>
              ) : null}
              <Button
                size="sm"
                variant="primary"
                disabled={!body.online || sensing}
                onClick={() => void runSense(includeMedia)}
              >
                <CameraIcon className="h-3.5 w-3.5" />
                <span>{sensing ? '感知中…' : '立即感知'}</span>
              </Button>
            </div>
          }
        >
          {!body.online ? (
            <EmptyState
              icon={<CameraIcon className="h-6 w-6" />}
              label="身体离线，连入后可即时获取现场画面与感知"
              className="py-10"
            />
          ) : sensing && !senseData ? (
            <div className="space-y-2.5 p-4">
              {includeMedia && hasMediaStreams ? (
                <Skeleton className="aspect-video w-full rounded-sm" />
              ) : null}
              <Skeleton className="h-10 w-full rounded-sm" />
            </div>
          ) : !senseData ? (
            <EmptyState
              icon={<CameraIcon className="h-6 w-6" />}
              label="点击「立即感知」抓取实时视角与当前状态"
              className="py-10"
            />
          ) : (
            <div className="space-y-3 p-4">
              {/* Presigned Visual Frames */}
              {presigning ? (
                <Skeleton className="aspect-video w-full rounded-sm" />
              ) : resolvedFrames.length > 0 ? (
                <div
                  className={cn(
                    'grid gap-2',
                    resolvedFrames.length > 1 ? 'grid-cols-2' : 'grid-cols-1',
                  )}
                >
                  {resolvedFrames.map((item) => (
                    <div
                      key={`${item.frame.stream_id}:${item.frame.frame_id}`}
                      className="overflow-hidden rounded-sm bg-wash"
                    >
                      {item.url ? (
                        <button
                          type="button"
                          onClick={() => {
                            if (item.url) onZoomFrame({ frame: item.frame, url: item.url });
                          }}
                          className="group relative block w-full cursor-pointer overflow-hidden outline-none"
                        >
                          <img
                            src={item.url}
                            alt={item.frame.stream_id}
                            className="max-h-56 w-full object-cover transition-transform duration-150 group-hover:scale-[1.01]"
                          />
                          <span className="pointer-events-none absolute right-2 bottom-2 flex h-6 w-6 items-center justify-center rounded-pill bg-scrim text-accent-fg opacity-0 transition-opacity group-hover:opacity-100">
                            <ExpandDetailIcon className="h-3.5 w-3.5" />
                          </span>
                        </button>
                      ) : (
                        <div className="flex h-28 items-center justify-center px-3 text-center text-2xs text-muted">
                          画面加载失败
                        </div>
                      )}
                      <div className="flex items-center justify-between gap-2 px-2.5 py-1.5 text-2xs text-muted">
                        <span className="truncate font-mono">{item.frame.stream_id}</span>
                        {item.frame.width && item.frame.height ? (
                          <span className="shrink-0 font-mono tabular-nums">
                            {item.frame.width}×{item.frame.height}
                          </span>
                        ) : null}
                      </div>
                    </div>
                  ))}
                </div>
              ) : null}

              {/* Readable summary */}
              {senseData.summary_text ? (
                <p className="text-xs leading-relaxed text-primary">{senseData.summary_text}</p>
              ) : null}

              {/* Active Execution progress */}
              {senseData.active_execution ? (
                <div className="space-y-1.5 rounded-sm bg-wash px-3 py-2">
                  <div className="flex items-center justify-between gap-2 text-2xs">
                    <div className="flex min-w-0 items-center gap-1.5">
                      <span className="text-muted">正在执行</span>
                      <span className="truncate font-mono font-medium text-primary">
                        {senseData.active_execution.action_id}
                      </span>
                      {senseData.active_execution.stalled ? (
                        <Badge tone="warn" className="text-2xs">
                          卡顿
                        </Badge>
                      ) : null}
                    </div>
                    <span className="shrink-0 font-mono text-muted tabular-nums">
                      {formatDurationMs(senseData.active_execution.elapsed_ms)}
                    </span>
                  </div>
                  {typeof senseData.active_execution.progress === 'number' ? (
                    <div className="h-1 w-full overflow-hidden rounded-pill bg-elevated">
                      <div
                        className="h-full rounded-pill bg-accent transition-[width] duration-150"
                        style={{
                          width: `${Math.max(0, Math.min(100, Math.round(senseData.active_execution.progress * 100)))}%`,
                        }}
                      />
                    </div>
                  ) : null}
                </div>
              ) : null}

              {/* Available discrete options */}
              {(senseData.options?.length ?? 0) > 0 ? (
                <div className="space-y-1.5">
                  <p className="text-2xs text-muted">当前可选动作（{senseData.options?.length}）</p>
                  <div className="flex flex-wrap gap-1.5">
                    {senseData.options?.map((opt) => (
                      <span
                        key={opt.id}
                        title={opt.id}
                        className="inline-flex max-w-full items-center rounded-pill bg-wash px-2.5 py-0.5 text-2xs text-secondary"
                      >
                        <span className="truncate">{opt.label || opt.id}</span>
                      </span>
                    ))}
                  </div>
                </div>
              ) : null}

              {/* Capture timestamp + progressive telemetry disclosure */}
              <div className="flex items-center justify-between gap-2 pt-1 text-2xs text-muted">
                <span className="font-mono tabular-nums">
                  #{senseData.sequence} · {formatRelativeTime(senseData.timestamp_ms)}
                </span>
                {hasDeepTelemetry ? (
                  <button
                    type="button"
                    onClick={() => setTelemetryOpen((prev) => !prev)}
                    className="inline-flex cursor-pointer items-center gap-1 transition-colors outline-none hover:text-primary"
                  >
                    {telemetryOpen ? (
                      <CaretDownIcon className="h-3 w-3" />
                    ) : (
                      <CaretRightIcon className="h-3 w-3" />
                    )}
                    <span>详细遥测</span>
                  </button>
                ) : null}
              </div>

              {telemetryOpen && hasDeepTelemetry ? (
                <div className="space-y-2 border-t border-hairline pt-2.5">
                  {(senseData.cues?.length ?? 0) > 0 ? (
                    <div className="space-y-1">
                      <p className="text-2xs text-muted">环境线索</p>
                      {senseData.cues?.map((cue) => (
                        <p
                          key={`${cue.source}:${cue.age_ms}:${cue.text}`}
                          className="rounded-sm bg-wash px-2.5 py-1 text-2xs text-secondary"
                        >
                          <span className="font-mono text-muted">{cue.source}</span> · {cue.text}
                        </p>
                      ))}
                    </div>
                  ) : null}
                  {(senseData.tensors?.length ?? 0) > 0 ? (
                    <div className="flex flex-wrap gap-1.5">
                      {senseData.tensors?.map((t) => (
                        <Badge key={t.name} tone="neutral" className="font-mono text-2xs">
                          {t.name} [{t.shape.join('×')}]
                        </Badge>
                      ))}
                    </div>
                  ) : null}
                  {hasNonEmptyObject(senseData.state) ? (
                    <pre className="homie-scroll max-h-48 overflow-auto rounded-sm bg-wash p-2.5 font-mono text-2xs text-secondary">
                      {JSON.stringify(senseData.state, null, 2)}
                    </pre>
                  ) : null}
                </div>
              ) : null}
            </div>
          )}
        </SectionGroup>
      </div>
    </div>
  );
}
