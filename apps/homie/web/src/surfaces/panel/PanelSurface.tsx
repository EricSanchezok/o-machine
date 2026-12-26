import { Tooltip } from '@base-ui/react/tooltip';
import { AnimatePresence, MotionConfig, motion } from 'motion/react';
import { lazy, Suspense, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { homieBridge } from '@/bridge/client';
import { activePairingKey } from '@/bridge/machineScope';
import { type PanelTabId, selectActiveMachineName, useHomieStore } from '@/bridge/store';
import { useHomieSurfaceSync } from '@/bridge/useHomieSurfaceSync';
import { AttachmentSession, useAttachmentPreviewStore } from '@/design/attachmentPreview';
import { ErrorBoundary } from '@/design/ErrorBoundary';
import { DarkThemeIcon, DndIcon, IconContext, LightThemeIcon, SkinIcon } from '@/design/icons';
import { VIEW_VARIANTS } from '@/design/motion';
import {
  Button,
  type CommandItemSpec,
  CommandMenu,
  HomieToaster,
  Skeleton,
} from '@/design/primitives';
import { HOMIE_SKINS } from '@/design/skins';
import { BotsView } from '@/features/bots/BotsView';
import { newBotDraftKey, useBotWorkspaceStore } from '@/features/bots/botWorkspaceStore';
import { ChatView } from '@/features/chat/ChatView';
import { ExtensionViewHost } from '@/features/extensions/views/ExtensionViewHost';
import { resolveLiveExtensionNavItems } from '@/features/extensions/views/registry';
import { MachinesView } from '@/features/machines/MachinesView';
import { SettingsView } from '@/features/settings/SettingsView';
import { AmbientAura } from '@/surfaces/panel/AmbientAura';
import { PANEL_SIDEBAR_TRANSITION } from '@/surfaces/panel/chrome';
import { PANEL_NAV_ITEMS } from '@/surfaces/panel/navigation';
import { PanelSidebar } from '@/surfaces/panel/PanelSidebar';
import { PanelTopBar } from '@/surfaces/panel/PanelTopBar';

const OverviewView = lazy(() => import('@/features/overview/OverviewView'));
const ModelsView = lazy(() => import('@/features/models/ModelsView'));
const ExtensionsHubView = lazy(() => import('@/features/extensions/ExtensionsHubView'));
const AttachmentPreviewHost = lazy(() => import('@/design/AttachmentPreviewHost'));

const SIDEBAR_AUTO_COLLAPSE_PX = 680;

function LazyViewFallback() {
  return (
    <div className="mx-auto max-w-4xl space-y-4 p-6">
      <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
        <Skeleton className="h-24 rounded-lg" />
        <Skeleton className="h-24 rounded-lg" />
        <Skeleton className="h-24 rounded-lg" />
        <Skeleton className="h-24 rounded-lg" />
      </div>
      <Skeleton className="h-56 rounded-lg" />
    </div>
  );
}

function renderTabView(tab: PanelTabId) {
  if (tab.startsWith('ext:')) {
    return <ExtensionViewHost slotId={tab.slice(4)} />;
  }
  switch (tab) {
    case 'chat':
      return <ChatView />;
    case 'bots':
      return <BotsView />;
    case 'overview':
      return (
        <Suspense fallback={<LazyViewFallback />}>
          <OverviewView />
        </Suspense>
      );
    case 'extensions':
      return (
        <Suspense fallback={<LazyViewFallback />}>
          <ExtensionsHubView />
        </Suspense>
      );
    case 'machines':
      return <MachinesView />;
    case 'models':
      return (
        <Suspense fallback={<LazyViewFallback />}>
          <ModelsView />
        </Suspense>
      );
    case 'settings':
      return <SettingsView />;
  }
}

export function PanelSurface() {
  const startup = useHomieSurfaceSync('panel');

  const activeTab = useHomieStore((s) => s.activeTab);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const activeMachineName = useHomieStore(selectActiveMachineName);
  const pairingKey = useHomieStore((s) => activePairingKey(s.machine));
  const extensionSnapshot = useHomieStore((s) => s.extensions);
  const workspace = useHomieStore((s) => s.workspace);
  const commandOpen = useHomieStore((s) => s.commandOpen);
  const setCommandOpen = useHomieStore((s) => s.setCommandOpen);
  const theme = useHomieStore((s) => s.settings.preferences.theme);
  const panelSkin = useHomieStore((s) => s.settings.preferences.panelSkin);
  const dnd = useHomieStore((s) => s.settings.preferences.dnd);
  const patchSettings = useHomieStore((s) => s.patchSettings);
  const session = useHomieStore((s) => s.machine.session);
  const hasAttachmentPreview = useAttachmentPreviewStore((s) => s.active !== null);

  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(() =>
    typeof window !== 'undefined' ? window.innerWidth < SIDEBAR_AUTO_COLLAPSE_PX : false,
  );
  const userToggledSidebarRef = useRef(false);

  // Tell the desktop host whether Panel is currently displaying the primary `chat` view so Pet
  // suppresses duplicate reply bubbles while keeping all live avatar animations active.
  useEffect(() => {
    void homieBridge.setPanelChatActive(activeTab === 'chat');
    if (activeTab !== 'bots') {
      const staged = useHomieStore.getState().draftUploadIds[newBotDraftKey(activeMachineName)];
      useBotWorkspaceStore
        .getState()
        .reconcileOnTabExit(activeMachineName, Boolean(staged?.length));
      void useHomieStore
        .getState()
        .openBot(null)
        .catch(() => {});
    }
  }, [activeMachineName, activeTab]);

  // Reset Bot workspace UI selection cleanly whenever switching paired O-Machine servers.
  useEffect(
    () =>
      useHomieStore.subscribe((current, previous) => {
        if (
          current.machine !== previous.machine &&
          activePairingKey(previous.machine) !== activePairingKey(current.machine)
        ) {
          useBotWorkspaceStore.getState().resetForMachineSwitch();
          useAttachmentPreviewStore.getState().closePreview();
        }
      }),
    [],
  );

  // Redirect off an extension sub-page if that extension is disabled/uninstalled while open.
  useEffect(() => {
    if (!activeTab.startsWith('ext:')) return;
    if (extensionSnapshot.extensions.length > 0) {
      const slotId = activeTab.slice(4);
      const liveItems = resolveLiveExtensionNavItems(extensionSnapshot, workspace);
      if (!liveItems.some((item) => item.slotId === slotId)) {
        setActiveTab('extensions');
      }
    }
  }, [activeTab, extensionSnapshot, setActiveTab, workspace]);

  useEffect(() => {
    function handleResize() {
      if (userToggledSidebarRef.current) return;
      setSidebarCollapsed(window.innerWidth < SIDEBAR_AUTO_COLLAPSE_PX);
    }
    window.addEventListener('resize', handleResize);
    return () => window.removeEventListener('resize', handleResize);
  }, []);

  useEffect(() => {
    let escapeBlockedByOverlay = false;

    function handleKeyDownCapture(ev: KeyboardEvent) {
      if (ev.key !== 'Escape') return;
      escapeBlockedByOverlay =
        useHomieStore.getState().commandOpen ||
        Boolean(
          document.querySelector('[data-open], [role="dialog"], [data-recording-shortcut="true"]'),
        );
    }

    function handleKeyDown(ev: KeyboardEvent) {
      const mod = ev.metaKey || ev.ctrlKey;
      if (mod && ev.key.toLowerCase() === 'k') {
        ev.preventDefault();
        setCommandOpen(!useHomieStore.getState().commandOpen);
        return;
      }
      if (mod && ev.key.toLowerCase() === 'b') {
        ev.preventDefault();
        userToggledSidebarRef.current = true;
        setSidebarCollapsed((v) => !v);
        return;
      }
      if (mod && ['1', '2', '3', '4', '5', '6', '7'].includes(ev.key)) {
        ev.preventDefault();
        const idx = Number(ev.key) - 1;
        const target = PANEL_NAV_ITEMS[idx];
        if (target) setActiveTab(target.id);
        return;
      }
      if (ev.key === 'Escape') {
        const blocked = escapeBlockedByOverlay;
        escapeBlockedByOverlay = false;
        if (blocked || ev.defaultPrevented || useHomieStore.getState().commandOpen) {
          return;
        }
        void homieBridge.hidePanel();
      }
    }
    window.addEventListener('keydown', handleKeyDownCapture, true);
    window.addEventListener('keydown', handleKeyDown);
    return () => {
      window.removeEventListener('keydown', handleKeyDownCapture, true);
      window.removeEventListener('keydown', handleKeyDown);
    };
  }, [setActiveTab, setCommandOpen]);

  const commandItems = useMemo<CommandItemSpec[]>(
    () => [
      ...PANEL_NAV_ITEMS.map((item) => {
        const Icon = item.icon;
        return {
          id: `nav-${item.id}`,
          label: item.label,
          group: '视图',
          shortcut: item.shortcut,
          icon: <Icon className="h-3.5 w-3.5" />,
          onSelect: () => setActiveTab(item.id),
        };
      }),
      {
        id: 'action-toggle-theme',
        label: theme === 'dark' ? '浅色外观' : '深色外观',
        group: '外观',
        icon:
          theme === 'dark' ? (
            <LightThemeIcon className="h-3.5 w-3.5" />
          ) : (
            <DarkThemeIcon className="h-3.5 w-3.5" />
          ),
        onSelect: () => {
          const next = theme === 'dark' ? 'light' : 'dark';
          void patchSettings({ theme: next });
        },
      },
      ...HOMIE_SKINS.filter((entry) => entry.id !== panelSkin).map((entry) => ({
        id: `skin-${entry.id}`,
        label: `切换皮肤 · ${entry.label}`,
        group: '外观',
        icon: <SkinIcon className="h-3.5 w-3.5" />,
        onSelect: () => {
          void patchSettings({ panelSkin: entry.id });
        },
      })),
      {
        id: 'action-toggle-dnd',
        label: dnd ? '关闭勿扰' : '开启勿扰',
        group: '陪伴',
        icon: <DndIcon className="h-3.5 w-3.5" />,
        onSelect: () => {
          const next = !dnd;
          void patchSettings({ dnd: next });
          toast(next ? '已进入勿扰休眠' : '已恢复提醒');
        },
      },
    ],
    [dnd, panelSkin, patchSettings, setActiveTab, theme],
  );

  return (
    <MotionConfig reducedMotion="user">
      <IconContext.Provider value={{ weight: 'fill', mirrored: false }}>
        <Tooltip.Provider delay={260}>
          <div className="homie-panel-shell relative flex h-full w-full overflow-hidden bg-canvas text-primary">
            <AmbientAura />

            <AnimatePresence initial={false}>
              {!sidebarCollapsed ? (
                <motion.div
                  key="sidebar"
                  initial={{ width: 0, opacity: 0 }}
                  animate={{ width: 212, opacity: 1 }}
                  exit={{ width: 0, opacity: 0 }}
                  transition={PANEL_SIDEBAR_TRANSITION}
                  className="h-full shrink-0 overflow-hidden"
                >
                  <PanelSidebar
                    onCollapse={() => {
                      userToggledSidebarRef.current = true;
                      setSidebarCollapsed(true);
                    }}
                  />
                </motion.div>
              ) : null}
            </AnimatePresence>

            <div className="relative z-10 flex min-w-0 flex-1 flex-col overflow-hidden bg-content">
              <PanelTopBar
                sidebarCollapsed={sidebarCollapsed}
                onExpandSidebar={() => {
                  userToggledSidebarRef.current = true;
                  setSidebarCollapsed(false);
                }}
              />

              <main className="relative min-h-0 flex-1 overflow-hidden">
                {/* Drop the previous editor immediately on a pairing change, including during exit motion. */}
                <AnimatePresence key={pairingKey} mode="wait" initial={false}>
                  <motion.div
                    key={activeTab}
                    variants={VIEW_VARIANTS}
                    initial="initial"
                    animate="animate"
                    exit="exit"
                    className="h-full w-full"
                  >
                    <ErrorBoundary
                      resetKey={activeTab}
                      onFallbackAction={
                        activeTab !== 'chat' ? () => setActiveTab('chat') : undefined
                      }
                      fallbackActionLabel="返回对话"
                    >
                      <AttachmentSession value={session}>
                        {startup.failed ? (
                          <div
                            role="alert"
                            className="flex h-full flex-col items-center justify-center gap-3 text-sm text-secondary"
                          >
                            <span>暂时无法加载，正在重新连接。</span>
                            <Button onClick={startup.retry}>立即重试</Button>
                          </div>
                        ) : (
                          renderTabView(activeTab)
                        )}
                      </AttachmentSession>
                    </ErrorBoundary>
                  </motion.div>
                </AnimatePresence>
              </main>
            </div>

            <CommandMenu open={commandOpen} onOpenChange={setCommandOpen} items={commandItems} />
            {hasAttachmentPreview ? (
              <Suspense fallback={null}>
                <AttachmentPreviewHost />
              </Suspense>
            ) : null}
            <HomieToaster />
          </div>
        </Tooltip.Provider>
      </IconContext.Provider>
    </MotionConfig>
  );
}
