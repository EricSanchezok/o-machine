import { Tooltip } from '@base-ui/react/tooltip';
import { Command as CommandIcon, Moon, Sun } from 'lucide-react';
import { AnimatePresence, motion } from 'motion/react';
import { useEffect, useMemo } from 'react';
import { toast } from 'sonner';
import { homieBridge } from '@/bridge/client';
import { type PanelTabId, useHomieStore } from '@/bridge/store';
import {
  Badge,
  Button,
  type CommandItemSpec,
  CommandMenu,
  HomieToaster,
  IconButton,
} from '@/design/primitives';
import { BotsView } from '@/features/bots/BotsView';
import { ChatView } from '@/features/chat/ChatView';
import { ExtensionsView } from '@/features/extensions/ExtensionsView';
import { PairingView } from '@/features/pairing/PairingView';
import { SettingsView } from '@/features/settings/SettingsView';
import { PANEL_NAV_ITEMS } from '@/surfaces/panel/navigation';

function renderTabView(tab: PanelTabId) {
  switch (tab) {
    case 'chat':
      return <ChatView />;
    case 'bots':
      return <BotsView />;
    case 'extensions':
      return <ExtensionsView />;
    case 'pairing':
      return <PairingView />;
    case 'settings':
      return <SettingsView />;
  }
}

export function PanelSurface() {
  const activeTab = useHomieStore((s) => s.activeTab);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const commandOpen = useHomieStore((s) => s.commandOpen);
  const setCommandOpen = useHomieStore((s) => s.setCommandOpen);
  const avatar = useHomieStore((s) => s.avatar);
  const bots = useHomieStore((s) => s.bots);
  const settings = useHomieStore((s) => s.settings);
  const updateSettings = useHomieStore((s) => s.updateSettings);
  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);

  useEffect(() => {
    void hydrate();
    let cleanup: (() => void) | undefined;
    void subscribe().then((unlisten) => {
      cleanup = unlisten;
    });
    return () => cleanup?.();
  }, [hydrate, subscribe]);

  useEffect(() => {
    function handleKeyDown(ev: KeyboardEvent) {
      if ((ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === 'k') {
        ev.preventDefault();
        setCommandOpen(!useHomieStore.getState().commandOpen);
        return;
      }
      if (ev.key === 'Escape' && !useHomieStore.getState().commandOpen) {
        void homieBridge.hidePanel();
      }
    }
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [setCommandOpen]);

  const commandItems = useMemo<CommandItemSpec[]>(
    () => [
      ...PANEL_NAV_ITEMS.map((item) => {
        const Icon = item.icon;
        return {
          id: `nav-${item.id}`,
          label: `Open ${item.label}`,
          group: 'Navigation',
          shortcut: item.shortcut,
          icon: <Icon className="h-3.5 w-3.5" />,
          onSelect: () => setActiveTab(item.id),
        };
      }),
      {
        id: 'action-toggle-theme',
        label:
          settings.preferences.theme === 'dark' ? 'Switch to Light Theme' : 'Switch to Dark Theme',
        group: 'Appearance',
        icon:
          settings.preferences.theme === 'dark' ? (
            <Sun className="h-3.5 w-3.5" />
          ) : (
            <Moon className="h-3.5 w-3.5" />
          ),
        onSelect: () => {
          const next = settings.preferences.theme === 'dark' ? 'light' : 'dark';
          void updateSettings({ theme: next });
          toast.success(`Theme switched to ${next}`);
        },
      },
      {
        id: 'action-toggle-dnd',
        label: settings.preferences.dnd ? 'Disable Do Not Disturb' : 'Enable Do Not Disturb',
        group: 'Companion',
        onSelect: () => {
          const next = !settings.preferences.dnd;
          void updateSettings({ dnd: next });
          toast.info(next ? 'Homie is now in Do Not Disturb mode' : 'Do Not Disturb disabled');
        },
      },
    ],
    [setActiveTab, settings.preferences.dnd, settings.preferences.theme, updateSettings],
  );

  const connectionTone =
    avatar.connection === 'connected'
      ? 'ok'
      : avatar.connection === 'reconnecting'
        ? 'warn'
        : 'neutral';

  return (
    <Tooltip.Provider delay={200}>
      <div className="flex h-full w-full overflow-hidden bg-canvas text-primary">
        {/* Narrow left icon rail */}
        <aside className="flex w-13 shrink-0 flex-col items-center justify-between border-r border-border-subtle bg-subtle py-3">
          <nav aria-label="Panel sections" className="flex flex-col items-center gap-1.5">
            {PANEL_NAV_ITEMS.map((item) => {
              const Icon = item.icon;
              const isActive = activeTab === item.id;
              return (
                <div key={item.id} className="relative">
                  {isActive ? (
                    <motion.div
                      layoutId="homie-nav-active"
                      transition={{ type: 'spring', stiffness: 460, damping: 32 }}
                      className="absolute inset-0 rounded-md bg-elevated shadow-sm ring-1 ring-border-subtle"
                    />
                  ) : null}
                  <IconButton
                    label={item.label}
                    active={isActive}
                    onClick={() => setActiveTab(item.id)}
                  >
                    <Icon className="relative z-10 h-4 w-4" />
                  </IconButton>
                </div>
              );
            })}
          </nav>

          <IconButton label="Command Palette (Cmd+K)" onClick={() => setCommandOpen(true)}>
            <CommandIcon className="h-4 w-4" />
          </IconButton>
        </aside>

        {/* Main view column */}
        <div className="flex min-w-0 flex-1 flex-col">
          <header className="flex h-11 shrink-0 items-center justify-between gap-2 border-b border-border-subtle px-3.5">
            <div className="flex items-center gap-2">
              <span className="text-sm font-semibold text-primary">Homie</span>
              <Badge tone={connectionTone}>{avatar.connection}</Badge>
              {bots.runningCount > 0 ? (
                <Badge tone="accent">{bots.runningCount} bot running</Badge>
              ) : null}
            </div>
            <Button variant="ghost" size="sm" onClick={() => setCommandOpen(true)}>
              <CommandIcon className="h-3 w-3" />
              <span>K</span>
            </Button>
          </header>

          <main className="min-h-0 flex-1 overflow-hidden p-3.5">
            <AnimatePresence mode="wait">
              <motion.div
                key={activeTab}
                initial={{ opacity: 0, y: 4 }}
                animate={{ opacity: 1, y: 0 }}
                exit={{ opacity: 0, y: -4 }}
                transition={{ duration: 0.14 }}
                className="h-full"
              >
                {renderTabView(activeTab)}
              </motion.div>
            </AnimatePresence>
          </main>
        </div>

        <CommandMenu open={commandOpen} onOpenChange={setCommandOpen} items={commandItems} />
        <HomieToaster />
      </div>
    </Tooltip.Provider>
  );
}
