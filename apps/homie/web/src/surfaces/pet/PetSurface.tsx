import { AnimatePresence, MotionConfig, useMotionValue } from 'motion/react';
import { type MouseEvent, useCallback, useEffect, useRef, useState } from 'react';
import { useShallow } from 'zustand/react/shallow';
import { BoopFaceAvatar, isBoopFaceAntennaHit } from '@/avatar/boopface/BoopFaceAvatar';
import type { AvatarVisualIntent } from '@/avatar/types';
import { HOMIE_EVENTS, homieBridge, isTauriRuntime } from '@/bridge/client';
import type {
  PetBubble as PetBubbleData,
  PetDockSide,
  PetDragFeedback,
  PetTrayMode,
} from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { bindWindowDragSurface } from '@/bridge/windowDrag';
import { cn } from '@/design/cn';
import { IconContext } from '@/design/icons';
import { PetActionBar } from '@/surfaces/pet/PetActionBar';
import { PetBubble } from '@/surfaces/pet/PetBubble';
import { PetMiniComposer } from '@/surfaces/pet/PetMiniComposer';
import { usePetStageEnvelope } from '@/surfaces/pet/usePetStageEnvelope';

const TAP_MAX_HOLD_MS = 220;
const DOUBLE_CLICK_GUARD_MS = 320;
const ACTION_BAR_IDLE_MS = 6_000;

