import type { ComponentType } from 'react';
import type { PanelTabId } from '@/bridge/store';
import {
  BotsIcon,
  CapabilitiesIcon,
  ChatIcon,
  ModelsIcon,
  OverviewIcon,
  PreferencesIcon,
  ServerIcon,
} from '@/design/icons';

export type CorePanelTabId =
  | 'chat'
  | 'bots'
  | 'overview'
  | 'extensions'
  | 'machines'
  | 'models'
  | 'settings';

export interface PanelNavItem {
  id: CorePanelTabId;
  label: string;
  shortcut: string;
  group: 'primary' | 'capabilities' | 'system';
  icon: ComponentType<{ className?: string }>;
}

export const PANEL_NAV_ITEMS: readonly PanelNavItem[] = [
  { id: 'chat', label: '对话', shortcut: '⌘1', group: 'primary', icon: ChatIcon },
  { id: 'bots', label: '分身', shortcut: '⌘2', group: 'primary', icon: BotsIcon },
  { id: 'overview', label: '概览', shortcut: '⌘3', group: 'primary', icon: OverviewIcon },
  {
    id: 'extensions',
    label: '扩展中心',
    shortcut: '⌘4',
    group: 'capabilities',
    icon: CapabilitiesIcon,
  },
  { id: 'machines', label: '主机', shortcut: '⌘5', group: 'system', icon: ServerIcon },
  { id: 'models', label: '模型', shortcut: '⌘6', group: 'system', icon: ModelsIcon },
  { id: 'settings', label: '设置', shortcut: '⌘7', group: 'system', icon: PreferencesIcon },
];

export function resolveCoreNavItem(tab: PanelTabId): PanelNavItem | undefined {
  return PANEL_NAV_ITEMS.find((item) => item.id === tab);
}
