import { MotionConfig, useMotionValue } from 'motion/react';
import { type MouseEvent, useCallback, useEffect, useRef, useState } from 'react';
import { useShallow } from 'zustand/react/shallow';
import { BoopFaceAvatar, isBoopFaceAntennaHit } from '@/avatar/boopface/BoopFaceAvatar';
import type { AvatarVisualIntent } from '@/avatar/types';
import { HOMIE_EVENTS, homieBridge, isTauriRuntime } from '@/bridge/client';
import type { PetDockSide, PetDragFeedback } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { useHomieSurfaceSync } from '@/bridge/useHomieSurfaceSync';
import { bindWindowDragSurface } from '@/bridge/windowDrag';
import { cn } from '@/design/cn';
import { IconContext } from '@/design/icons';

const TAP_MAX_HOLD_MS = 220;
const DOUBLE_CLICK_GUARD_MS = 320;
const AVATAR_WIDTH_PAD_PT = 32;
const AVATAR_HEIGHT_PAD_PT = 28;

/**
 * Box 1 (`pet`): immutable tight desktop companion stage hosting ONLY `BoopFaceAvatar`.
 *
 * This window never resizes or shifts on click, tray toggle, composer open, or incoming bubbles —
 * companion controls live in fixed-size satellite windows (`pet-tray` and non-focusable
 * `pet-bubble`), guaranteeing physically 0px displacement and 0-frame flicker on macOS.
 */
