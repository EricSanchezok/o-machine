import { type FormEvent, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import type { MachineSummary } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { CopyIcon, EditIcon, PlusIcon, RefreshIcon, ServerIcon, TrashIcon } from '@/design/icons';
import { Button, Dialog, IconButton, Input, ScrollArea, SectionGroup } from '@/design/primitives';
import {
  connectionDotClass,
  machineHost,
  machineSubtitle,
  machineTitle,
} from '@/features/machines/formatMachine';
import { MachineConnectForm } from '@/features/machines/MachineConnectForm';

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

  async function handleCopyId(id: string) {
    try {
      await navigator.clipboard.writeText(id);
      toast.success('已复制 Machine ID');
    } catch {
      toast.error('复制失败');
    }
  }

  const activeDotClass = connectionDotClass(machine.connection);
  const activePulsing = machine.connection === 'connected' || machine.connection === 'reconnecting';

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
              const dotClass = item.active ? activeDotClass : 'bg-wash-hover';
              return (
                <div
                  key={item.name}
                  className="flex items-center justify-between gap-4 px-4 py-3.5"
                >
                  <div className="flex min-w-0 items-center gap-3">
                    <span className="relative flex h-2.5 w-2.5 shrink-0">
                      {item.active && activePulsing ? (
                        <span
                          className={cn(
                            'homie-pulse-ring absolute inline-flex h-full w-full rounded-pill',
                            dotClass,
                          )}
                        />
                      ) : null}
                      <span
                        className={cn('relative inline-flex h-2.5 w-2.5 rounded-pill', dotClass)}
                      />
                    </span>

                    <div className="min-w-0">
                      <p className="truncate text-sm font-medium text-primary">{title}</p>
                      <div className="mt-0.5 flex flex-wrap items-center gap-2">
                        {subtitle ? (
                          <span className="truncate font-mono text-2xs text-muted">{subtitle}</span>
                        ) : null}
                        {item.machineId ? (
                          <button
                            type="button"
                            onClick={() => void handleCopyId(item.machineId)}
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
          <p className="rounded-md bg-err-wash px-3.5 py-2 text-xs text-err">{machine.lastError}</p>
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
      <Dialog
        open={removing !== null}
        onOpenChange={(next) => {
          if (!next && !removingBusy) setRemoving(null);
        }}
        title="移除主机"
        className="w-[min(380px,calc(100%-32px))]"
        footer={
          <>
            <Button
              variant="ghost"
              size="sm"
              disabled={removingBusy}
              onClick={() => setRemoving(null)}
            >
              取消
            </Button>
            <Button
              variant="danger"
              size="sm"
              disabled={removingBusy}
              onClick={() => void handleConfirmRemove()}
            >
              确认移除
            </Button>
          </>
        }
      >
        {removing ? (
          <p className="text-xs leading-relaxed text-secondary">
            确定移除 <span className="font-medium text-primary">{machineTitle(removing)}</span>
            ？将同时清除本机配对凭证，后续需重新配对。
          </p>
        ) : null}
      </Dialog>
    </ScrollArea>
  );
}
