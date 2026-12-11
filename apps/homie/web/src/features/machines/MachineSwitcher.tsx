import { motion } from 'motion/react';
import { useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { CheckIcon, ServerIcon, SortIcon } from '@/design/icons';
import { SPRING_SNAPPY } from '@/design/motion';
import { Popover } from '@/design/primitives';
import {
  connectionDotClass,
  machineSubtitle,
  machineTitle,
} from '@/features/machines/formatMachine';

export interface MachineSwitcherProps {
  /** Compact inline pill variant used in the top bar whenever the sidebar is collapsed. */
  compact?: boolean;
}

/**
 * Minimal, zero-danger bottom-left host status trigger and safe multi-machine switcher.
 * Contains strictly machine switching + a jump link to `系统 → 主机` (zero destructive actions).
 */
export function MachineSwitcher({ compact = false }: MachineSwitcherProps) {
  const machine = useHomieStore((s) => s.machine);
  const selectMachine = useHomieStore((s) => s.selectMachine);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const [open, setOpen] = useState(false);

  const activeEntry = machine.machines.find((m) => m.active) ?? null;
  const title = machineTitle(activeEntry);
  const dotClass = connectionDotClass(machine.connection);
  const shouldPulse = machine.connection === 'connected' || machine.connection === 'reconnecting';

  async function handleSelect(name: string, displayLabel: string) {
    if (name === machine.activeMachine) {
      setOpen(false);
      return;
    }
    try {
      await selectMachine(name);
      setOpen(false);
      toast.success(`已切换至 ${displayLabel}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  function handleManage() {
    setOpen(false);
    setActiveTab('machines');
  }

  const triggerButton = (
    <motion.button
      type="button"
      whileTap={{ scale: 0.97 }}
      transition={SPRING_SNAPPY}
      onClick={machine.machines.length === 0 ? () => setActiveTab('machines') : undefined}
      className={cn(
        'flex cursor-pointer items-center justify-between gap-2 transition-colors outline-none hover:bg-wash',
        compact ? 'max-w-44 rounded-pill px-2.5 py-1' : 'w-full rounded-sm px-2.5 py-2',
      )}
    >
      <span className="flex min-w-0 items-center gap-2.5">
        <span className="relative flex h-2 w-2 shrink-0">
          {shouldPulse ? (
            <span
              className={cn(
                'homie-pulse-ring absolute inline-flex h-full w-full rounded-pill',
                dotClass,
              )}
            />
          ) : null}
          <span className={cn('relative inline-flex h-2 w-2 rounded-pill', dotClass)} />
        </span>
        <span className="truncate text-xs font-medium text-primary">{title}</span>
      </span>
      {!compact ? <SortIcon className="h-3.5 w-3.5 shrink-0 text-muted" /> : null}
    </motion.button>
  );

  // When unpaired, clicking jumps straight into the Machines page instead of opening an empty popover.
  if (machine.machines.length === 0) {
    return triggerButton;
  }

  return (
    <Popover
      open={open}
      onOpenChange={setOpen}
      side={compact ? 'bottom' : 'top'}
      align="start"
      sideOffset={8}
      className="w-56 p-1.5"
      trigger={triggerButton}
    >
      <div className="space-y-0.5">
        {machine.machines.map((item) => {
          const itemTitle = machineTitle(item);
          const subtitle = machineSubtitle(item);
          return (
            <button
              key={item.name}
              type="button"
              onClick={() => void handleSelect(item.name, itemTitle)}
              className={cn(
                'flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm px-2.5 py-2 text-left transition-colors outline-none',
                item.active
                  ? 'bg-accent-wash text-primary'
                  : 'text-secondary hover:bg-wash hover:text-primary',
              )}
            >
              <div className="min-w-0">
                <p className="truncate text-xs font-medium text-primary">{itemTitle}</p>
                {subtitle ? (
                  <p className="truncate font-mono text-2xs text-muted">{subtitle}</p>
                ) : null}
              </div>
              {item.active ? <CheckIcon className="h-3.5 w-3.5 shrink-0 text-accent" /> : null}
            </button>
          );
        })}
      </div>

      <div className="mt-1.5 border-t border-hairline pt-1.5">
        <button
          type="button"
          onClick={handleManage}
          className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs font-medium text-secondary transition-colors outline-none hover:bg-wash hover:text-primary"
        >
          <ServerIcon className="h-3.5 w-3.5 shrink-0 text-muted" />
          <span>管理主机</span>
        </button>
      </div>
    </Popover>
  );
}
