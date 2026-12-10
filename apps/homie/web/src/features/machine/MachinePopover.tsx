import { motion } from 'motion/react';
import { type FormEvent, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import {
  ArrowRightIcon,
  CheckIcon,
  DirectConnectIcon,
  PairIcon,
  RefreshIcon,
  TrashIcon,
} from '@/design/icons';
import { SPRING_SNAPPY } from '@/design/motion';
import { Button, IconButton, Input, Popover, Switch } from '@/design/primitives';

export interface MachineConnectFormProps {
  onSuccess?: () => void;
  compact?: boolean;
}

/** Reusable zero-fluff pairing (`om://p/...`) & direct-connect form shared by Popover and onboarding. */
export function MachineConnectForm({ onSuccess, compact = false }: MachineConnectFormProps) {
  const pairMachine = useHomieStore((s) => s.pairMachine);
  const connectDirect = useHomieStore((s) => s.connectDirect);

  const [mode, setMode] = useState<'pair' | 'direct'>('pair');
  const [pairingUri, setPairingUri] = useState('');
  const [endpoint, setEndpoint] = useState('');
  const [token, setToken] = useState('');
  const [allowInsecureHttp, setAllowInsecureHttp] = useState(false);
  const [busy, setBusy] = useState(false);

  async function handleSubmit(ev: FormEvent) {
    ev.preventDefault();
    if (busy) return;

    if (mode === 'pair') {
      const uri = pairingUri.trim();
      if (!uri) return;
      setBusy(true);
      try {
        await pairMachine({
          pairingUri: uri,
          machineName: null,
          deviceLabel: 'Homie',
          allowInsecureHttp,
        });
        setPairingUri('');
        toast.success('已连接');
        onSuccess?.();
      } catch (err) {
        toast.error(formatBridgeError(err));
      } finally {
        setBusy(false);
      }
      return;
    }

    const ep = endpoint.trim();
    const tok = token.trim();
    if (!ep || !tok) return;
    setBusy(true);
    try {
      await connectDirect({
        endpoint: ep,
        token: tok,
        machineName: null,
        allowInsecureHttp,
      });
      setEndpoint('');
      setToken('');
      toast.success('已连接');
      onSuccess?.();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-2">
      {mode === 'pair' ? (
        <div className="flex items-center gap-1.5">
          <Input
            value={pairingUri}
            onChange={(ev) => setPairingUri(ev.target.value)}
            placeholder="om://p/..."
            autoComplete="off"
            disabled={busy}
            className="h-8 rounded-pill font-mono text-xs"
          />
          <motion.button
            type="submit"
            disabled={busy || !pairingUri.trim()}
            whileTap={{ scale: 0.92 }}
            transition={SPRING_SNAPPY}
            aria-label="配对"
            className="flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-pill bg-accent text-accent-fg transition-opacity disabled:pointer-events-none disabled:opacity-40"
          >
            <ArrowRightIcon className="h-3.5 w-3.5" />
          </motion.button>
        </div>
      ) : (
        <div className="space-y-1.5">
          <Input
            value={endpoint}
            onChange={(ev) => setEndpoint(ev.target.value)}
            placeholder="https://host:8443"
            autoComplete="off"
            disabled={busy}
            className="h-8 font-mono text-xs"
          />
          <Input
            type="password"
            value={token}
            onChange={(ev) => setToken(ev.target.value)}
            placeholder="om1_..."
            autoComplete="off"
            disabled={busy}
            className="h-8 font-mono text-xs"
          />
          <div className="flex items-center justify-between pt-0.5">
            <div className="flex items-center gap-2 text-2xs text-muted select-none">
              <Switch
                label="允许明文 HTTP"
                checked={allowInsecureHttp}
                onCheckedChange={setAllowInsecureHttp}
              />
              <span>HTTP</span>
            </div>
            <Button
              type="submit"
              variant="primary"
              size="sm"
              disabled={busy || !endpoint.trim() || !token.trim()}
            >
              连接
            </Button>
          </div>
        </div>
      )}

      <div className="flex items-center justify-between px-1">
        <button
          type="button"
          onClick={() => setMode((m) => (m === 'pair' ? 'direct' : 'pair'))}
          className="inline-flex cursor-pointer items-center gap-1.5 text-2xs text-muted transition-colors hover:text-primary"
        >
          {mode === 'pair' ? (
            <>
              <DirectConnectIcon className="h-3 w-3" />
              <span>直连 Token</span>
            </>
          ) : (
            <>
              <PairIcon className="h-3 w-3" />
              <span>配对码</span>
            </>
          )}
        </button>
        {!compact && mode === 'pair' ? (
          <div className="flex items-center gap-1.5 text-2xs text-muted select-none">
            <Switch
              label="允许明文 HTTP"
              checked={allowInsecureHttp}
              onCheckedChange={setAllowInsecureHttp}
            />
            <span>HTTP</span>
          </div>
        ) : null}
      </div>
    </form>
  );
}

/** Top-left live machine status trigger and borderless multi-machine/pairing Popover. */
export function MachinePopover() {
  const machine = useHomieStore((s) => s.machine);
  const selectMachine = useHomieStore((s) => s.selectMachine);
  const removeMachine = useHomieStore((s) => s.removeMachine);
  const reconnectMachine = useHomieStore((s) => s.reconnectMachine);
  const [open, setOpen] = useState(false);

  const activeEntry = machine.machines.find((m) => m.active);
  const rawLabel = activeEntry?.displayName ?? machine.activeMachine ?? '未连接';
  const label = (() => {
    if (!rawLabel.startsWith('om1_')) return rawLabel;
    if (activeEntry?.endpoint) {
      try {
        return new URL(activeEntry.endpoint).host;
      } catch {
        // Fallback below
      }
    }
    return `O-Machine · ${rawLabel.slice(4, 10)}`;
  })();

  const dotClass =
    machine.connection === 'connected'
      ? 'bg-ok'
      : machine.connection === 'reconnecting'
        ? 'bg-warn'
        : machine.connection === 'offline'
          ? 'bg-err'
          : 'bg-muted';

  async function handleSelect(name: string) {
    try {
      await selectMachine(name);
      setOpen(false);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleReconnect() {
    try {
      await reconnectMachine();
      setOpen(false);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleRemove(name: string) {
    try {
      await removeMachine(name);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  return (
    <Popover
      open={open}
      onOpenChange={setOpen}
      align="start"
      sideOffset={6}
      className="w-64 space-y-2 p-2.5"
      trigger={
        <motion.button
          type="button"
          whileTap={{ scale: 0.96 }}
          transition={SPRING_SNAPPY}
          className="flex max-w-44 cursor-pointer items-center gap-2 rounded-pill px-2.5 py-1.5 transition-colors outline-none hover:bg-wash focus-visible:ring-2 focus-visible:ring-accent"
        >
          <span className="relative flex h-2 w-2 shrink-0">
            {machine.connection === 'connected' || machine.connection === 'reconnecting' ? (
              <span
                className={cn(
                  'homie-pulse-ring absolute inline-flex h-full w-full rounded-pill',
                  dotClass,
                )}
              />
            ) : null}
            <span className={cn('relative inline-flex h-2 w-2 rounded-pill', dotClass)} />
          </span>
          <span className="truncate text-sm font-medium text-secondary">{label}</span>
        </motion.button>
      }
    >
      {machine.machines.length > 0 ? (
        <div className="space-y-1">
          {machine.machines.map((item) => (
            <div
              key={item.name}
              className={cn(
                'group flex items-center justify-between gap-1 rounded-sm px-2.5 py-1.5 transition-colors',
                item.active ? 'bg-accent-wash' : 'hover:bg-wash',
              )}
            >
              <button
                type="button"
                onClick={() => void handleSelect(item.name)}
                className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 text-left outline-none"
              >
                <span className="truncate text-sm font-medium text-primary">
                  {item.displayName ?? item.name}
                </span>
                {item.active ? <CheckIcon className="h-3.5 w-3.5 shrink-0 text-accent" /> : null}
              </button>
              <div className="flex shrink-0 items-center gap-0.5 opacity-0 transition-opacity group-hover:opacity-100">
                {item.active ? (
                  <IconButton
                    label="重连"
                    tooltipSide="top"
                    onClick={() => void handleReconnect()}
                    className="h-6 w-6"
                  >
                    <RefreshIcon className="h-3 w-3" />
                  </IconButton>
                ) : null}
                <IconButton
                  label="移除"
                  tooltipSide="top"
                  onClick={() => void handleRemove(item.name)}
                  className="h-6 w-6 hover:text-err"
                >
                  <TrashIcon className="h-3 w-3" />
                </IconButton>
              </div>
            </div>
          ))}
        </div>
      ) : null}

      {machine.lastError ? (
        <p className="truncate rounded-sm bg-err-wash px-2.5 py-1 text-2xs text-err">
          {machine.lastError}
        </p>
      ) : null}

      <div className={machine.machines.length > 0 ? 'pt-1' : ''}>
        <MachineConnectForm compact onSuccess={() => setOpen(false)} />
      </div>
    </Popover>
  );
}
