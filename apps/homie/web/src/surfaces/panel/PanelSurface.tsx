import { Tooltip } from '@base-ui/react/tooltip';
import { AnimatePresence, MotionConfig, motion, useAnimationControls } from 'motion/react';
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { homieBridge } from '@/bridge/client';
import { type PanelTabId, useHomieStore } from '@/bridge/store';
import { DarkThemeIcon, DndIcon, IconContext, LightThemeIcon, SkinIcon } from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY, VIEW_VARIANTS } from '@/design/motion';
import { type CommandItemSpec, CommandMenu, HomieToaster, Skeleton } from '@/design/primitives';
import { HOMIE_SKINS } from '@/design/skins';
import { BotsView } from '@/features/bots/BotsView';
import { ChatView } from '@/features/chat/ChatView';
import { resolveLiveExtensionNavItems } from '@/features/extensions/views/registry';
import { MachinesView } from '@/features/machines/MachinesView';
import { SettingsView } from '@/features/settings/SettingsView';
import { AmbientAura } from '@/surfaces/panel/AmbientAura';
import { PANEL_NAV_ITEMS } from '@/surfaces/panel/navigation';
import { PanelSidebar } from '@/surfaces/panel/PanelSidebar';
import { PanelTopBar } from '@/surfaces/panel/PanelTopBar';

