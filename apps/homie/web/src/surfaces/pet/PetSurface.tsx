import { AnimatePresence, MotionConfig, useMotionValue } from 'motion/react';
import { type MouseEvent, useCallback, useEffect, useRef, useState } from 'react';
import { useShallow } from 'zustand/react/shallow';
import { BoopFaceAvatar, isBoopFaceAntennaHit } from '@/avatar/boopface/BoopFaceAvatar';
import type { AvatarVisualIntent } from '@/avatar/types';
import { HOMIE_EVENTS, homieBridge, isTauriRuntime } from '@/bridge/client';
import type { PetDockSide, PetDragFeedback } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { bindWindowDragSurface } from '@/bridge/windowDrag';
import { IconContext } from '@/design/icons';
import { PetActionBar } from '@/surfaces/pet/PetActionBar';
import { PetBubble } from '@/surfaces/pet/PetBubble';
import { PetMiniComposer } from '@/surfaces/pet/PetMiniComposer';

const TAP_MAX_HOLD_MS = 220;
const DOUBLE_CLICK_GUARD_MS = 320;
const TAP_SETTLE_DELAY_MS = 190;
const ACTION_BAR_IDLE_MS = 6_000;

type PetTrayMode = 'closed' | 'actions' | 'composer';

export function PetSurface() {
  // Fine-grained non-gaze selector: 20Hz `avatar.gaze` changes are consumed imperatively inside
  // `useBoopFaceGaze` so `PetSurface`, `PetBubble`, and `BoopFaceAvatar` perform 0 re-renders on
  // cursor motion.
  const storeAvatar = useHomieStore(
    useShallow(
      (s): AvatarVisualIntent => ({
        connection: s.avatar.connection,
        phase: s.avatar.phase,
        mood: s.avatar.mood,
        activeBots: s.avatar.activeBots,
        activeCapability: s.avatar.activeCapability,
        cue: s.avatar.cue,
        dock: s.avatar.dock,
        audioLevel: s.avatar.audioLevel,
        unreadCount: s.avatar.unreadCount,
        dnd: s.avatar.dnd,
        bubble: s.avatar.bubble,
      }),
    ),
  );
  const machineConnection = useHomieStore((s) => s.machine.connection);
  const streaming = useHomieStore((s) => s.chat.stream.active);
  const streamText = useHomieStore((s) => s.chat.stream.textPreview);
  const panelSkin = useHomieStore((s) => s.settings.preferences.panelSkin);
  const avatarSkin = useHomieStore((s) => s.settings.preferences.avatarSkin);
  const avatarRoundness = useHomieStore((s) => s.settings.preferences.avatarRoundness);
  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);
  const sendMessage = useHomieStore((s) => s.sendMessage);
  const cancelTurn = useHomieStore((s) => s.cancelTurn);
  const patchSettings = useHomieStore((s) => s.patchSettings);
  const interactAvatar = useHomieStore((s) => s.interactAvatar);
  const dismissAvatarBubble = useHomieStore((s) => s.dismissAvatarBubble);

  const stageRef = useRef<HTMLDivElement | null>(null);
  const lastDownAtRef = useRef<number>(0);
  const pendingTapTimerRef = useRef<number | null>(null);
  const actionIdleTimerRef = useRef<number | null>(null);
  const tiltMV = useMotionValue(0);

  const [trayMode, setTrayMode] = useState<PetTrayMode>('closed');
  const [draft, setDraft] = useState('');
  const [attachments, setAttachments] = useState<string[]>([]);
  const [fileDropHover, setFileDropHover] = useState(false);
  const [pressActive, setPressActive] = useState(false);
  const [lifting, setLifting] = useState(false);
  const [nearEdge, setNearEdge] = useState<PetDockSide>('none');
  const [tapNonce, setTapNonce] = useState(0);
  const [dizzyNonce, setDizzyNonce] = useState(0);
  const [previewOverride, setPreviewOverride] = useState<Partial<AvatarVisualIntent> | null>(null);

  const clearPendingTap = useCallback(() => {
    if (pendingTapTimerRef.current !== null) {
      window.clearTimeout(pendingTapTimerRef.current);
      pendingTapTimerRef.current = null;
    }
  }, []);

  const applyDragFeedback = useCallback(
    (fb: PetDragFeedback) => {
      tiltMV.set(fb.tiltDeg);
      setLifting((prev) => (prev === fb.lifting ? prev : fb.lifting));
      setNearEdge((prev) => (prev === fb.nearEdge ? prev : fb.nearEdge));
      if (fb.lifting) {
        clearPendingTap();
        setTrayMode((prev) => (prev === 'closed' ? prev : 'closed'));
      }
    },
    [clearPendingTap, tiltMV],
  );

  // Sync dynamic compact (260x268) <-> expanded (288x376) Pet window frame seamlessly.
  const trayExpanded = trayMode !== 'closed';
  useEffect(() => {
    void homieBridge.setPetTrayExpanded(trayExpanded);
  }, [trayExpanded]);

  useEffect(() => {
    return () => {
      clearPendingTap();
      if (actionIdleTimerRef.current !== null) {
        window.clearTimeout(actionIdleTimerRef.current);
      }
      void homieBridge.setPetTrayExpanded(false);
    };
  }, [clearPendingTap]);

  // Auto-collapse the 4-icon Action Bar after 6s of inactivity so Homie stays pure on the desktop.
  const scheduleActionBarIdleClose = useCallback(() => {
    if (actionIdleTimerRef.current !== null) {
      window.clearTimeout(actionIdleTimerRef.current);
      actionIdleTimerRef.current = null;
    }
    actionIdleTimerRef.current = window.setTimeout(() => {
      actionIdleTimerRef.current = null;
      setTrayMode((cur) => (cur === 'actions' ? 'closed' : cur));
    }, ACTION_BAR_IDLE_MS);
  }, []);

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

  // Hydrate store & subscribe to domain + window (`pet_drag`, `pet_summon`) events.
  useEffect(() => {
    void hydrate();
    let disposed = false;
    let cleanups: Array<() => void> = [];
    void Promise.all([
      subscribe(),
      homieBridge.onEvent<PetDragFeedback>(HOMIE_EVENTS.WINDOW_PET_DRAG, applyDragFeedback),
      homieBridge.onEvent<void>(HOMIE_EVENTS.WINDOW_PET_SUMMON, () => {
        clearPendingTap();
        setTrayMode((cur) => (cur === 'composer' && document.hasFocus() ? 'closed' : 'composer'));
      }),
    ]).then((unlisteners) => {
      if (disposed) {
        for (const fn of unlisteners) fn();
        return;
      }
      cleanups = unlisteners;
    });
    return () => {
      disposed = true;
      for (const fn of cleanups) fn();
    };
  }, [applyDragFeedback, clearPendingTap, hydrate, subscribe]);

  // Collapse Pet tray cleanly when clicking outside onto another app or pressing Escape.
  // Any unsent draft / staged attachments remain safely preserved for the next open.
  useEffect(() => {
    function handleWindowBlur() {
      clearPendingTap();
      setTrayMode((cur) => (cur === 'closed' ? cur : 'closed'));
    }
    function handleKeyDown(ev: KeyboardEvent) {
      if (ev.key === 'Escape') {
        clearPendingTap();
        setTrayMode((cur) => (cur === 'closed' ? cur : 'closed'));
      }
    }
    window.addEventListener('blur', handleWindowBlur);
    window.addEventListener('keydown', handleKeyDown);
    return () => {
      window.removeEventListener('blur', handleWindowBlur);
      window.removeEventListener('keydown', handleKeyDown);
    };
  }, [clearPendingTap]);

  // Native 120Hz OS-cursor drag + Tap (Pet Action Bar) vs Hold (BoopFace press-squeeze) arbitration.
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    return bindWindowDragSurface(stage, {
      shouldIgnore: (clientX, clientY, detail) => {
        if (isBoopFaceAntennaHit(stage, clientX, clientY)) return true;
        const now = performance.now();
        const isSecondTap = now - lastDownAtRef.current < DOUBLE_CLICK_GUARD_MS;
        if (isSecondTap || detail >= 2) {
          lastDownAtRef.current = 0;
          clearPendingTap();
          return true;
        }
        lastDownAtRef.current = now;
        return false;
      },
      onStart: () => setPressActive(true),
      onBrowserDragFeedback: applyDragFeedback,
      onEnd: (outcome) => {
        setPressActive(false);
        if (outcome.shook) {
          setDizzyNonce((n) => n + 1);
        } else if (!outcome.moved && outcome.holdMs < TAP_MAX_HOLD_MS) {
          clearPendingTap();
          pendingTapTimerRef.current = window.setTimeout(() => {
            pendingTapTimerRef.current = null;
            setTapNonce((n) => n + 1);
            setTrayMode((cur) => (cur === 'closed' ? 'actions' : 'closed'));
          }, TAP_SETTLE_DELAY_MS);
        }
      },
    });
  }, [applyDragFeedback, clearPendingTap]);

  // Native Finder drag-and-drop onto Homie (Drop-to-Ask stays right on Pet's Mini Composer!)
  useEffect(() => {
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void homieBridge
      .onFileDrop(
        (paths) => {
          const cleaned = paths.map((p) => p.trim()).filter((p) => p.length > 0);
          if (cleaned.length === 0) return;
          clearPendingTap();
          setAttachments((prev) => Array.from(new Set([...prev, ...cleaned])));
          setTrayMode('composer');
          void interactAvatar({ kind: 'poke' });
        },
        (hovering) => setFileDropHover(hovering),
      )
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
  }, [clearPendingTap, interactAvatar]);

  // Browser-only keyboard QA shortcuts (`1..9`, `b`, `f`, `l`, `r`, `0`, `p`)
  useEffect(() => {
    if (isTauriRuntime()) return;
    function onKey(ev: KeyboardEvent) {
      if (
        ev.target instanceof HTMLInputElement ||
        ev.target instanceof HTMLTextAreaElement ||
        ev.metaKey ||
        ev.ctrlKey ||
        ev.altKey
      ) {
        return;
      }
      if (ev.key === '1') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'idle',
          mood: 'neutral',
          dnd: false,
          bubble: null,
        }));
      } else if (ev.key === '2') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'thinking',
          mood: 'focused',
          dnd: false,
          bubble: null,
        }));
      } else if (ev.key === '3') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'inspecting',
          mood: 'focused',
          activeCapability: 'memory.search',
          dnd: false,
          bubble: null,
        }));
      } else if (ev.key === '4') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'speaking',
          mood: 'neutral',
          dnd: false,
          bubble: {
            id: `demo-${Date.now()}`,
            text: '刚帮你整理好今天的代码改动啦，要我顺便发个摘要给你吗？',
            truncated: false,
            actionable: true,
          },
        }));
      } else if (ev.key === '5') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'typing',
          mood: 'curious',
          dnd: false,
          bubble: null,
        }));
      } else if (ev.key === '6') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'idle',
          mood: 'happy',
          dnd: false,
          bubble: null,
        }));
      } else if (ev.key === '7') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'awaiting_approval',
          mood: 'curious',
          dnd: false,
          bubble: {
            id: `approval-${Date.now()}`,
            text: '需要确认执行本地工作区写入',
            truncated: true,
            actionable: true,
          },
        }));
      } else if (ev.key === '8') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'sleepy',
          mood: 'neutral',
          dnd: true,
          bubble: null,
        }));
      } else if (ev.key === '9') {
        setDizzyNonce((n) => n + 1);
      } else if (ev.key.toLowerCase() === 'b') {
        setPreviewOverride((prev) => ({
          ...prev,
          activeBots:
            (prev?.activeBots?.length ?? 0) > 0
              ? []
              : [
                  { id: 'b1', name: 'Researcher', status: 'running' },
                  { id: 'b2', name: 'Reviewer', status: 'running' },
                ],
        }));
      } else if (ev.key.toLowerCase() === 'f') {
        setFileDropHover((v) => !v);
      } else if (ev.key.toLowerCase() === 'l') {
        setPreviewOverride((prev) => ({ ...prev, dock: { side: 'left', peeking: false } }));
      } else if (ev.key.toLowerCase() === 'r') {
        setPreviewOverride((prev) => ({ ...prev, dock: { side: 'right', peeking: false } }));
      } else if (ev.key === '0') {
        setPreviewOverride((prev) => ({ ...prev, dock: { side: 'none', peeking: false } }));
      } else if (ev.key.toLowerCase() === 'p') {
        setPreviewOverride((prev) => ({
          ...prev,
          dock: {
            side: prev?.dock?.side ?? 'right',
            peeking: !(prev?.dock?.peeking ?? false),
          },
        }));
      }
    }
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const avatar: AvatarVisualIntent = previewOverride
    ? { ...storeAvatar, ...previewOverride }
    : storeAvatar;

  function handleContextMenu(ev: MouseEvent<HTMLDivElement>) {
    ev.preventDefault();
    void homieBridge.showPetContextMenu();
  }

  function handleOpenPanel() {
    setTrayMode('closed');
    void dismissAvatarBubble();
    void homieBridge.openPanel();
  }

  function handleBubbleReply() {
    clearPendingTap();
    setTrayMode('composer');
  }

  async function handlePickFiles() {
    const picked = await homieBridge.pickFiles();
    if (picked.length > 0) {
      setAttachments((prev) => Array.from(new Set([...prev, ...picked])));
    }
  }

  async function handleComposerSubmit() {
    await sendMessage({
      text: draft,
      attachmentPaths: attachments,
      urgent: false,
    });
    setDraft('');
    setAttachments([]);
    setTrayMode('closed');
  }

  return (
    <MotionConfig reducedMotion="user">
      <IconContext.Provider value={{ weight: 'fill', mirrored: false }}>
        <div
          ref={stageRef}
          role="application"
          aria-label="Homie 桌宠舞台"
          onContextMenu={handleContextMenu}
          className="flex h-full w-full cursor-grab flex-col items-center justify-start overflow-hidden bg-transparent select-none active:cursor-grabbing"
        >
          <PetBubble
            bubble={avatar.bubble}
            streamText={streamText}
            streaming={streaming}
            dnd={avatar.dnd}
            onReply={handleBubbleReply}
            onOpenPanel={handleOpenPanel}
            onDismiss={() => void dismissAvatarBubble()}
          />

          <BoopFaceAvatar
            intent={avatar}
            panelSkin={panelSkin}
            avatarSkin={avatarSkin}
            avatarRoundness={avatarRoundness}
            fileDropHover={fileDropHover}
            pressActive={pressActive}
            lifting={lifting}
            nearEdge={nearEdge}
            tiltDeg={tiltMV}
            tapNonce={tapNonce}
            dizzyNonce={dizzyNonce}
            onInteract={(interaction) => void interactAvatar(interaction)}
          />

          {/* Dynamic 108px micro-interaction tray beneath Homie's feet (expanded on demand) */}
          <div className="flex h-[108px] w-full shrink-0 items-start justify-center pt-1.5">
            <AnimatePresence mode="wait">
              {trayMode === 'actions' ? (
                <PetActionBar
                  key="actions"
                  dnd={avatar.dnd}
                  docked={avatar.dock.side !== 'none'}
                  onOpenComposer={() => setTrayMode('composer')}
                  onToggleDnd={() => {
                    void patchSettings({ dnd: !avatar.dnd });
                    setTrayMode('closed');
                  }}
                  onToggleDock={() => {
                    setTrayMode('closed');
                    void homieBridge.togglePetDock();
                  }}
                  onOpenPanel={handleOpenPanel}
                  onPointerActivity={scheduleActionBarIdleClose}
                />
              ) : trayMode === 'composer' ? (
                <PetMiniComposer
                  key="composer"
                  connection={machineConnection}
                  streaming={streaming}
                  draft={draft}
                  attachments={attachments}
                  onDraftChange={setDraft}
                  onRemoveAttachment={(path) =>
                    setAttachments((prev) => prev.filter((item) => item !== path))
                  }
                  onPickFiles={() => void handlePickFiles()}
                  onSubmit={handleComposerSubmit}
                  onCancelTurn={() => void cancelTurn()}
                  onOpenPanel={handleOpenPanel}
                  onTypingChange={(active) => void interactAvatar({ kind: 'typing', active })}
                  onClose={() => setTrayMode('closed')}
                />
              ) : null}
            </AnimatePresence>
          </div>
        </div>
      </IconContext.Provider>
    </MotionConfig>
  );
}
