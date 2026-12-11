import { AnimatePresence, MotionConfig } from 'motion/react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { PetOverlayAlign, PetTrayMode, PetTrayPlacement } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { IconContext } from '@/design/icons';
import { PetActionBar } from '@/surfaces/pet/PetActionBar';
import { PetMiniComposer } from '@/surfaces/pet/PetMiniComposer';

const PET_TRAY_WIDTH_PT = 312;
const PET_TRAY_HEIGHT_PT = 112;
const ACTION_BAR_IDLE_MS = 6_000;

function readBrowserTrayPreview(): {
  mode: PetTrayMode | null;
  placement: PetTrayPlacement | null;
  align: PetOverlayAlign | null;
} {
  if (isTauriRuntime() || typeof window === 'undefined') {
    return { mode: null, placement: null, align: null };
  }
  const params = new URLSearchParams(window.location.search);
  const rawMode = params.get('mode');
  const rawPlacement = params.get('placement');
  const rawAlign = params.get('align');
  return {
    mode:
      rawMode === 'actions' || rawMode === 'composer' || rawMode === 'closed' ? rawMode : 'actions',
    placement: rawPlacement === 'above' || rawPlacement === 'below' ? rawPlacement : null,
    align: rawAlign === 'left' || rawAlign === 'center' || rawAlign === 'right' ? rawAlign : null,
  };
}

/**
 * Companion satellite window (`pet-tray`, fixed `312×112 pt`, zero WebGL) hosting the 4 arc-floating
 * droplet orbs (`PetActionBar`) and inline quick-chat capsule (`PetMiniComposer`).
 */
