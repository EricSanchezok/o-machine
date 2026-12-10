import { AnimatePresence, motion } from 'motion/react';
import { useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type { ControlServiceItem, ExtensionSignalEvent } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import {
  CapabilitiesIcon,
  FolderIcon,
  FolderOpenIcon,
  RefreshIcon,
  SignalIcon,
} from '@/design/icons';
import { ITEM_VARIANTS, SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { EmptyState, IconButton, ScrollArea, SurfaceRow, Switch } from '@/design/primitives';
import { ExtensionDetailDrawer } from '@/features/extensions/ExtensionDetailDrawer';

function formatSignalTime(tsMs: number): string {
  const diffSec = Math.max(0, Math.floor((Date.now() - tsMs) / 1000));
  if (diffSec < 60) return '刚刚';
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m`;
  const d = new Date(tsMs);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

function summarizeSignalPayload(sig: ExtensionSignalEvent): string {
  try {
    const parsed = JSON.parse(sig.payloadJson) as Record<string, unknown>;
    if (parsed && typeof parsed === 'object') {
      const candidate =
        parsed.summary ??
        parsed.message ??
        parsed.title ??
        parsed.text ??
        parsed.entry_id ??
        parsed.id;
      if (typeof candidate === 'string' && candidate.trim()) return candidate.trim();
    }
  } catch {
    // Fallback to raw payload snippet below.
  }
  return sig.payloadJson.length > 72 ? `${sig.payloadJson.slice(0, 72)}…` : sig.payloadJson;
}

export function ExtensionsView() {
  const extensions = useHomieStore((s) => s.extensions);
  const workspace = useHomieStore((s) => s.workspace);
  const refreshExtensions = useHomieStore((s) => s.refreshExtensions);
  const configureWorkspace = useHomieStore((s) => s.configureWorkspace);

  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  // Merge mounted extensions with any live external Control Plane services so everything is discoverable.
  const entries = useMemo(() => {
    const map = new Map<
      string,
      { id: string; name: string; health: string; services: ControlServiceItem[] }
    >();
    for (const ext of extensions.extensions) {
      const matched = extensions.controlServices.filter((svc) =>
        ext.controlNamespaces.includes(svc.namespace),
      );
      map.set(ext.id, { id: ext.id, name: ext.name, health: ext.health, services: matched });
    }
    for (const svc of extensions.controlServices) {
      const alreadyOwned = Array.from(map.values()).some((entry) =>
        entry.services.some((s) => s.namespace === svc.namespace),
      );
      if (!alreadyOwned) {
        map.set(svc.namespace, {
          id: svc.namespace,
          name: svc.namespace,
          health: 'running',
          services: [svc],
        });
      }
    }
    return Array.from(map.values());
  }, [extensions.controlServices, extensions.extensions]);

  const selectedEntry = entries.find((e) => e.id === selectedId) ?? null;
  const recentSignals = useMemo(
    () => [...extensions.recentSignals].reverse(),
    [extensions.recentSignals],
  );

  async function handleToggleWorkspace(enabled: boolean) {
    try {
      await configureWorkspace({ enabled, rootDir: workspace.rootDir });
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handlePickWorkspaceDir() {
    try {
      const dir = await homieBridge.pickDirectory();
      if (!dir) return;
      await configureWorkspace({ enabled: workspace.enabled, rootDir: dir });
      toast.success('已更新工作区目录');
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleRefresh() {
    setRefreshing(true);
    try {
      await refreshExtensions();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setRefreshing(false);
    }
  }

  return (
    <ScrollArea feathered className="h-full" viewportClassName="px-5 py-4 space-y-5">
      {/* Local Workspace Sidecar Row */}
      <div className="space-y-1.5">
        <SurfaceRow lifted className="flex items-center justify-between gap-3">
          <div className="flex min-w-0 items-center gap-3">
            <FolderIcon className="h-4 w-4 shrink-0 text-accent" />
            <div className="min-w-0">
              <p className="truncate text-sm font-medium text-primary">Local Workspace</p>
              {workspace.rootDir ? (
                <p className="truncate font-mono text-2xs text-muted">{workspace.rootDir}</p>
              ) : null}
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            <IconButton
              label="选择目录"
              tooltipSide="top"
              onClick={() => void handlePickWorkspaceDir()}
            >
              <FolderOpenIcon className="h-4 w-4" />
            </IconButton>
            <Switch
              label="本地工作区"
              checked={workspace.enabled}
              onCheckedChange={(checked) => void handleToggleWorkspace(checked)}
            />
          </div>
        </SurfaceRow>

        {workspace.status === 'error' && workspace.lastError ? (
          <p className="rounded-sm bg-err-wash px-3 py-1.5 text-2xs text-err">
            {workspace.lastError}
          </p>
        ) : null}
      </div>

      {/* Dynamic Cloud Extensions Chip Strip */}
      <div className="space-y-2.5">
        <div className="flex items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-1.5">
            {entries.map((entry) => {
              const active = selectedId === entry.id;
              const dotClass =
                entry.health === 'running'
                  ? 'bg-ok'
                  : entry.health === 'failed'
                    ? 'bg-err'
                    : 'bg-warn';
              return (
                <motion.button
                  key={entry.id}
                  type="button"
                  whileTap={{ scale: 0.95 }}
                  transition={SPRING_SNAPPY}
                  onClick={() => setSelectedId((cur) => (cur === entry.id ? null : entry.id))}
                  className={cn(
                    'inline-flex cursor-pointer items-center gap-2 rounded-pill px-3.5 py-1.5 text-xs font-medium transition-colors',
                    active
                      ? 'bg-accent-wash text-accent'
                      : 'bg-wash text-primary hover:bg-wash-hover',
                  )}
                >
                  <span className={cn('h-1.5 w-1.5 rounded-pill', dotClass)} />
                  <span>{entry.name}</span>
                </motion.button>
              );
            })}
            {entries.length === 0 ? (
              <span className="inline-flex items-center gap-1.5 px-1 text-xs text-muted">
                <CapabilitiesIcon className="h-3.5 w-3.5" />
                <span>暂无扩展</span>
              </span>
            ) : null}
          </div>

          <IconButton
            label="刷新"
            tooltipSide="left"
            disabled={refreshing}
            onClick={() => void handleRefresh()}
          >
            <RefreshIcon className={cn('h-3.5 w-3.5', refreshing && 'animate-spin')} />
          </IconButton>
        </div>

        <AnimatePresence initial={false}>
          {selectedEntry ? (
            <ExtensionDetailDrawer
              key={selectedEntry.id}
              extensionId={selectedEntry.id}
              title={selectedEntry.name}
              services={selectedEntry.services}
              onClose={() => setSelectedId(null)}
            />
          ) : null}
        </AnimatePresence>
      </div>

      {/* Live Extension Signal Pulse */}
      {recentSignals.length > 0 ? (
        <div className="space-y-2">
          <AnimatePresence initial={false}>
            {recentSignals.map((sig) => (
              <motion.div
                key={sig.id}
                variants={ITEM_VARIANTS}
                initial="initial"
                animate="animate"
                transition={SPRING_FLUID}
                className="flex items-center justify-between gap-3 rounded-md bg-wash px-3.5 py-2.5"
              >
                <div className="min-w-0">
                  <p className="truncate font-mono text-2xs font-medium text-accent">{sig.name}</p>
                  <p className="mt-0.5 truncate text-xs text-secondary">
                    {summarizeSignalPayload(sig)}
                  </p>
                </div>
                <span className="shrink-0 font-mono text-2xs text-muted tabular-nums">
                  {formatSignalTime(sig.tsMs)}
                </span>
              </motion.div>
            ))}
          </AnimatePresence>
        </div>
      ) : entries.length > 0 ? (
        <EmptyState
          icon={<SignalIcon className="h-6 w-6" />}
          label="等待扩展信号"
          className="py-8"
        />
      ) : null}
    </ScrollArea>
  );
}
