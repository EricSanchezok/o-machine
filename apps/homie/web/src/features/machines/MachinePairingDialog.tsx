import { type FormEvent, useCallback, useEffect, useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type {
  IssuedPairingTicket,
  MachinePlaneAccess,
  MachineSummary,
  PairingAccessPreset,
  PendingPairingTicket,
} from '@/bridge/generated';
import { copyToClipboard } from '@/design/clipboard';
import { cn } from '@/design/cn';
import { CopyIcon, QrCodeIcon, RefreshIcon, TrashIcon } from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  IconButton,
  Input,
  SegmentedTabs,
  Switch,
  type TabOption,
} from '@/design/primitives';
import { machineTitle } from '@/features/machines/formatMachine';

const QR_QUIET_ZONE_MODULES = 2;

const TTL_OPTIONS = [
  { value: '300', secs: 300, label: '5 分钟' },
  { value: '900', secs: 900, label: '15 分钟' },
  { value: '3600', secs: 3600, label: '1 小时' },
] as const;

type TtlOptionValue = (typeof TTL_OPTIONS)[number]['value'];

interface PresetSpec {
  value: PairingAccessPreset;
  label: string;
  hint: string;
}

const ALL_PRESET_SPECS: readonly PresetSpec[] = [
  {
    value: 'full',
    label: '完整访问',
    hint: '适合个人手机、电脑或 CLI，授予对话、控制与扩展完整权限',
  },
  {
    value: 'data_only',
    label: '仅对话',
    hint: '仅收发会话消息，不含控制面与系统配置权限',
  },
  {
    value: 'control_only',
    label: '仅控制',
    hint: '仅允许运维与控制面操作，不接入对话流',
  },
];

function availablePresetsForPlanes(planes: MachinePlaneAccess): readonly PresetSpec[] {
  return ALL_PRESET_SPECS.filter((spec) => {
    if (spec.value === 'full') return planes.data && planes.control && planes.extension;
    if (spec.value === 'data_only') return planes.data;
    return planes.control;
  });
}

function formatPlaneScope(planes: MachinePlaneAccess, extensionId?: string | null): string {
  if (extensionId) return `扩展 · ${extensionId}`;
  if (planes.data && planes.control && planes.extension) return '完整访问';
  if (planes.data && !planes.control && !planes.extension) return '仅对话';
  if (!planes.data && planes.control && !planes.extension) return '仅控制';
  const parts: string[] = [];
  if (planes.data) parts.push('对话');
  if (planes.control) parts.push('控制');
  if (planes.extension) parts.push('扩展');
  return parts.length > 0 ? parts.join(' / ') : '受限';
}

function formatCountdown(expiresAtMs: number, nowMs: number): string {
  const remainingSec = Math.ceil((expiresAtMs - nowMs) / 1000);
  if (remainingSec <= 0) return '已过期';
  const hours = Math.floor(remainingSec / 3600);
  const minutes = Math.floor((remainingSec % 3600) / 60);
  const seconds = remainingSec % 60;
  const mm = String(minutes).padStart(2, '0');
  const ss = String(seconds).padStart(2, '0');
  if (hours > 0) {
    return `${String(hours).padStart(2, '0')}:${mm}:${ss}`;
  }
  return `${mm}:${ss}`;
}

function shortTicketId(id: string): string {
  if (id.length <= 14) return id;
  return `${id.slice(0, 8)}…${id.slice(-4)}`;
}

interface QrMatrixGraphicProps {
  moduleCount: number;
  svgPath: string;
  expired: boolean;
}

function QrMatrixGraphic({ moduleCount, svgPath, expired }: QrMatrixGraphicProps) {
  const total = moduleCount + QR_QUIET_ZONE_MODULES * 2;
  return (
    <div className="relative inline-flex items-center justify-center rounded-md bg-qr-bg p-3 text-qr-fg shadow-float">
      <svg
        viewBox={`-${QR_QUIET_ZONE_MODULES} -${QR_QUIET_ZONE_MODULES} ${total} ${total}`}
        shapeRendering="crispEdges"
        role="img"
        aria-label="设备配对二维码"
        className={cn('h-44 w-44 transition-opacity', expired && 'opacity-20')}
      >
        <path d={svgPath} fill="currentColor" />
      </svg>
      {expired ? (
        <div className="absolute inset-0 flex items-center justify-center">
          <Badge tone="err">配对码已过期</Badge>
        </div>
      ) : null}
    </div>
  );
}