export function PetSurface() {
  useHomieSurfaceSync('pet');

  const hydrated = useHomieStore((s) => s.hydrated);
  // Fine-grained non-gaze selector: 20Hz `avatar.gaze` changes are consumed imperatively inside
  // `useBoopFaceGaze` so `PetSurface` and `BoopFaceAvatar` perform 0 re-renders on cursor motion.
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
        chatActivity: s.avatar.chatActivity,
      }),
    ),
  );
  const streaming = storeAvatar.chatActivity.activeCount > 0;
  const bubbleFolded = useHomieStore((s) => s.petOverlay.bubbleFolded);
  const panelSkin = useHomieStore((s) => s.settings.preferences.panelSkin);
  const avatarSkin = useHomieStore((s) => s.settings.preferences.avatarSkin);
  const avatarRoundness = useHomieStore((s) => s.settings.preferences.avatarRoundness);
  const avatarSize = useHomieStore((s) => s.settings.preferences.avatarSize);
  const interactAvatar = useHomieStore((s) => s.interactAvatar);
  const setPetTray = useHomieStore((s) => s.setPetTray);
  const openPetComposer = useHomieStore((s) => s.openPetComposer);
  const setPetBubbleFolded = useHomieStore((s) => s.setPetBubbleFolded);

  const avatarBodyRef = useRef<HTMLDivElement | null>(null);
  const lastDownAtRef = useRef<number>(0);
  const pressGenRef = useRef<number>(0);
  const tiltMV = useMotionValue(0);

  const [fileDropHover, setFileDropHover] = useState(false);
  const [pressActive, setPressActive] = useState(false);
  const [lifting, setLifting] = useState(false);
  const [nearEdge, setNearEdge] = useState<PetDockSide>('none');
  const [tapNonce, setTapNonce] = useState(0);
  const [dizzyNonce, setDizzyNonce] = useState(0);
  const [previewOverride, setPreviewOverride] = useState<Partial<AvatarVisualIntent> | null>(null);
  const [previewBadgeCount, setPreviewBadgeCount] = useState<number | null>(null);

  const applyDragFeedback = useCallback(
    (fb: PetDragFeedback) => {
      tiltMV.set(fb.tiltDeg);
      setLifting((prev) => (prev === fb.lifting ? prev : fb.lifting));
      setNearEdge((prev) => (prev === fb.nearEdge ? prev : fb.nearEdge));
    },
    [tiltMV],
  );

  // Subscribe to live drag feedback events (`pet` window only).
  useEffect(() => {
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void homieBridge
      .onEvent<PetDragFeedback>(HOMIE_EVENTS.WINDOW_PET_DRAG, applyDragFeedback)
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
  }, [applyDragFeedback]);

  // Pressing Escape while `pet` is focused cleanly closes `pet-tray`.
  useEffect(() => {
    function handleKeyDown(ev: KeyboardEvent) {
      if (ev.key === 'Escape' && useHomieStore.getState().petOverlay.tray !== 'closed') {
        void setPetTray('closed');
      }
    }
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [setPetTray]);

  // Native 120Hz OS-cursor drag + instant 0ms Tap (`pet-tray` toggle) vs Hold (`press-squeeze`)
  // arbitration, scoped strictly to BoopFace's body container.
  useEffect(() => {
    if (!hydrated) return;
    const body = avatarBodyRef.current;
    if (!body) return;
    let activePressGen = 0;
    return bindWindowDragSurface(body, {
      shouldIgnore: (clientX, clientY, detail) => {
        if (isBoopFaceAntennaHit(body, clientX, clientY)) return true;
        const now = performance.now();
        const isSecondTap = now - lastDownAtRef.current < DOUBLE_CLICK_GUARD_MS;
        if (isSecondTap || detail >= 2) {
          pressGenRef.current += 1;
          lastDownAtRef.current = 0;
          if (useHomieStore.getState().petOverlay.tray !== 'closed') {
            void setPetTray('closed');
          }
          return true;
        }
        lastDownAtRef.current = now;
        return false;
      },
      onStart: () => {
        pressGenRef.current += 1;
        activePressGen = pressGenRef.current;
        setPressActive(true);
      },
      onBrowserDragFeedback: applyDragFeedback,
      onEnd: (outcome) => {
        setPressActive(false);
        if (activePressGen !== pressGenRef.current) {
          return;
        }
        if (outcome.shook) {
          setDizzyNonce((n) => n + 1);
        } else if (!outcome.moved && outcome.holdMs < TAP_MAX_HOLD_MS) {
          setTapNonce((n) => n + 1);
          const next = useHomieStore.getState().petOverlay.tray === 'closed' ? 'actions' : 'closed';
          void setPetTray(next);
        }
      },
    });
  }, [applyDragFeedback, hydrated, setPetTray]);

  // Native Finder drag-and-drop onto Homie stages attachments and opens `pet-tray` in composer mode.
  useEffect(() => {
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void homieBridge
      .onFileDrop(
        (paths) => {
          const cleaned = paths.map((p) => p.trim()).filter((p) => p.length > 0);
          if (cleaned.length === 0) return;
          void openPetComposer(cleaned);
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
  }, [interactAvatar, openPetComposer]);

  // Browser-only keyboard QA shortcuts (`1..9`, `t`, `b`, `f`, `l`, `r`, `0`, `p`)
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
        setPreviewBadgeCount(null);
        setPreviewOverride((prev) => ({ ...prev, phase: 'idle', mood: 'neutral', dnd: false }));
      } else if (ev.key === '2') {
        setPreviewOverride((prev) => ({ ...prev, phase: 'thinking', mood: 'focused', dnd: false }));
      } else if (ev.key === '3') {
        setPreviewOverride((prev) => ({
          ...prev,
          phase: 'inspecting',
          mood: 'focused',
          activeCapability: 'memory.search',
          dnd: false,
        }));
      } else if (ev.key === '5') {
        setPreviewOverride((prev) => ({ ...prev, phase: 'typing', mood: 'curious', dnd: false }));
      } else if (ev.key === '6') {
        setPreviewOverride((prev) => ({ ...prev, phase: 'idle', mood: 'happy', dnd: false }));
      } else if (ev.key === '8') {
        setPreviewOverride((prev) => ({ ...prev, phase: 'sleepy', mood: 'neutral', dnd: true }));
      } else if (ev.key === '9') {
        setDizzyNonce((n) => n + 1);
      } else if (ev.key.toLowerCase() === 't') {
        setPreviewBadgeCount((cur) => (cur ? null : 3));
      } else if (ev.key.toLowerCase() === 'b') {
        setPreviewOverride((prev) => {
          const count = prev?.activeBots?.length ?? 0;
          if (count === 0) {
            return {
              ...prev,
              activeBots: [{ id: 'bot-mc', name: 'mc-companion', status: 'running' }],
            };
          }
          if (count === 1) {
            return {
              ...prev,
              activeBots: [
                { id: 'bot-mc', name: 'mc-companion', status: 'running' },
                { id: 'bot-todo', name: 'todo-tester', status: 'running' },
                { id: 'bot-diag', name: 'ws-diag', status: 'failed' },
              ],
            };
          }
          return { ...prev, activeBots: [] };
        });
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

  const clampedSize = Math.max(72, Math.min(160, Math.round(avatarSize)));
  const tightWidthPt = clampedSize + AVATAR_WIDTH_PAD_PT;
  const tightHeightPt = clampedSize + AVATAR_HEIGHT_PAD_PT;

  const unreadBadgeCount =
    previewBadgeCount ?? (!avatar.dnd && bubbleFolded && !streaming ? avatar.bubbles.length : 0);

  function handleContextMenu(ev: MouseEvent<HTMLDivElement>) {
    ev.preventDefault();
    void homieBridge.showPetContextMenu();
  }

  return (
    <MotionConfig reducedMotion="user">
      <IconContext.Provider value={{ weight: 'fill', mirrored: false }}>
        <div
          role="application"
          aria-label="Homie 桌宠舞台"
          data-envelope={`${tightWidthPt}x${tightHeightPt}`}
          style={isTauriRuntime() ? undefined : { width: tightWidthPt, height: tightHeightPt }}
          className={cn(
            'flex items-center justify-center overflow-hidden bg-transparent select-none',
            isTauriRuntime() ? 'h-full w-full' : 'm-auto',
          )}
        >
          {hydrated ? (
            <BoopFaceAvatar
              intent={avatar}
              panelSkin={panelSkin}
              avatarSkin={avatarSkin}
              avatarRoundness={avatarRoundness}
              avatarSize={clampedSize}
              unreadBadgeCount={unreadBadgeCount}
              bodyRef={avatarBodyRef}
              fileDropHover={fileDropHover}
              pressActive={pressActive}
              lifting={lifting}
              nearEdge={nearEdge}
              tiltDeg={tiltMV}
              tapNonce={tapNonce}
              dizzyNonce={dizzyNonce}
              onOpenUnreadBadge={() => {
                setPreviewBadgeCount(null);
                void setPetBubbleFolded(false);
              }}
              onContextMenu={handleContextMenu}
              onInteract={(interaction) => void interactAvatar(interaction)}
            />
          ) : null}
        </div>
      </IconContext.Provider>
    </MotionConfig>
  );
}
