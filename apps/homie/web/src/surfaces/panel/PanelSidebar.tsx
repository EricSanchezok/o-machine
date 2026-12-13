import { AnimatePresence, motion } from 'motion/react';
import { useEffect, useMemo, useRef } from 'react';
import { type PanelTabId, useHomieStore } from '@/bridge/store';
import { bindWindowDragSurface } from '@/bridge/windowDrag';
import { cn } from '@/design/cn';
import { SidebarToggleIcon } from '@/design/icons';
import { SPRING_SNAPPY } from '@/design/motion';
import { IconButton } from '@/design/primitives';
import { BotSidebar } from '@/features/bots/components/BotSidebar';
import { resolveLiveExtensionNavItems } from '@/features/extensions/views/registry';
import { MachineSwitcher } from '@/features/machines/MachineSwitcher';
import { isMacDesktopRuntime, MAC_TRAFFIC_LIGHT_CLEARANCE_PX } from '@/surfaces/panel/chrome';
import { PANEL_NAV_ITEMS, type PanelNavItem } from '@/surfaces/panel/navigation';

export interface PanelSidebarProps {
  onCollapse: () => void;
}

/**
 * Translucent macOS-style Control Center sidebar with native Overlay traffic-light clearance,
 * grouped navigation (`主要 / 能力 / 系统`), dynamic live L1 extension entries, and machine status.
 */