const QA_DEMO_BUBBLES: Array<Omit<PetBubbleData, 'id'>> = [
  {
    text: '现在真能跑了 ✅\n\n| 项 | 值 |\n|---|---|\n| 芯片/系统 | Apple Silicon arm64 / macOS 26.6.2 |\n| 工作区节点 | `ws-homie-om1-6ga…` (Seatbelt) |\n| 工具链 | `rust 1.98` · `node 22` · `python 3.13` |',
    truncated: false,
  },
  {
    text: '**mac-scout 只读体检完成**\n\n磁盘剩余 184 GB，Homebrew / Docker / Git 均正常，全程只读零改动。',
    truncated: false,
  },
  {
    text: '**21:00 定时提醒**\n\n该写今天的三行总结啦，要不要顺手存入长期记忆库？',
    truncated: false,
  },
];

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
        bubbles: s.avatar.bubbles,
      }),
    ),
  );
  const machineConnection = useHomieStore((s) => s.machine.connection);
  const streaming = useHomieStore((s) => s.chat.stream.active && !s.chat.stream.silent);
  const panelOpen = useHomieStore((s) => s.panelOpen);
  const panelSkin = useHomieStore((s) => s.settings.preferences.panelSkin);
  const avatarSkin = useHomieStore((s) => s.settings.preferences.avatarSkin);
  const avatarRoundness = useHomieStore((s) => s.settings.preferences.avatarRoundness);
  const avatarSize = useHomieStore((s) => s.settings.preferences.avatarSize);
  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);
  const sendMessage = useHomieStore((s) => s.sendMessage);
  const cancelTurn = useHomieStore((s) => s.cancelTurn);
  const patchSettings = useHomieStore((s) => s.patchSettings);
  const interactAvatar = useHomieStore((s) => s.interactAvatar);
  const dismissAvatarBubble = useHomieStore((s) => s.dismissAvatarBubble);
  const togglePanel = useHomieStore((s) => s.togglePanel);

  const avatarBodyRef = useRef<HTMLDivElement | null>(null);
  const lastDownAtRef = useRef<number>(0);
  const actionIdleTimerRef = useRef<number | null>(null);
  const tiltMV = useMotionValue(0);

  const [trayMode, setTrayMode] = useState<PetTrayMode>('closed');
  const [bubbleFolded, setBubbleFolded] = useState(false);
  const [draft, setDraft] = useState('');
  const [attachments, setAttachments] = useState<string[]>([]);
  const [fileDropHover, setFileDropHover] = useState(false);
  const [pressActive, setPressActive] = useState(false);
  const [lifting, setLifting] = useState(false);
  const [nearEdge, setNearEdge] = useState<PetDockSide>('none');
  const [tapNonce, setTapNonce] = useState(0);
  const [dizzyNonce, setDizzyNonce] = useState(0);
  const [previewOverride, setPreviewOverride] = useState<Partial<AvatarVisualIntent> | null>(null);
  const qaDemoSeqRef = useRef(0);
  const prevTopBubbleIdRef = useRef<string | null>(null);

  const applyDragFeedback = useCallback(
    (fb: PetDragFeedback) => {
      tiltMV.set(fb.tiltDeg);
      setLifting((prev) => (prev === fb.lifting ? prev : fb.lifting));
      setNearEdge((prev) => (prev === fb.nearEdge ? prev : fb.nearEdge));
      if (fb.lifting) {
        setTrayMode((prev) => (prev === 'closed' ? prev : 'closed'));
      }
    },
    [tiltMV],
  );

  useEffect(() => {
    return () => {
      if (actionIdleTimerRef.current !== null) {
        window.clearTimeout(actionIdleTimerRef.current);
      }
    };
  }, []);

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
  }, [applyDragFeedback, hydrate, subscribe]);

  // Collapse Pet tray cleanly when clicking outside onto another app or pressing Escape.
  // Any unsent draft / staged attachments remain safely preserved for the next open.
  useEffect(() => {
    function handleWindowBlur() {
      setTrayMode((cur) => (cur === 'closed' ? cur : 'closed'));
    }
    function handleKeyDown(ev: KeyboardEvent) {
      if (ev.key === 'Escape') {
        setTrayMode((cur) => (cur === 'closed' ? cur : 'closed'));
      }
    }
    window.addEventListener('blur', handleWindowBlur);
    window.addEventListener('keydown', handleKeyDown);
    return () => {
      window.removeEventListener('blur', handleWindowBlur);
      window.removeEventListener('keydown', handleKeyDown);
    };
  }, []);

  // Native 120Hz OS-cursor drag + instant 0ms Tap (arc orbs) vs Hold (press-squeeze) arbitration,
  // scoped strictly to BoopFace's body container so transparent stage margins never trigger Pet.
  useEffect(() => {
    const body = avatarBodyRef.current;
    if (!body) return;
    return bindWindowDragSurface(body, {
      shouldIgnore: (clientX, clientY, detail) => {
        if (isBoopFaceAntennaHit(body, clientX, clientY)) return true;
        const now = performance.now();
        const isSecondTap = now - lastDownAtRef.current < DOUBLE_CLICK_GUARD_MS;
        if (isSecondTap || detail >= 2) {
          lastDownAtRef.current = 0;
          setTrayMode((cur) => (cur === 'closed' ? cur : 'closed'));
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
          setTapNonce((n) => n + 1);
          setTrayMode((cur) => (cur === 'closed' ? 'actions' : 'closed'));
        }
      },
    });
  }, [applyDragFeedback]);

  // Native Finder drag-and-drop onto Homie (Drop-to-Ask stays right on Pet's Mini Composer!)
  useEffect(() => {
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void homieBridge
      .onFileDrop(
        (paths) => {
          const cleaned = paths.map((p) => p.trim()).filter((p) => p.length > 0);
          if (cleaned.length === 0) return;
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
  }, [interactAvatar]);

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
        setBubbleFolded(false);
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'idle',
          mood: 'neutral',
          dnd: false,
          bubbles: [],
        }));
      } else if (ev.key === '2') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'thinking',
          mood: 'focused',
          dnd: false,
          bubbles: [],
        }));
      } else if (ev.key === '3') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'inspecting',
          mood: 'focused',
          activeCapability: 'memory.search',
          dnd: false,
          bubbles: [],
        }));
      } else if (ev.key === '4') {
        const idx = qaDemoSeqRef.current;
        qaDemoSeqRef.current += 1;
        const sample = QA_DEMO_BUBBLES[idx % QA_DEMO_BUBBLES.length] ?? QA_DEMO_BUBBLES[0];
        if (!sample) return;
        setBubbleFolded(false);
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'speaking',
          mood: 'neutral',
          dnd: false,
          bubbles: [{ id: `demo-${Date.now()}-${idx}`, ...sample }, ...(prev?.bubbles ?? [])].slice(
            0,
            5,
          ),
        }));
      } else if (ev.key === '5') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'typing',
          mood: 'curious',
          dnd: false,
          bubbles: [],
        }));
      } else if (ev.key === '6') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'idle',
          mood: 'happy',
          dnd: false,
          bubbles: [],
        }));
      } else if (ev.key === '7') {
        setBubbleFolded(false);
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'awaiting_approval',
          mood: 'curious',
          dnd: false,
          bubbles: [
            {
              id: `approval-${Date.now()}`,
              text: '需要确认执行本地工作区写入',
              truncated: true,
            },
          ],
        }));
      } else if (ev.key === '8') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'sleepy',
          mood: 'neutral',
          dnd: true,
          bubbles: [],
        }));
      } else if (ev.key === '9') {
        setDizzyNonce((n) => n + 1);
      } else if (ev.key.toLowerCase() === 't') {
        setBubbleFolded((v) => !v);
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

  // Auto-unfold whenever a fresh message arrives at the top of the stack or streaming begins.
  const topBubbleId = avatar.bubbles[0]?.id ?? null;
  useEffect(() => {
    if (topBubbleId === null) {
      prevTopBubbleIdRef.current = null;
      setBubbleFolded(false);
      return;
    }
    if (topBubbleId !== prevTopBubbleIdRef.current) {
      prevTopBubbleIdRef.current = topBubbleId;
      setBubbleFolded(false);
    }
  }, [topBubbleId]);

  useEffect(() => {
    if (streaming) {
      setBubbleFolded(false);
    }
  }, [streaming]);

  const bubbleVisible = !avatar.dnd && (streaming || (!bubbleFolded && avatar.bubbles.length > 0));
  const unreadBadgeCount = !avatar.dnd && bubbleFolded && !streaming ? avatar.bubbles.length : 0;

  const { envelope, anchorMode, align, onBubbleExitComplete, onTrayExitComplete } =
    usePetStageEnvelope({
      avatarSize,
      bubbleVisible,
      trayMode,
      dockSide: avatar.dock.side,
    });

  function handleDismissOneBubble(bubbleId: string) {
    if (previewOverride?.bubbles) {
      setPreviewOverride((prev) =>
        prev ? { ...prev, bubbles: (prev.bubbles ?? []).filter((b) => b.id !== bubbleId) } : prev,
      );
      return;
    }
    void dismissAvatarBubble(bubbleId);
  }

  function handleDismissAllBubbles() {
    if (previewOverride?.bubbles) {
      setPreviewOverride((prev) => (prev ? { ...prev, bubbles: [] } : prev));
      return;
    }
    void dismissAvatarBubble();
  }

  function handleContextMenu(ev: MouseEvent<HTMLDivElement>) {
    ev.preventDefault();
    void homieBridge.showPetContextMenu();
  }

  function handleOpenPanel() {
    setTrayMode('closed');
    handleDismissAllBubbles();
    void homieBridge.openPanel();
  }

  function handleTogglePanel() {
    if (!panelOpen) {
      setTrayMode('closed');
      handleDismissAllBubbles();
    } else {
      scheduleActionBarIdleClose();
    }
    void togglePanel();
  }

  function handleBubbleReply() {
    setTrayMode('composer');
  }

  async function handlePickFiles() {
    const picked = await homieBridge.pickFiles();
    if (picked.length > 0) {
      setAttachments((prev) => Array.from(new Set([...prev, ...picked])));
    }
  }

  async function handleComposerSubmit() {
    // Explicitly initiating a chat directly on Pet wakes Homie out of DND so thinking/streaming
    // and the reply bubble are never silently swallowed.
    if (avatar.dnd) {
      await patchSettings({ dnd: false });
    }
    await sendMessage({
      text: draft,
      attachmentPaths: attachments,
      urgent: false,
    });
    setDraft('');
    setAttachments([]);
    setTrayMode('closed');
  }

  const stageStyle = isTauriRuntime()
    ? undefined
    : { width: envelope.widthPt, height: envelope.heightPt };

  const bottomAlignClass =
    align === 'right'
      ? 'justify-end pr-3'
      : align === 'left'
        ? 'justify-start pl-3'
        : 'justify-center';

  return (
    <MotionConfig reducedMotion="user">
      <IconContext.Provider value={{ weight: 'fill', mirrored: false }}>
        <div
          role="application"
          aria-label="Homie 桌宠舞台"
          data-envelope={`${envelope.widthPt}x${envelope.heightPt}`}
          data-avatar-cx={envelope.avatarCenterXPt}
          style={stageStyle}
          className={cn(
            'flex flex-col items-center justify-start overflow-hidden bg-transparent select-none',
            isTauriRuntime() ? 'h-full w-full' : 'm-auto',
          )}
        >
          {/* Dynamic top bubble slot (`0pt` when idle/folded, `304pt` while stack/thinking pill is active) */}
          <div
            style={anchorMode === 'top' ? { height: envelope.topPt } : undefined}
            className={cn(
              'w-full',
              envelope.topPt > 0 ? 'overflow-visible' : 'overflow-hidden',
              anchorMode === 'bottom' ? 'min-h-0 flex-1' : 'shrink-0',
            )}
          >
            {envelope.topPt > 0 ? (
              <PetBubble
                bubbles={avatar.bubbles}
                dnd={avatar.dnd}
                stageWidthPx={envelope.widthPt}
                avatarCenterXPt={envelope.avatarCenterXPt}
                align={align}
                composerOpen={trayMode === 'composer'}
                foldedToBadge={bubbleFolded}
                onFoldToBadge={() => setBubbleFolded(true)}
                onReply={handleBubbleReply}
                onOpenPanel={handleOpenPanel}
                onCancelTurn={() => void cancelTurn()}
                onDismissOne={handleDismissOneBubble}
                onExitComplete={onBubbleExitComplete}
              />
            ) : null}
          </div>

          <BoopFaceAvatar
            intent={avatar}
            panelSkin={panelSkin}
            avatarSkin={avatarSkin}
            avatarRoundness={avatarRoundness}
            avatarSize={avatarSize}
            stageWidthPx={envelope.widthPt}
            avatarCenterXPt={envelope.avatarCenterXPt}
            unreadBadgeCount={unreadBadgeCount}
            bodyRef={avatarBodyRef}
            fileDropHover={fileDropHover}
            pressActive={pressActive}
            lifting={lifting}
            nearEdge={nearEdge}
            tiltDeg={tiltMV}
            tapNonce={tapNonce}
            dizzyNonce={dizzyNonce}
            onOpenUnreadBadge={() => setBubbleFolded(false)}
            onContextMenu={handleContextMenu}
            onInteract={(interaction) => void interactAvatar(interaction)}
          />

          {/* Dynamic bottom micro-interaction slot (`0pt` idle, `64pt` actions, `88pt` composer) */}
          <div
            style={anchorMode === 'bottom' ? { height: envelope.bottomPt } : undefined}
            className={cn(
              'flex w-full items-start',
              bottomAlignClass,
              envelope.bottomPt > 0 ? 'overflow-visible pt-2.5' : 'overflow-hidden',
              anchorMode === 'top' ? 'min-h-0 flex-1' : 'shrink-0',
            )}
          >
            <AnimatePresence mode="wait" onExitComplete={onTrayExitComplete}>
              {trayMode === 'actions' ? (
                <PetActionBar
                  key="actions"
                  dnd={avatar.dnd}
                  docked={avatar.dock.side !== 'none'}
                  panelOpen={panelOpen}
                  align={align}
                  stageWidthPx={envelope.widthPt}
                  avatarCenterXPt={envelope.avatarCenterXPt}
                  onOpenComposer={() => setTrayMode('composer')}
                  onToggleDnd={() => {
                    void patchSettings({ dnd: !avatar.dnd });
                    setTrayMode('closed');
                  }}
                  onToggleDock={() => {
                    setTrayMode('closed');
                    void homieBridge.togglePetDock();
                  }}
                  onTogglePanel={handleTogglePanel}
                  onPointerActivity={scheduleActionBarIdleClose}
                />
              ) : trayMode === 'composer' ? (
                <PetMiniComposer
                  key="composer"
                  connection={machineConnection}
                  dnd={avatar.dnd}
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
