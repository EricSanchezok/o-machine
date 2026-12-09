import { Bot, Link2, MessageCircle, Puzzle, Settings } from 'lucide-react';
import type { ComponentType } from 'react';
import type { PanelTabId } from '@/bridge/store';

export interface PanelNavItem {
  id: PanelTabId;
  label: string;
  shortcut: string;
  icon: ComponentType<{ className?: string }>;
}

export const PANEL_NAV_ITEMS: PanelNavItem[] = [
  { id: 'chat', label: 'Chat', shortcut: '1', icon: MessageCircle },
  { id: 'bots', label: 'Bots', shortcut: '2', icon: Bot },
  { id: 'extensions', label: 'Extensions', shortcut: '3', icon: Puzzle },
  { id: 'pairing', label: 'Pairing', shortcut: '4', icon: Link2 },
  { id: 'settings', label: 'Settings', shortcut: '5', icon: Settings },
];