export function PanelSidebar({ onCollapse }: PanelSidebarProps) {
  const topBarRef = useRef<HTMLDivElement | null>(null);
  const activeTab = useHomieStore((s) => s.activeTab);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const runningBots = useHomieStore((s) => s.bots.runningCount);
  const hasUnreadSignal = useHomieStore((s) => s.hasUnreadSignal);
  const extensions = useHomieStore((s) => s.extensions);
  const workspace = useHomieStore((s) => s.workspace);
  const isMacDesktop = isMacDesktopRuntime();

  useEffect(() => {
    const bar = topBarRef.current;
    if (!bar) return;
    return bindWindowDragSurface(bar, {
      preventDefault: true,
      shouldIgnore: (clientX) => isMacDesktop && clientX < MAC_TRAFFIC_LIGHT_CLEARANCE_PX,
    });
  }, [isMacDesktop]);

  const primaryItems = PANEL_NAV_ITEMS.filter((i) => i.group === 'primary');
  const capabilityItems = PANEL_NAV_ITEMS.filter((i) => i.group === 'capabilities');
  const systemItems = PANEL_NAV_ITEMS.filter((i) => i.group === 'system');

  const liveExtItems = useMemo(
    () => resolveLiveExtensionNavItems(extensions, workspace),
    [extensions, workspace],
  );

  function renderCoreItem(item: PanelNavItem) {
    const Icon = item.icon;
    const isActive = activeTab === item.id;
    const badgeCount = item.id === 'bots' && runningBots > 0 ? runningBots : null;
    const showPulseDot = item.id === 'extensions' && hasUnreadSignal;

    return (
      <button
        key={item.id}
        type="button"
        onClick={() => setActiveTab(item.id)}
        className={cn(
          'group relative flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs font-medium transition-colors outline-none',
          isActive ? 'text-primary' : 'text-secondary hover:bg-wash hover:text-primary',
        )}
      >
        {isActive ? (
          <motion.span
            layoutId="homie-sidebar-active"
            transition={SPRING_SNAPPY}
            className="homie-row-luminous pointer-events-none absolute inset-0 rounded-sm"
          />
        ) : null}
        <span className="relative z-10 flex min-w-0 items-center gap-2.5">
          <Icon
            className={cn(
              'h-4 w-4 shrink-0 transition-colors',
              isActive ? 'text-accent' : 'text-muted group-hover:text-secondary',
            )}
          />
          <span className="truncate">{item.label}</span>
        </span>
        {badgeCount !== null ? (
          <span className="relative z-10 rounded-pill bg-ok-wash px-1.5 py-0.5 font-mono text-2xs font-medium text-ok tabular-nums">
            {badgeCount}
          </span>
        ) : showPulseDot ? (
          <span className="relative z-10 h-1.5 w-1.5 rounded-pill bg-accent" />
        ) : null}
      </button>
    );
  }

  return (
    <aside
      aria-label="主导航"
      className="relative z-20 flex h-full w-[212px] shrink-0 flex-col border-r border-hairline bg-sidebar select-none"
    >
      {/* Traffic-light clearance + Sidebar collapse button */}
      <div
        ref={topBarRef}
        className={cn(
          'flex h-13 shrink-0 cursor-grab items-center justify-end pr-2.5 active:cursor-grabbing',
          isMacDesktop ? 'pl-[82px]' : 'pl-3',
        )}
      >
        <IconButton label="收起侧栏" tooltipSide="right" onClick={onCollapse} className="h-7 w-7">
          <SidebarToggleIcon className="h-4 w-4" />
        </IconButton>
      </div>

      {/* Drill-in context switch: Main Navigation ↔ Bot Workspace Sidebar (single sidebar, zero nesting) */}
      <AnimatePresence mode="wait" initial={false}>
        {activeTab === 'bots' ? (
          <motion.div
            key="sidebar-bots"
            initial={{ opacity: 0, x: 8 }}
            animate={{ opacity: 1, x: 0 }}
            exit={{ opacity: 0, x: 8 }}
            transition={{ duration: 0.14, ease: [0.22, 1, 0.36, 1] }}
            className="flex min-h-0 flex-1 flex-col"
          >
            <BotSidebar />
          </motion.div>
        ) : (
          <motion.nav
            key="sidebar-main"
            initial={{ opacity: 0, x: -8 }}
            animate={{ opacity: 1, x: 0 }}
            exit={{ opacity: 0, x: -8 }}
            transition={{ duration: 0.14, ease: [0.22, 1, 0.36, 1] }}
            className="homie-scroll min-h-0 flex-1 space-y-4 overflow-y-auto px-2.5 pt-1 pb-3"
          >
            <div className="space-y-0.5">{primaryItems.map(renderCoreItem)}</div>

            <div className="space-y-1">
              <p className="px-2.5 text-2xs font-medium text-muted">能力</p>
              <div className="space-y-0.5">
                {capabilityItems.map(renderCoreItem)}
                {liveExtItems.map((ext) => {
                  const Icon = ext.icon;
                  const tabId: PanelTabId = `ext:${ext.slotId}`;
                  const isActive = activeTab === tabId;
                  const alertDot =
                    ext.health === 'failed'
                      ? { className: 'bg-err', title: '运行异常' }
                      : ext.health !== 'running'
                        ? { className: 'bg-warn', title: '状态异常' }
                        : null;
                  return (
                    <button
                      key={ext.slotId}
                      type="button"
                      onClick={() => setActiveTab(tabId)}
                      className={cn(
                        'group relative flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm py-1.5 pr-2.5 pl-4 text-left text-xs font-medium transition-colors outline-none',
                        isActive
                          ? 'text-primary'
                          : 'text-secondary hover:bg-wash hover:text-primary',
                      )}
                    >
                      {isActive ? (
                        <motion.span
                          layoutId="homie-sidebar-active"
                          transition={SPRING_SNAPPY}
                          className="homie-row-luminous pointer-events-none absolute inset-0 rounded-sm"
                        />
                      ) : null}
                      <span className="relative z-10 flex min-w-0 items-center gap-2">
                        <Icon
                          className={cn(
                            'h-3.5 w-3.5 shrink-0',
                            isActive ? 'text-accent' : 'text-muted group-hover:text-secondary',
                          )}
                        />
                        <span className="truncate">{ext.label}</span>
                      </span>
                      {alertDot ? (
                        <span
                          title={alertDot.title}
                          className={cn(
                            'relative z-10 h-1.5 w-1.5 shrink-0 rounded-pill',
                            alertDot.className,
                          )}
                        />
                      ) : null}
                    </button>
                  );
                })}
              </div>
            </div>

            <div className="space-y-1">
              <p className="px-2.5 text-2xs font-medium text-muted">系统</p>
              <div className="space-y-0.5">{systemItems.map(renderCoreItem)}</div>
            </div>
          </motion.nav>
        )}
      </AnimatePresence>

      {/* Bottom active machine switcher */}
      <div className="shrink-0 border-t border-hairline p-2">
        <MachineSwitcher />
      </div>
    </aside>
  );
}
