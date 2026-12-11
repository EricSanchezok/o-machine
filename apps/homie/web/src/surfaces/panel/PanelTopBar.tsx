import { useEffect, useRef } from 'react';
import { useHomieStore } from '@/bridge/store';
import { bindWindowDragSurface } from '@/bridge/windowDrag';
import { cn } from '@/design/cn';
import { CommandKeyIcon, SidebarToggleIcon } from '@/design/icons';
import { IconButton } from '@/design/primitives';
import { resolveExtensionSlotMeta } from '@/features/extensions/views/registry';
import { MachineSwitcher } from '@/features/machines/MachineSwitcher';
import { resolveCoreNavItem } from '@/surfaces/panel/navigation';
import { isMacDesktopRuntime } from '@/surfaces/panel/PanelSidebar';

const MAC_TRAFFIC_LIGHT_CLEARANCE_PX = 80;

export interface PanelTopBarProps {
  sidebarCollapsed: boolean;
  onExpandSidebar: () => void;
}

/**
 * Clean draggable title bar spanning the right workspace pane.
 * Absorbs macOS traffic-light clearance automatically whenever the sidebar is collapsed.
 */
export function PanelTopBar({ sidebarCollapsed, onExpandSidebar }: PanelTopBarProps) {
  const headerRef = useRef<HTMLElement | null>(null);
  const activeTab = useHomieStore((s) => s.activeTab);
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

  return (
    <header
      ref={headerRef}
      className={cn(
        'relative z-20 flex h-13 shrink-0 cursor-grab items-center justify-between border-b border-hairline pr-4 select-none active:cursor-grabbing',
        sidebarCollapsed ? (isMacDesktop ? 'pl-[82px]' : 'pl-3') : 'pl-5',
      )}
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
    </header>
  );
}