export function PetTraySurface() {
  const preview = useMemo(() => readBrowserTrayPreview(), []);

  const petOverlay = useHomieStore((s) => s.petOverlay);
  const dnd = useHomieStore((s) => s.avatar.dnd);
  const docked = useHomieStore((s) => s.avatar.dock.side !== 'none');
  const machineConnection = useHomieStore((s) => s.machine.connection);
  const streaming = useHomieStore((s) => s.chat.stream.active && !s.chat.stream.silent);
  const panelOpen = useHomieStore((s) => s.panelOpen);

  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);
  const sendMessage = useHomieStore((s) => s.sendMessage);
  const cancelTurn = useHomieStore((s) => s.cancelTurn);
  const patchSettings = useHomieStore((s) => s.patchSettings);
  const interactAvatar = useHomieStore((s) => s.interactAvatar);
  const dismissAvatarBubble = useHomieStore((s) => s.dismissAvatarBubble);
  const togglePanel = useHomieStore((s) => s.togglePanel);
  const setPetTray = useHomieStore((s) => s.setPetTray);
  const openPetComposer = useHomieStore((s) => s.openPetComposer);
  const clearPetAttachments = useHomieStore((s) => s.clearPetAttachments);

  const [draft, setDraft] = useState('');
  const actionIdleTimerRef = useRef<number | null>(null);

  const trayMode =
    !isTauriRuntime() && petOverlay.tray === 'closed' && preview.mode
      ? preview.mode
      : petOverlay.tray;
  const placement = preview.placement ?? petOverlay.trayPlacement;
  const align = preview.align ?? petOverlay.trayAlign;
  const anchorXPt =
    preview.align === 'left'
      ? 70
      : preview.align === 'right'
        ? PET_TRAY_WIDTH_PT - 70
        : petOverlay.trayAnchorXPt;

  useEffect(() => {
    void hydrate();
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void subscribe({ notifications: false }).then((unlisten) => {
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

  const scheduleActionBarIdleClose = useCallback(() => {
    if (actionIdleTimerRef.current !== null) {
      window.clearTimeout(actionIdleTimerRef.current);
      actionIdleTimerRef.current = null;
    }
    if (!isTauriRuntime()) return;
    actionIdleTimerRef.current = window.setTimeout(() => {
      actionIdleTimerRef.current = null;
      if (useHomieStore.getState().petOverlay.tray === 'actions') {
        void setPetTray('closed');
      }
    }, ACTION_BAR_IDLE_MS);
  }, [setPetTray]);

  useEffect(() => {
    if (trayMode === 'actions') {
      scheduleActionBarIdleClose();
      return () => {
        if (actionIdleTimerRef.current !== null) {
          window.clearTimeout(actionIdleTimerRef.current);
          actionIdleTimerRef.current = null;
        }
      };
    }
    if (actionIdleTimerRef.current !== null) {
      window.clearTimeout(actionIdleTimerRef.current);
      actionIdleTimerRef.current = null;
    }
  }, [scheduleActionBarIdleClose, trayMode]);

  useEffect(() => {
    function handleKeyDown(ev: KeyboardEvent) {
      if (ev.key === 'Escape') {
        void setPetTray('closed');
      }
    }
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [setPetTray]);

  function handleOpenPanel() {
    void setPetTray('closed');
    void dismissAvatarBubble();
    void homieBridge.openPanel();
  }

  function handleTogglePanel() {
    if (!panelOpen) {
      void setPetTray('closed');
      void dismissAvatarBubble();
    } else {
      scheduleActionBarIdleClose();
    }
    void togglePanel();
  }

  async function handlePickFiles() {
    const picked = await homieBridge.pickFiles();
    if (picked.length > 0) {
      await openPetComposer(picked);
    }
  }

  async function handleComposerSubmit() {
    if (dnd) {
      await patchSettings({ dnd: false });
    }
    await sendMessage({
      text: draft,
      attachmentPaths: petOverlay.stagedAttachments,
      urgent: false,
    });
    setDraft('');
    await clearPetAttachments();
    await setPetTray('closed');
  }

  const alignClass =
    align === 'right'
      ? 'justify-end pr-3'
      : align === 'left'
        ? 'justify-start pl-3'
        : 'justify-center';

  return (
    <MotionConfig reducedMotion="user">
      <IconContext.Provider value={{ weight: 'fill', mirrored: false }}>
        <section
          aria-label="Homie 桌宠托盘"
          data-tray-mode={trayMode}
          data-tray-placement={placement}
          style={
            isTauriRuntime() ? undefined : { width: PET_TRAY_WIDTH_PT, height: PET_TRAY_HEIGHT_PT }
          }
          className={cn(
            'flex overflow-hidden bg-transparent select-none',
            placement === 'above' ? 'items-end pb-5' : 'items-start pt-4',
            alignClass,
            isTauriRuntime() ? 'h-full w-full' : 'm-auto',
          )}
        >
          <AnimatePresence
            mode="wait"
            onExitComplete={() => {
              if (useHomieStore.getState().petOverlay.tray === 'closed') {
                void homieBridge.hidePetSatellite('tray');
              }
            }}
          >
            {trayMode === 'actions' ? (
              <PetActionBar
                key="actions"
                dnd={dnd}
                docked={docked}
                panelOpen={panelOpen}
                align={align}
                placement={placement}
                stageWidthPx={PET_TRAY_WIDTH_PT}
                avatarCenterXPt={anchorXPt}
                onOpenComposer={() => void setPetTray('composer')}
                onToggleDnd={() => {
                  void patchSettings({ dnd: !dnd });
                  void setPetTray('closed');
                }}
                onToggleDock={() => {
                  void setPetTray('closed');
                  void homieBridge.togglePetDock();
                }}
                onTogglePanel={handleTogglePanel}
                onPointerActivity={scheduleActionBarIdleClose}
              />
            ) : trayMode === 'composer' ? (
              <PetMiniComposer
                key="composer"
                connection={machineConnection}
                dnd={dnd}
                streaming={streaming}
                placement={placement}
                draft={draft}
                attachments={petOverlay.stagedAttachments}
                onDraftChange={setDraft}
                onRemoveAttachment={(path) => void clearPetAttachments(path)}
                onPickFiles={() => void handlePickFiles()}
                onSubmit={handleComposerSubmit}
                onCancelTurn={() => void cancelTurn()}
                onOpenPanel={handleOpenPanel}
                onTypingChange={(active) => void interactAvatar({ kind: 'typing', active })}
                onClose={() => void setPetTray('closed')}
              />
            ) : null}
          </AnimatePresence>
        </section>
      </IconContext.Provider>
    </MotionConfig>
  );
}
