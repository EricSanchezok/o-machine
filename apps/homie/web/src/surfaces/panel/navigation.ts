import type { ComponentType } from 'react';
import type { PanelTabId } from '@/bridge/store';
import { BotsIcon, CapabilitiesIcon, ChatIcon, PreferencesIcon } from '@/design/icons';

export interface PanelNavItem {
  id: PanelTabId;
  label: string;
  shortcut: string;
  icon: ComponentType<{ className?: string }>;
}

/** Curated 4-icon navigation cluster using soft-solid glyphs (iOS / Things 3 style, zero AI clichés). */
export const PANEL_NAV_ITEMS: readonly PanelNavItem[] = [
  { id: 'chat', label: '对话', shortcut: '⌘1', icon: ChatIcon },
  { id: 'bots', label: '分身', shortcut: '⌘2', icon: BotsIcon },
  { id: 'extensions', label: '能力', shortcut: '⌘3', icon: CapabilitiesIcon },
  { id: 'settings', label: '偏好', shortcut: '⌘4', icon: PreferencesIcon },
];
