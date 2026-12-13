import { isTauriRuntime } from '@/bridge/client';

/** Horizontal clearance reserved for macOS native Overlay traffic lights (`x: 16..76pt`). */
export const MAC_TRAFFIC_LIGHT_CLEARANCE_PX = 80;

/** Shared critically damped transition for sidebar collapse/expand & topbar clearance lockstep. */
export const PANEL_SIDEBAR_TRANSITION = {
  duration: 0.18,
  ease: [0.22, 1, 0.36, 1] as const,
};

export function isMacDesktopRuntime(): boolean {
  return (
    isTauriRuntime() &&
    typeof navigator !== 'undefined' &&
    /Mac/i.test(navigator.userAgent || navigator.platform)
  );
}
