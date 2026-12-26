import { Tooltip } from '@base-ui/react/tooltip';
import { AnimatePresence, MotionConfig } from 'motion/react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import { evaluateStagedAttachments, resolveStagedUploads } from '@/bridge/draftUploads';
import type { PetOverlayAlign, PetTrayMode, PetTrayPlacement } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { useHomieSurfaceSync } from '@/bridge/useHomieSurfaceSync';
import { cn } from '@/design/cn';
import { IconContext } from '@/design/icons';
import { PetActionBar } from '@/surfaces/pet/PetActionBar';
import { PetMiniComposer } from '@/surfaces/pet/PetMiniComposer';

const PET_TRAY_WIDTH_PT = 312;
const PET_TRAY_HEIGHT_PT = 124;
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
  useHomieSurfaceSync('pet-tray');
  const preview = useMemo(() => readBrowserTrayPreview(), []);

  const petOverlay = useHomieStore((s) => s.petOverlay);
  const blobUploads = useHomieStore((s) => s.blobUploads);
  const dnd = useHomieStore((s) => s.avatar.dnd);
  const docked = useHomieStore((s) => s.avatar.dock.side !== 'none');
  const machineConnection = useHomieStore((s) => s.avatar.connection);
  const streaming = useHomieStore((s) => s.avatar.chatActivity.activeCount > 0);
  const panelFrontmost = useHomieStore((s) => s.panelFrontmost);

  const sendMessage = useHomieStore((s) => s.sendMessage);
  const cancelTurn = useHomieStore((s) => s.cancelTurn);
  const patchSettings = useHomieStore((s) => s.patchSettings);
  const interactAvatar = useHomieStore((s) => s.interactAvatar);
  const dismissAvatarBubble = useHomieStore((s) => s.dismissAvatarBubble);
  const togglePanel = useHomieStore((s) => s.togglePanel);
  const setPetTray = useHomieStore((s) => s.setPetTray);
  const openPetComposer = useHomieStore((s) => s.openPetComposer);
  const pickPetFiles = useHomieStore((s) => s.pickPetFiles);
  const clearPetAttachments = useHomieStore((s) => s.clearPetAttachments);
  const retryBlobUpload = useHomieStore((s) => s.retryBlobUpload);

  const stagedItems = useMemo(
    () => resolveStagedUploads(petOverlay.stagedUploadIds, blobUploads),
    [petOverlay.stagedUploadIds, blobUploads],
  );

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
      if (ev.isComposing || ev.keyCode === 229) return;
      if (ev.key === 'Escape') {
        void setPetTray('closed');
      }
    }
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [setPetTray]);

  useEffect(() => {
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void homieBridge
      .onFileDrop((paths) => {
        if (paths.length > 0) {
          void openPetComposer(paths);
        }
      })
      .then((unlisten) => {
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
  }, [openPetComposer]);

  function handleOpenPanel() {
    void setPetTray('closed');
    void dismissAvatarBubble();
    void homieBridge.openPanel();
  }

  function handleTogglePanel() {
    if (!panelFrontmost) {
      void setPetTray('closed');
      void dismissAvatarBubble();
    } else {
      scheduleActionBarIdleClose();
    }
    void togglePanel();
  }

  async function handlePickFiles() {
    await pickPetFiles();
  }

  async function handleComposerSubmit() {
    const gate = evaluateStagedAttachments(stagedItems, petOverlay.stagedUploadIds.length);
    if (!gate.allReady || stagedItems.length !== petOverlay.stagedUploadIds.length) {
      return;
    }
    if (dnd) {
      await patchSettings({ dnd: false });
    }
    await sendMessage({
      text: draft,
      uploadIds: stagedItems.map((it) => it.uploadId),
      urgent: false,
      replyTo: null,
    });
    setDraft('');
    await setPetTray('closed');
  }

  const itemSlotClass = cn(
    'col-start-1 row-start-1',
    align === 'right'
      ? 'justify-self-end'
      : align === 'left'
        ? 'justify-self-start'
        : 'justify-self-center',
    placement === 'above' ? 'self-end' : 'self-start',
  );

  return (
    <MotionConfig reducedMotion="user">
      <IconContext.Provider value={{ weight: 'fill', mirrored: false }}>
        <Tooltip.Provider delay={80} closeDelay={40}>
          <section
            aria-label="Homie 桌宠托盘"
            data-tray-mode={trayMode}
            data-tray-placement={placement}
            style={
              isTauriRuntime()
                ? undefined
                : { width: PET_TRAY_WIDTH_PT, height: PET_TRAY_HEIGHT_PT }
            }
            className={cn(
              'grid grid-cols-1 grid-rows-1 overflow-hidden bg-transparent',
              placement === 'above' ? 'pb-5' : 'pt-4',
              align === 'right' ? 'pr-3' : align === 'left' ? 'pl-3' : undefined,
              isTauriRuntime() ? 'h-full w-full' : 'm-auto',
            )}
          >
            <AnimatePresence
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
                  panelFrontmost={panelFrontmost}
                  align={align}
                  placement={placement}
                  stageWidthPx={PET_TRAY_WIDTH_PT}
                  avatarCenterXPt={anchorXPt}
                  className={itemSlotClass}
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
                  attachments={stagedItems}
                  expectedAttachmentCount={petOverlay.stagedUploadIds.length}
                  className={itemSlotClass}
                  onDraftChange={setDraft}
                  onRemoveAttachment={(uploadId) => void clearPetAttachments(uploadId)}
                  onRetryAttachment={(uploadId) => void retryBlobUpload(uploadId)}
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
        </Tooltip.Provider>
      </IconContext.Provider>
    </MotionConfig>
  );
}
