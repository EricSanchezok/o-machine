import { type FormEvent, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import type { MachineSummary } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { copyToClipboard } from '@/design/clipboard';
import { cn } from '@/design/cn';
import {
  CopyIcon,
  EditIcon,
  PlusIcon,
  QrCodeIcon,
  RefreshIcon,
  ServerIcon,
  TrashIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  ConfirmDialog,
  Dialog,
  IconButton,
  Input,
  ScrollArea,
  SectionGroup,
  StatusDot,
} from '@/design/primitives';
import {
  connectionDotTone,
  machineHost,
  machineSubtitle,
  machineTitle,
  transportLabel,
} from '@/features/machines/formatMachine';
import { MachineConnectForm } from '@/features/machines/MachineConnectForm';
import { MachinePairingDialog } from '@/features/machines/MachinePairingDialog';

function shortMachineId(id: string): string {
  if (id.length <= 16) return id;
  return `${id.slice(0, 10)}…${id.slice(-4)}`;
}

/**
 * Dedicated `系统 → 主机` control page housing multi-machine switching, local nickname
 * renaming, server addition, manual reconnect, and confirmation-gated credential removal.
 */
export function MachinesView() {
  const machine = useHomieStore((s) => s.machine);
  const selectMachine = useHomieStore((s) => s.selectMachine);
  const renameMachine = useHomieStore((s) => s.renameMachine);
  const reconnectMachine = useHomieStore((s) => s.reconnectMachine);
  const removeMachine = useHomieStore((s) => s.removeMachine);

  const [addOpen, setAddOpen] = useState(false);
  const [pairingOpen, setPairingOpen] = useState(false);
  const [renaming, setRenaming] = useState<MachineSummary | null>(null);
  const [labelDraft, setLabelDraft] = useState('');
  const [savingRename, setSavingRename] = useState(false);

  const [removing, setRemoving] = useState<MachineSummary | null>(null);
  const [removingBusy, setRemovingBusy] = useState(false);

  const [reconnecting, setReconnecting] = useState(false);

  function openRename(item: MachineSummary) {
    setRenaming(item);
    setLabelDraft(item.label ?? '');
  }

  async function submitRename() {
    if (!renaming || savingRename) return;
    setSavingRename(true);
    try {
      const next = labelDraft.trim();
      await renameMachine({
        name: renaming.name,
        label: next.length > 0 ? next : null,
      });
      setRenaming(null);
      toast.success(next.length > 0 ? `已重命名为 ${next}` : '已恢复默认名称');
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSavingRename(false);
    }
  }

  function handleSaveRename(ev: FormEvent) {
    ev.preventDefault();
    void submitRename();
  }

  async function handleSelect(item: MachineSummary) {
    try {
      await selectMachine(item.name);
      toast.success(`已切换至 ${machineTitle(item)}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleReconnect() {
    if (reconnecting) return;
    setReconnecting(true);
    try {
      await reconnectMachine();
      toast.success('正在重新连接');
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setReconnecting(false);
    }
  }

  async function handleConfirmRemove() {
    if (!removing || removingBusy) return;
    const targetName = removing.name;
    const targetTitle = machineTitle(removing);
    setRemovingBusy(true);
    try {
      await removeMachine(targetName);
      setRemoving(null);
      toast.success(`已移除 ${targetTitle}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setRemovingBusy(false);
    }
  }

  const activeMachineItem = machine.machines.find((item) => item.active) ?? null;
  const activeDotTone = connectionDotTone(machine.connection);
  const activePulsing = machine.connection === 'connected' || machine.connection === 'reconnecting';
  const activeTransportText =
    machine.connection === 'connected' ? transportLabel(machine.transport) : null;
  const activeTransportTone =
    machine.transport === 'iroh_direct' || machine.transport === 'direct_https'
      ? 'ok'
      : machine.transport === 'iroh_relayed'
        ? 'accent'
        : 'neutral';

  return (
    <ScrollArea className="h-full" viewportClassName="px-6 py-5">
      <div className="mx-auto max-w-2xl space-y-5 pb-6">
        {machine.machines.length === 0 ? (
          <div className="flex min-h-[360px] flex-col items-center justify-center">
            <div className="w-full max-w-sm space-y-4 text-center">
              <div className="mx-auto flex h-11 w-11 items-center justify-center rounded-pill bg-accent-wash text-accent">
                <ServerIcon className="h-5 w-5" />
              </div>
              <p className="text-sm font-medium text-primary">添加你的 O-Machine</p>
              <div className="homie-row-luminous rounded-lg p-4 text-left">
                <MachineConnectForm />
              </div>
            </div>
          </div>
        ) : (
          <SectionGroup
            title="已配对主机"
            action={
              <Button variant="primary" size="sm" onClick={() => setAddOpen(true)}>
                <PlusIcon className="h-3.5 w-3.5" />
                <span>添加主机</span>
              </Button>
            }
          >
            {machine.machines.map((item) => {
              const title = machineTitle(item);
              const subtitle = machineSubtitle(item);
              return (
                <div
                  key={item.name}
                  className="flex items-center justify-between gap-4 px-4 py-3.5"
                >
                  <div className="flex min-w-0 items-center gap-3">
                    <StatusDot
                      tone={item.active ? activeDotTone : 'idle'}
                      pulse={item.active && activePulsing}
                    />

                    <div className="min-w-0">
                      <div className="flex items-center gap-2">
                        <p className="truncate text-sm font-medium text-primary">{title}</p>
                        {item.active && activeTransportText ? (
                          <Badge tone={activeTransportTone} className="shrink-0">
                            {activeTransportText}
                          </Badge>
                        ) : null}
                      </div>
                      <div className="mt-0.5 flex flex-wrap items-center gap-2">
                        {subtitle ? (
                          <span className="truncate font-mono text-2xs text-muted">{subtitle}</span>
                        ) : null}
                        {item.machineId ? (
                          <button
                            type="button"
                            onClick={() =>
                              void copyToClipboard(item.machineId, '已复制 Machine ID')
                            }
                            title="复制 Machine ID"
                            className="inline-flex cursor-pointer items-center gap-1 font-mono text-2xs text-muted transition-colors hover:text-secondary"
                          >
                            <span>{shortMachineId(item.machineId)}</span>
                            <CopyIcon className="h-2.5 w-2.5" />
                          </button>
                        ) : null}
                      </div>
                    </div>
                  </div>

                  <div className="flex shrink-0 items-center gap-1">
                    {!item.active ? (
                      <Button
                        variant="soft"
                        size="sm"
                        onClick={() => void handleSelect(item)}
                        className="mr-1"
                      >
                        切换
                      </Button>
                    ) : (
                      <>
                        {item.planes.control ? (
                          <Button
                            variant="soft"
                            size="sm"
                            disabled={machine.connection !== 'connected'}
                            onClick={() => setPairingOpen(true)}
                            className="mr-1"
                          >
                            <QrCodeIcon className="h-3.5 w-3.5" />
                            <span>配对设备</span>
                          </Button>
                        ) : null}
                        <IconButton
                          label="重新连接"
                          tooltipSide="top"
                          disabled={reconnecting}
                          onClick={() => void handleReconnect()}
                        >
                          <RefreshIcon
                            className={cn('h-3.5 w-3.5', reconnecting && 'animate-spin')}
                          />
                        </IconButton>
                      </>
                    )}

                    <IconButton label="重命名" tooltipSide="top" onClick={() => openRename(item)}>
                      <EditIcon className="h-3.5 w-3.5" />
                    </IconButton>

                    <IconButton
                      label="移除"
                      tooltipSide="top"
                      onClick={() => setRemoving(item)}
                      className="hover:text-err"
                    >
                      <TrashIcon className="h-3.5 w-3.5" />
                    </IconButton>
                  </div>
                </div>
              );
            })}
          </SectionGroup>
        )}

        {machine.lastError ? (
          <p className="rounded-md bg-err-wash px-3.5 py-2 text-xs text-err">
            {formatBridgeError(machine.lastError, '无法连接主机，请检查网络和配对状态。')}
          </p>
        ) : null}
      </div>

      {/* Add Host Modal */}
      <Dialog
        open={addOpen}
        onOpenChange={setAddOpen}
        title="添加主机"
        className="w-[min(420px,calc(100%-32px))]"
      >
        <MachineConnectForm onSuccess={() => setAddOpen(false)} />
      </Dialog>

      {/* Issue & Manage Device Pairing Tickets Modal */}
      <MachinePairingDialog
        key={activeMachineItem?.name}
        open={pairingOpen}
        onOpenChange={setPairingOpen}
        machine={activeMachineItem}
        connected={machine.connection === 'connected'}
      />

      {/* Rename Host Modal */}
      <Dialog
        open={renaming !== null}
        onOpenChange={(next) => {
          if (!next) setRenaming(null);
        }}
        title="重命名主机"
        className="w-[min(380px,calc(100%-32px))]"
        footer={
          <>
            <Button variant="ghost" size="sm" onClick={() => setRenaming(null)}>
              取消
            </Button>
            <Button
              variant="primary"
              size="sm"
              disabled={savingRename}
              onClick={() => void submitRename()}
            >
              保存
            </Button>
          </>
        }
      >
        <form onSubmit={handleSaveRename} className="space-y-2">
          <Input
            autoFocus
            value={labelDraft}
            onChange={(ev) => setLabelDraft(ev.target.value)}
            placeholder={
              renaming
                ? renaming.displayName?.trim() || machineHost(renaming.endpoint) || 'O-Machine'
                : ''
            }
            maxLength={64}
            disabled={savingRename}
          />
          <p className="px-0.5 text-2xs text-muted">留空将自动显示默认名称或 IP</p>
        </form>
      </Dialog>

      {/* Destructive Remove Confirmation Modal */}
      <ConfirmDialog
        open={removing !== null}
        onOpenChange={(next) => {
          if (!next) setRemoving(null);
        }}
        title="移除主机"
        confirmLabel="确认移除"
        busyLabel="移除中…"
        busy={removingBusy}
        onConfirm={handleConfirmRemove}
      >
        {removing ? (
          <p className="text-xs leading-relaxed text-secondary">
            确定移除 <span className="font-medium text-primary">{machineTitle(removing)}</span>
            ？将同时清除本机配对凭证，后续需重新配对。
          </p>
        ) : null}
      </ConfirmDialog>
    </ScrollArea>
  );
}