export interface MachinePairingDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  machine: MachineSummary | null;
  connected: boolean;
}

/**
 * Single-use KERI pairing ticket issuer and pending-ticket manager for the active connected host.
 */
export function MachinePairingDialog({
  open,
  onOpenChange,
  machine,
  connected,
}: MachinePairingDialogProps) {
  const allowedPresets = useMemo(
    () => (machine ? availablePresetsForPlanes(machine.planes) : ([] as readonly PresetSpec[])),
    [machine],
  );
  const defaultPreset: PairingAccessPreset = allowedPresets[0]?.value ?? 'full';

  const [accessPreset, setAccessPreset] = useState<PairingAccessPreset>(defaultPreset);
  const [ttlValue, setTtlValue] = useState<TtlOptionValue>('300');
  const [labelDraft, setLabelDraft] = useState('');
  const [issuedTicket, setIssuedTicket] = useState<IssuedPairingTicket | null>(null);
  const [directOnly, setDirectOnly] = useState(false);
  const [pendingTickets, setPendingTickets] = useState<PendingPairingTicket[]>([]);
  const [loadingPending, setLoadingPending] = useState(false);
  const [creating, setCreating] = useState(false);
  const [revokingId, setRevokingId] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const machineName = machine?.name ?? null;
  const canControl = Boolean(machine?.planes.control);

  // Keep selected preset valid whenever host permissions change.
  useEffect(() => {
    if (allowedPresets.length > 0 && !allowedPresets.some((p) => p.value === accessPreset)) {
      setAccessPreset(defaultPreset);
    }
  }, [accessPreset, allowedPresets, defaultPreset]);

  // Reset ephemeral ticket view whenever the dialog closes or the active machine switches.
  useEffect(() => {
    if (!open || machineName === null) {
      setIssuedTicket(null);
      setDirectOnly(false);
      setPendingTickets([]);
      setLabelDraft('');
      setRevokingId(null);
    }
  }, [open, machineName]);

  const refreshPendingTickets = useCallback(async () => {
    if (!connected || !canControl) return;
    setLoadingPending(true);
    try {
      const tickets = await homieBridge.listPairingTickets();
      setPendingTickets(tickets);
      setNowMs(Date.now());
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setLoadingPending(false);
    }
  }, [canControl, connected]);

  useEffect(() => {
    if (!open || !connected || !canControl || machineName === null) return;
    let cancelled = false;
    setLoadingPending(true);
    void homieBridge
      .listPairingTickets()
      .then((tickets) => {
        if (cancelled) return;
        setPendingTickets(tickets);
        setNowMs(Date.now());
      })
      .catch((err) => {
        if (!cancelled) {
          toast.error(formatBridgeError(err));
        }
      })
      .finally(() => {
        if (!cancelled) {
          setLoadingPending(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [open, connected, canControl, machineName]);

  const hasActiveClock = open && (issuedTicket !== null || pendingTickets.length > 0);
  useEffect(() => {
    if (!hasActiveClock) return;
    setNowMs(Date.now());
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
    }, 1000);
    return () => window.clearInterval(timer);
  }, [hasActiveClock]);

  const presetTabs: readonly TabOption<PairingAccessPreset>[] = useMemo(
    () => allowedPresets.map((spec) => ({ value: spec.value, label: spec.label })),
    [allowedPresets],
  );

  const ttlTabs: readonly TabOption<TtlOptionValue>[] = useMemo(
    () => TTL_OPTIONS.map((opt) => ({ value: opt.value, label: opt.label })),
    [],
  );

  const selectedPresetSpec =
    allowedPresets.find((spec) => spec.value === accessPreset) ?? allowedPresets[0] ?? null;

  async function handleCreateTicket(ev?: FormEvent) {
    ev?.preventDefault();
    if (!connected || !canControl || creating) return;
    const ttlOption = TTL_OPTIONS.find((opt) => opt.value === ttlValue) ?? TTL_OPTIONS[0];
    const trimmedLabel = labelDraft.trim();
    setCreating(true);
    try {
      const created = await homieBridge.createPairingTicket({
        accessPreset,
        ttlSecs: ttlOption.secs,
        label: trimmedLabel.length > 0 ? trimmedLabel : null,
      });
      setIssuedTicket(created);
      setNowMs(Date.now());
      toast.success('已生成一次性配对码');
      void refreshPendingTickets();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setCreating(false);
    }
  }

  async function handleRevokeTicket(ticketId: string) {
    if (!connected || !canControl || revokingId !== null) return;
    setRevokingId(ticketId);
    try {
      const revoked = await homieBridge.revokePairingTicket(ticketId);
      setPendingTickets((prev) => prev.filter((item) => item.ticketId !== ticketId));
      setIssuedTicket((prev) => (prev?.ticketId === ticketId ? null : prev));
      toast.success(revoked ? '已撤销配对码' : '该配对码已失效或已被使用');
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setRevokingId(null);
    }
  }

  const issuedRemainingMs = issuedTicket ? issuedTicket.expiresAtMs - nowMs : 0;
  const displayedCode =
    directOnly && issuedTicket?.directOnly ? issuedTicket.directOnly : issuedTicket;
  const issuedExpired = issuedTicket !== null && issuedRemainingMs <= 0;
  const issuedCountdownTone = issuedExpired ? 'err' : issuedRemainingMs <= 60_000 ? 'warn' : 'ok';

  const activePendingTickets = useMemo(
    () => pendingTickets.filter((ticket) => ticket.expiresAtMs > nowMs),
    [nowMs, pendingTickets],
  );

  const hostTitle = machineTitle(machine);

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={`配对新设备 · ${hostTitle}`}
      description="生成一次性 KERI 配对码供其他设备的 Homie、CLI 或移动端安全接入"
      className="w-[min(460px,calc(100%-32px))]"
    >
      <div className="space-y-4">
        {!connected ? (
          <p className="rounded-md bg-warn-wash px-3.5 py-2.5 text-xs text-warn">
            当前主机尚未连接，请待连接恢复后再生成或管理配对码。
          </p>
        ) : null}

        {issuedTicket && displayedCode ? (
          <div className="homie-row-luminous space-y-3.5 rounded-lg p-4">
            <div className="flex flex-col items-center gap-3">
              <QrMatrixGraphic
                moduleCount={displayedCode.qrModuleCount}
                svgPath={displayedCode.qrSvgPath}
                expired={issuedExpired}
              />

              <div className="flex flex-wrap items-center justify-center gap-1.5">
                <Badge tone="accent">{formatPlaneScope(issuedTicket.planes)}</Badge>
                <Badge tone={issuedCountdownTone}>
                  {issuedExpired
                    ? '已过期'
                    : `剩余 ${formatCountdown(issuedTicket.expiresAtMs, nowMs)}`}
                </Badge>
                <Badge tone="neutral">单次有效</Badge>
              </div>
            </div>

            {issuedTicket.directOnly ? (
              <div className="flex items-center justify-between gap-3">
                <div>
                  <p className="text-xs text-secondary">兼容旧版客户端</p>
                  <p className="text-2xs text-muted">
                    仅使用 HTTP(S) 直连地址，设备需能直连主机。两种码共用一次配对机会。
                  </p>
                </div>
                <Switch
                  label="兼容旧版客户端"
                  checked={directOnly}
                  onCheckedChange={setDirectOnly}
                />
              </div>
            ) : null}

            <button
              type="button"
              onClick={() => void copyToClipboard(displayedCode.pairingUri, '已复制配对码')}
              title="点击复制完整配对码"
              className="block w-full cursor-pointer rounded-md bg-wash px-3 py-2 text-left font-mono text-2xs break-all text-secondary transition-colors hover:bg-wash-hover hover:text-primary"
            >
              {displayedCode.pairingUri}
            </button>

            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5">
                <Button
                  variant="primary"
                  size="sm"
                  disabled={issuedExpired}
                  onClick={() => void copyToClipboard(displayedCode.pairingUri, '已复制配对码')}
                >
                  <CopyIcon className="h-3.5 w-3.5" />
                  <span>复制配对码</span>
                </Button>
                <Button
                  variant="soft"
                  size="sm"
                  disabled={!connected || creating}
                  onClick={() => void handleCreateTicket()}
                >
                  <RefreshIcon className={cn('h-3.5 w-3.5', creating && 'animate-spin')} />
                  <span>重新生成</span>
                </Button>
              </div>

              <Button
                variant="ghost"
                size="sm"
                disabled={!connected || revokingId === issuedTicket.ticketId}
                onClick={() => void handleRevokeTicket(issuedTicket.ticketId)}
                className="text-muted hover:text-err"
              >
                <TrashIcon className="h-3.5 w-3.5" />
                <span>撤销</span>
              </Button>
            </div>
          </div>
        ) : null}

        <form onSubmit={handleCreateTicket} className="space-y-3">
          {presetTabs.length > 1 ? (
            <div className="space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <span className="text-xs font-medium text-secondary">权限预设</span>
                <SegmentedTabs
                  value={accessPreset}
                  onValueChange={setAccessPreset}
                  options={presetTabs}
                />
              </div>
              {selectedPresetSpec ? (
                <p className="text-2xs text-muted">{selectedPresetSpec.hint}</p>
              ) : null}
            </div>
          ) : null}

          <div className="flex items-center justify-between gap-2">
            <span className="text-xs font-medium text-secondary">有效期</span>
            <SegmentedTabs value={ttlValue} onValueChange={setTtlValue} options={ttlTabs} />
          </div>

          <div className="flex items-center gap-2">
            <Input
              value={labelDraft}
              onChange={(ev) => setLabelDraft(ev.target.value)}
              placeholder="设备备注（可选，例如 iPhone、办公室 Mac）"
              autoComplete="off"
              maxLength={64}
              disabled={!connected || !canControl || creating}
              className="h-8 text-xs"
            />
            <Button
              type="submit"
              variant="primary"
              size="sm"
              disabled={!connected || !canControl || creating}
              className="h-8 shrink-0 px-3.5"
            >
              <QrCodeIcon className="h-3.5 w-3.5" />
              <span>{creating ? '生成中…' : issuedTicket ? '生成新码' : '生成配对码'}</span>
            </Button>
          </div>
        </form>

        <div className="space-y-2 border-t border-hairline pt-3.5">
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs font-medium text-secondary">
              待兑换配对码
              {activePendingTickets.length > 0 ? ` (${activePendingTickets.length})` : ''}
            </span>
            <IconButton
              label="刷新列表"
              tooltipSide="left"
              disabled={!connected || !canControl || loadingPending}
              onClick={() => void refreshPendingTickets()}
              className="h-7 w-7"
            >
              <RefreshIcon className={cn('h-3.5 w-3.5', loadingPending && 'animate-spin')} />
            </IconButton>
          </div>

          {activePendingTickets.length === 0 ? (
            <p className="py-1 text-2xs text-muted">
              {loadingPending ? '正在加载待兑换配对码…' : '当前没有待兑换的配对码'}
            </p>
          ) : (
            <div className="space-y-1.5">
              {activePendingTickets.map((ticket) => {
                const isCurrent = issuedTicket?.ticketId === ticket.ticketId;
                const isRevoking = revokingId === ticket.ticketId;
                return (
                  <div
                    key={ticket.ticketId}
                    className={cn(
                      'flex items-center justify-between gap-3 rounded-md px-3 py-2',
                      isCurrent ? 'bg-accent-wash' : 'bg-wash',
                    )}
                  >
                    <div className="min-w-0">
                      <div className="flex items-center gap-1.5">
                        <span className="truncate text-xs font-medium text-primary">
                          {ticket.label?.trim() || shortTicketId(ticket.ticketId)}
                        </span>
                        <Badge tone="neutral">
                          {formatPlaneScope(ticket.planes, ticket.extensionId)}
                        </Badge>
                      </div>
                      <p className="mt-0.5 font-mono text-2xs text-muted">
                        剩余 {formatCountdown(ticket.expiresAtMs, nowMs)}
                        {ticket.sourceId ? ` · ${ticket.sourceId}` : ''}
                      </p>
                    </div>

                    <IconButton
                      label="撤销配对码"
                      tooltipSide="left"
                      disabled={!connected || isRevoking}
                      onClick={() => void handleRevokeTicket(ticket.ticketId)}
                      className="h-7 w-7 shrink-0 hover:text-err"
                    >
                      <TrashIcon className="h-3.5 w-3.5" />
                    </IconButton>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </div>
    </Dialog>
  );
}
