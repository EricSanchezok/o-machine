import { AnimatePresence, motion } from 'motion/react';
import { useEffect, useRef } from 'react';
import type { ChatPresenceKind } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { bindWindowDragSurface } from '@/bridge/windowDrag';
import { CommandKeyIcon, SidebarToggleIcon } from '@/design/icons';
import { SPRING_FLUID } from '@/design/motion';
import { IconButton } from '@/design/primitives';
import { resolveExtensionSlotMeta } from '@/features/extensions/views/registry';
import { MachineSwitcher } from '@/features/machines/MachineSwitcher';
import {
  isMacDesktopRuntime,
  MAC_TRAFFIC_LIGHT_CLEARANCE_PX,
  PANEL_SIDEBAR_TRANSITION,
} from '@/surfaces/panel/chrome';
import { resolveCoreNavItem } from '@/surfaces/panel/navigation';

export interface PanelTopBarProps {
  sidebarCollapsed: boolean;
  onExpandSidebar: () => void;
}

function formatPresenceLabel(activeCount: number, kind: ChatPresenceKind): string | null {
  if (activeCount <= 0) return null;
  if (activeCount > 1) return `处理 ${activeCount} 条消息中…`;
  if (kind === 'working') return '正在查阅…';
  if (kind === 'replying') return '正在回复…';
  return '正在思考…';
}

/**
 * Clean draggable title bar spanning the right workspace pane.
 * Transitions left clearance in lockstep with sidebar collapse/expand so the title never crosses
 * underneath macOS native Overlay traffic lights.
 */
export function PanelTopBar({ sidebarCollapsed, onExpandSidebar }: PanelTopBarProps) {
  const headerRef = useRef<HTMLElement | null>(null);
  const activeTab = useHomieStore((s) => s.activeTab);
  const activeCount = useHomieStore((s) => s.chat.activity.activeCount);
  const presenceKind = useHomieStore((s) => s.chat.activity.kind);
  const setCommandOpen = useHomieStore((s) => s.setCommandOpen);
  const isMacDesktop = isMacDesktopRuntime();

  useEffect(() => {
    const header = headerRef.current;
    if (!header) return;
    return bindWindowDragSurface(header, {
      preventDefault: true,
      shouldIgnore: (clientX) =>
        sidebarCollapsed && isMacDesktop && clientX < MAC_TRAFFIC_LIGHT_CLEARANCE_PX,
    });
  }, [isMacDesktop, sidebarCollapsed]);

  const title = (() => {
    if (activeTab.startsWith('ext:')) {
      const slotId = activeTab.slice(4);
      return resolveExtensionSlotMeta(slotId)?.label ?? slotId;
    }
    return resolveCoreNavItem(activeTab)?.label ?? 'Homie';
  })();

  const presenceLabel =
    activeTab === 'chat' ? formatPresenceLabel(activeCount, presenceKind) : null;
  const targetPaddingLeft = sidebarCollapsed ? (isMacDesktop ? 82 : 12) : 20;

  return (
    <motion.header
      ref={headerRef}
      initial={false}
      animate={{ paddingLeft: targetPaddingLeft }}
      transition={PANEL_SIDEBAR_TRANSITION}
      className="relative z-20 flex h-13 shrink-0 cursor-grab items-center justify-between border-b border-hairline pr-4 select-none active:cursor-grabbing"
    >
      <div className="flex min-w-0 items-center gap-2">
        {sidebarCollapsed ? (
          <>
            <IconButton
              label="展开侧栏"
              tooltipSide="bottom"
              onClick={onExpandSidebar}
              className="h-7 w-7"
            >
              <SidebarToggleIcon className="h-4 w-4" />
            </IconButton>
            <MachineSwitcher compact />
            <span aria-hidden="true" className="text-muted">
              /
            </span>
          </>
        ) : null}
        <h1 className="truncate text-sm font-semibold text-primary">{title}</h1>
        <AnimatePresence initial={false}>
          {presenceLabel ? (
            <motion.span
              key={presenceLabel}
              initial={{ opacity: 0, y: 2 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -2 }}
              transition={SPRING_FLUID}
              className="inline-flex shrink-0 items-center gap-1.5 text-2xs font-medium text-muted"
            >
              <span className="h-1.5 w-1.5 rounded-pill bg-accent" />
              <span>{presenceLabel}</span>
            </motion.span>
          ) : null}
        </AnimatePresence>
      </div>

      {/* Calm open drag grip */}
      <div className="h-full flex-1" />

      <button
        type="button"
        onClick={() => setCommandOpen(true)}
        className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-pill bg-wash px-2.5 text-2xs font-medium text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
      >
        <CommandKeyIcon className="h-3 w-3" />
        <span>K</span>
      </button>
    </motion.header>
  );
}
