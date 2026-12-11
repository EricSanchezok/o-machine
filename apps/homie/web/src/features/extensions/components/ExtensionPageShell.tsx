import { Fragment, type ReactNode, useState } from 'react';
import type { ExtensionItem } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { ConfigIcon, MoreIcon, RefreshIcon } from '@/design/icons';
import { Dialog, IconButton, Popover, ScrollArea } from '@/design/primitives';
import { ExtensionConfigForm } from '@/features/extensions/components/ExtensionConfigForm';
import { resolveExtensionName } from '@/features/extensions/views/registry';

export interface ExtensionPageShellProps {
  extension: ExtensionItem | null;
  /** Left side of the unified page toolbar (typically `SegmentedTabs` or a calm summary). */
  toolbarLeft?: ReactNode;
  /** Primary domain actions placed left of the built-in config/refresh/overflow controls. */
  toolbarActions?: ReactNode;
  /** Optional `…` overflow menu items; receives a `close` callback to dismiss the popover. */
  overflowMenu?: (close: () => void) => ReactNode;
  /** Optional refresh callback; renders a spinning refresh icon button when supplied. */
  onRefresh?: () => void;
  refreshing?: boolean;
  /** Optional subtitle shown inside the managed `ExtensionConfigForm` modal dialog. */
  configDialogDescription?: string;
  /** Called right after declarative extension config saves cleanly. */
  onConfigSaved?: () => void;
  /** Optional override to expose the managed config button programmatically or hide it. */
  showConfigButton?: boolean;
  maxWidth?: '3xl' | '4xl';
  children: ReactNode;
}

/**
 * Unified page chrome shared by all L1 extension views (`Workspace`, `Todo`, `Memory`, and
 * fallback `ExtensionSlotView`). Keeps scroll framing, toolbar rhythm, and the secondary
 * `ExtensionConfigForm` dialog 100% consistent across every capability panel.
 */
export function ExtensionPageShell({
  extension,
  toolbarLeft,
  toolbarActions,
  overflowMenu,
  onRefresh,
  refreshing = false,
  configDialogDescription,
  onConfigSaved,
  showConfigButton,
  maxWidth = '4xl',
  children,
}: ExtensionPageShellProps) {
  const [configOpen, setConfigOpen] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);

  const canConfigure =
    showConfigButton ?? (extension !== null && extension.management === 'supervised');
  const hasToolbar = Boolean(
    toolbarLeft || toolbarActions || canConfigure || onRefresh || overflowMenu,
  );

  return (
    <ScrollArea className="h-full" viewportClassName="px-6 py-5">
      <div className={cn('mx-auto space-y-5 pb-4', maxWidth === '3xl' ? 'max-w-3xl' : 'max-w-4xl')}>
        {hasToolbar ? (
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex min-w-0 items-center gap-2">{toolbarLeft}</div>
            <div className="flex shrink-0 items-center gap-1.5">
              {toolbarActions}
              {canConfigure ? (
                <IconButton
                  label="扩展配置"
                  tooltipSide="bottom"
                  onClick={() => setConfigOpen(true)}
                >
                  <ConfigIcon className="h-3.5 w-3.5" />
                </IconButton>
              ) : null}
              {onRefresh ? (
                <IconButton
                  label="刷新"
                  tooltipSide="bottom"
                  disabled={refreshing}
                  onClick={onRefresh}
                >
                  <RefreshIcon className={cn('h-3.5 w-3.5', refreshing && 'animate-spin')} />
                </IconButton>
              ) : null}
              {overflowMenu ? (
                <Popover
                  open={menuOpen}
                  onOpenChange={setMenuOpen}
                  align="end"
                  className="w-40 space-y-0.5 p-1"
                  trigger={
                    <IconButton label="更多操作" tooltipSide="bottom">
                      <MoreIcon className="h-4 w-4" />
                    </IconButton>
                  }
                >
                  {overflowMenu(() => setMenuOpen(false))}
                </Popover>
              ) : null}
            </div>
          </div>
        ) : null}

        {children}

        {extension ? (
          <Dialog
            open={configOpen}
            onOpenChange={setConfigOpen}
            title={`扩展配置 · ${resolveExtensionName(extension)}`}
            description={configDialogDescription ?? '保存后立即热更新至云端主机'}
          >
            <ExtensionConfigForm
              extensionId={extension.id}
              onSaved={() => {
                setConfigOpen(false);
                onConfigSaved?.();
              }}
            />
          </Dialog>
        ) : null}
      </div>
    </ScrollArea>
  );
}

export interface MetricStripItem {
  label: string;
  value: string | number;
  muted?: boolean;
}

export interface MetricStripProps {
  items: readonly MetricStripItem[];
  right?: ReactNode;
  className?: string;
}

/**
 * Calm single-line summary bar (`42 条记忆 · 18 实体 · 3 库`) shared by extension views so
 * key operational facts stay legible without cluttering the primary workspace with big KPI walls.
 */
export function MetricStrip({ items, right, className }: MetricStripProps) {
  return (
    <div
      className={cn(
        'homie-row-luminous flex flex-wrap items-center justify-between gap-2 rounded-md px-3.5 py-2 text-xs',
        className,
      )}
    >
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-secondary">
        {items.map((item, idx) => (
          <Fragment key={item.label}>
            {idx > 0 ? (
              <span aria-hidden="true" className="text-muted/60">
                ·
              </span>
            ) : null}
            <span className={cn('inline-flex items-baseline gap-1', item.muted && 'text-muted')}>
              <span className="font-mono font-medium text-primary tabular-nums">{item.value}</span>
              <span className="text-2xs text-muted">{item.label}</span>
            </span>
          </Fragment>
        ))}
      </div>
      {right ? <div className="flex shrink-0 items-center gap-2">{right}</div> : null}
    </div>
  );
}
