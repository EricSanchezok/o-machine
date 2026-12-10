import { motion } from 'motion/react';
import { useEffect, useRef } from 'react';
import { isTauriRuntime } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { bindWindowDragSurface } from '@/bridge/windowDrag';
import { cn } from '@/design/cn';
import { SPRING_SNAPPY } from '@/design/motion';
import { IconButton } from '@/design/primitives';
import { MachinePopover } from '@/features/machine/MachinePopover';
import { PANEL_NAV_ITEMS } from '@/surfaces/panel/navigation';

const MAC_TRAFFIC_LIGHT_CLEARANCE_PX = 80;

function isMacDesktopRuntime(): boolean {
  return (
    isTauriRuntime() &&
    typeof navigator !== 'undefined' &&
    /Mac/i.test(navigator.userAgent || navigator.platform)
  );
}

/**
 * Minimal top bar integrated with macOS native Overlay traffic lights:
 * Left: native traffic lights clearance + live presence popover | Center: open drag grip | Right: 4 soft-solid icons.
 */
export function PanelHeader() {
  const headerRef = useRef<HTMLElement | null>(null);
  const activeTab = useHomieStore((s) => s.activeTab);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const runningBots = useHomieStore((s) => s.bots.runningCount);
  const hasUnreadSignal = useHomieStore((s) => s.hasUnreadSignal);
  const isMacDesktop = isMacDesktopRuntime();

  useEffect(() => {
    const header = headerRef.current;
    if (!header) return;
    return bindWindowDragSurface(header, {
      preventDefault: true,
      shouldIgnore: (clientX) => isMacDesktop && clientX < MAC_TRAFFIC_LIGHT_CLEARANCE_PX,
    });
  }, [isMacDesktop]);

  return (
    <header
      ref={headerRef}
      className={cn(
        'relative z-20 flex h-13 shrink-0 cursor-grab items-center justify-between select-none active:cursor-grabbing',
        isMacDesktop ? 'pr-4 pl-[82px]' : 'px-4',
      )}
    >
      <div className="flex items-center">
        <MachinePopover />
      </div>

      {/* Wide calm center intentionally left open as window drag grip */}
      <div className="h-full flex-1" />

      <nav aria-label="视图切换" className="relative flex items-center gap-0.5">
        {PANEL_NAV_ITEMS.map((item) => {
          const Icon = item.icon;
          const isActive = activeTab === item.id;
          const dotTone =
            item.id === 'bots' && runningBots > 0
              ? 'ok'
              : item.id === 'extensions' && hasUnreadSignal
                ? 'accent'
                : undefined;

          return (
            <div key={item.id} className="relative">
              {isActive ? (
                <motion.div
                  layoutId="homie-nav-puddle"
                  transition={SPRING_SNAPPY}
                  className="homie-row-luminous pointer-events-none absolute inset-0 rounded-pill"
                />
              ) : null}
              <IconButton
                label={`${item.label} ${item.shortcut}`}
                active={isActive}
                dotTone={dotTone}
                tooltipSide="bottom"
                onClick={() => setActiveTab(item.id)}
              >
                <Icon
                  className={cn(
                    'relative z-10 h-4.5 w-4.5 transition-opacity',
                    isActive ? 'opacity-100' : 'opacity-65 group-hover:opacity-100',
                  )}
                />
              </IconButton>
            </div>
          );
        })}
      </nav>
    </header>
  );
}