const OverviewView = lazy(() => import('@/features/overview/OverviewView'));
const ModelsView = lazy(() => import('@/features/models/ModelsView'));
const ExtensionsHubView = lazy(() => import('@/features/extensions/ExtensionsHubView'));
const ExtensionViewHost = lazy(() => import('@/features/extensions/views/ExtensionViewHost'));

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
    return (
      <Suspense fallback={<LazyViewFallback />}>
        <ExtensionViewHost slotId={tab.slice(4)} />
      </Suspense>
    );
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
  const panelOpen = useHomieStore((s) => s.panelOpen);
  const activeTab = useHomieStore((s) => s.activeTab);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const activeMachine = useHomieStore((s) => s.machine.activeMachine);
  const extensions = useHomieStore((s) => s.extensions);
  const workspace = useHomieStore((s) => s.workspace);
  const commandOpen = useHomieStore((s) => s.commandOpen);
  const setCommandOpen = useHomieStore((s) => s.setCommandOpen);
  const theme = useHomieStore((s) => s.settings.preferences.theme);
  const panelSkin = useHomieStore((s) => s.settings.preferences.panelSkin);
  const dnd = useHomieStore((s) => s.settings.preferences.dnd);
  const patchSettings = useHomieStore((s) => s.patchSettings);
  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);

  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(() =>
    typeof window !== 'undefined' ? window.innerWidth < SIDEBAR_AUTO_COLLAPSE_PX : false,
  );
  const userToggledSidebarRef = useRef(false);

  const surfaceControls = useAnimationControls();
  const hideTimerRef = useRef<number | null>(null);
  const prevPanelOpenRef = useRef(false);
  const prevActiveMachineRef = useRef<string | null>(activeMachine);

  // Guard against stale extension sub-pages when switching O-Machine hosts or disabling an extension.
  useEffect(() => {
    const prevMachine = prevActiveMachineRef.current;
    prevActiveMachineRef.current = activeMachine;
    if (!activeTab.startsWith('ext:')) return;

    if (prevMachine !== null && prevMachine !== activeMachine) {
      setActiveTab('chat');
      return;
    }

    if (extensions.extensions.length > 0) {
      const slotId = activeTab.slice(4);
      const liveItems = resolveLiveExtensionNavItems(extensions, workspace);
      if (!liveItems.some((item) => item.slotId === slotId)) {
        setActiveTab('extensions');
      }
    }
  }, [activeMachine, activeTab, extensions, setActiveTab, workspace]);

  useEffect(() => {
    function handleResize() {
      if (userToggledSidebarRef.current) return;
      setSidebarCollapsed(window.innerWidth < SIDEBAR_AUTO_COLLAPSE_PX);
    }
    window.addEventListener('resize', handleResize);
    return () => window.removeEventListener('resize', handleResize);
  }, []);

  const clearPendingHide = useCallback(() => {
    if (hideTimerRef.current !== null) {
      window.clearTimeout(hideTimerRef.current);
      hideTimerRef.current = null;
    }
  }, []);

  const playPanelEntrance = useCallback(() => {
    clearPendingHide();
    const reduced =
      typeof window !== 'undefined' &&
      window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (reduced) {
      surfaceControls.set({ opacity: 1, y: 0, scale: 1 });
      return;
    }
    surfaceControls.set({ opacity: 0.9, y: 7, scale: 0.988 });
    void surfaceControls.start({
      opacity: 1,
      y: 0,
      scale: 1,
      transition: SPRING_SNAPPY,
    });
  }, [clearPendingHide, surfaceControls]);

  const hidePanelSmoothly = useCallback(() => {
    clearPendingHide();
    const reduced =
      typeof window !== 'undefined' &&
      window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (reduced) {
      void homieBridge.hidePanel();
      return;
    }
    void surfaceControls.start({
      opacity: 0,
      y: 6,
      scale: 0.982,
      transition: { duration: 0.12, ease: 'easeIn' },
    });
    hideTimerRef.current = window.setTimeout(() => {
      hideTimerRef.current = null;
      void homieBridge.hidePanel().finally(() => {
        surfaceControls.set({ opacity: 1, y: 0, scale: 1 });
      });
    }, 120);
  }, [clearPendingHide, surfaceControls]);

  useEffect(() => {
    const wasOpen = prevPanelOpenRef.current;
    prevPanelOpenRef.current = panelOpen;
    if (panelOpen && !wasOpen) {
      playPanelEntrance();
    } else if (!panelOpen) {
      clearPendingHide();
      surfaceControls.set({ opacity: 1, y: 0, scale: 1 });
    }
  }, [clearPendingHide, panelOpen, playPanelEntrance, surfaceControls]);

  useEffect(() => clearPendingHide, [clearPendingHide]);

  useEffect(() => {
    void hydrate();
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void subscribe().then((unlisten) => {
      if (disposed) {
        unlisten();
        return;
      }
      cleanup = unlisten;
    });
    return () => {
      disposed = true;
      cleanup?.();
    };
  }, [hydrate, subscribe]);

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
        hidePanelSmoothly();
      }
    }
    window.addEventListener('keydown', handleKeyDownCapture, true);
    window.addEventListener('keydown', handleKeyDown);
    return () => {
      window.removeEventListener('keydown', handleKeyDownCapture, true);
      window.removeEventListener('keydown', handleKeyDown);
    };
  }, [hidePanelSmoothly, setActiveTab, setCommandOpen]);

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

  const isRemoteBackedTab =
    activeTab === 'overview' ||
    activeTab === 'models' ||
    activeTab === 'extensions' ||
    activeTab.startsWith('ext:');
  const viewMotionKey = isRemoteBackedTab ? `${activeMachine ?? 'none'}:${activeTab}` : activeTab;

  return (
    <MotionConfig reducedMotion="user">
      <IconContext.Provider value={{ weight: 'fill', mirrored: false }}>
        <Tooltip.Provider delay={260}>
          <div className="homie-panel-shell relative flex h-full w-full overflow-hidden bg-canvas text-primary backdrop-blur-3xl">
            <motion.div
              initial={{ opacity: 1, y: 0, scale: 1 }}
              animate={surfaceControls}
              className="relative flex h-full w-full overflow-hidden"
            >
              <AmbientAura />

              <AnimatePresence initial={false}>
                {!sidebarCollapsed ? (
                  <motion.div
                    key="sidebar"
                    initial={{ width: 0, opacity: 0 }}
                    animate={{ width: 212, opacity: 1 }}
                    exit={{ width: 0, opacity: 0 }}
                    transition={SPRING_FLUID}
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
                  <AnimatePresence mode="popLayout" initial={false}>
                    <motion.div
                      key={viewMotionKey}
                      variants={VIEW_VARIANTS}
                      initial="initial"
                      animate="animate"
                      exit="exit"
                      transition={SPRING_FLUID}
                      className="h-full w-full"
                    >
                      {renderTabView(activeTab)}
                    </motion.div>
                  </AnimatePresence>
                </main>
              </div>
            </motion.div>

            <CommandMenu open={commandOpen} onOpenChange={setCommandOpen} items={commandItems} />
            <HomieToaster />
          </div>
        </Tooltip.Provider>
      </IconContext.Provider>
    </MotionConfig>
  );
}
