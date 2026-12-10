import { Tooltip } from '@base-ui/react/tooltip';
import { AnimatePresence, MotionConfig, motion, useAnimationControls } from 'motion/react';
import { useCallback, useEffect, useMemo, useRef } from 'react';
import { toast } from 'sonner';
import { homieBridge } from '@/bridge/client';
import { type PanelTabId, useHomieStore } from '@/bridge/store';
import { DarkThemeIcon, DndIcon, IconContext, LightThemeIcon, SkinIcon } from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY, VIEW_VARIANTS } from '@/design/motion';
import { type CommandItemSpec, CommandMenu, HomieToaster } from '@/design/primitives';
import { HOMIE_SKINS } from '@/design/skins';
import { BotsView } from '@/features/bots/BotsView';
import { ChatView } from '@/features/chat/ChatView';
import { ExtensionsView } from '@/features/extensions/ExtensionsView';
import { SettingsView } from '@/features/settings/SettingsView';
import { AmbientAura } from '@/surfaces/panel/AmbientAura';
import { PANEL_NAV_ITEMS } from '@/surfaces/panel/navigation';
import { PanelHeader } from '@/surfaces/panel/PanelHeader';

function renderTabView(tab: PanelTabId) {
  switch (tab) {
    case 'chat':
      return <ChatView />;
    case 'bots':
      return <BotsView />;
    case 'extensions':
      return <ExtensionsView />;
    case 'settings':
      return <SettingsView />;
  }
}

export function PanelSurface() {
  const panelOpen = useHomieStore((s) => s.panelOpen);
  const activeTab = useHomieStore((s) => s.activeTab);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const commandOpen = useHomieStore((s) => s.commandOpen);
  const setCommandOpen = useHomieStore((s) => s.setCommandOpen);
  const theme = useHomieStore((s) => s.settings.preferences.theme);
  const panelSkin = useHomieStore((s) => s.settings.preferences.panelSkin);
  const dnd = useHomieStore((s) => s.settings.preferences.dnd);
  const patchSettings = useHomieStore((s) => s.patchSettings);
  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);

  const surfaceControls = useAnimationControls();
  const hideTimerRef = useRef<number | null>(null);
  const prevPanelOpenRef = useRef(false);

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
    // Keep content immediately legible on Frame 0 (never blank-flash to opacity 0) while giving
    // a crisp, native sheet-like lift as Panel opens.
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
        // Restore full opacity while hidden so the next OS window reveal is never blank.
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

    // Capture phase runs BEFORE Base UI popovers/dialogs dismiss on Escape, so we know whether an
    // active overlay consumed this keystroke instead of hiding the whole Panel window.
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
      if (mod && ['1', '2', '3', '4'].includes(ev.key)) {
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

  return (
    <MotionConfig reducedMotion="user">
      <IconContext.Provider value={{ weight: 'fill', mirrored: false }}>
        <Tooltip.Provider delay={260}>
          <div className="homie-panel-shell relative flex h-full w-full flex-col overflow-hidden bg-canvas text-primary backdrop-blur-3xl">
            <motion.div
              initial={{ opacity: 1, y: 0, scale: 1 }}
              animate={surfaceControls}
              className="relative flex h-full w-full flex-col overflow-hidden"
            >
              <AmbientAura />
              <PanelHeader />

              <main className="relative z-10 min-h-0 flex-1 overflow-hidden">
                <AnimatePresence mode="popLayout" initial={false}>
                  <motion.div
                    key={activeTab}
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
            </motion.div>

            <CommandMenu open={commandOpen} onOpenChange={setCommandOpen} items={commandItems} />
            <HomieToaster />
          </div>
        </Tooltip.Provider>
      </IconContext.Provider>
    </MotionConfig>
  );
}
