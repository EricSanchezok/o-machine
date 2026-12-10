import { MotionConfig } from 'motion/react';
import {
  type MouseEvent,
  type PointerEvent as ReactPointerEvent,
  useEffect,
  useRef,
  useState,
} from 'react';
import { AvatarView, isBoopFaceAntennaHit } from '@/avatar';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { AvatarIntent } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { beginWindowDrag } from '@/bridge/windowDrag';
import { IconContext } from '@/design/icons';
import { PetBubble } from '@/surfaces/pet/PetBubble';

const CLICK_MAX_TRAVEL_PX = 6;
const CLICK_MAX_HOLD_MS = 280;
const SHAKE_MIN_VX = 14;
const SHAKE_WINDOW_MS = 750;
const SHAKE_FLIPS_TO_DIZZY = 3;

export function PetSurface() {
  const storeAvatar = useHomieStore((s) => s.avatar);
  const uiSkin = useHomieStore((s) => s.settings.preferences.skin);
  const avatarSkin = useHomieStore((s) => s.settings.preferences.avatarSkin);
  const avatarRoundness = useHomieStore((s) => s.settings.preferences.avatarRoundness);
  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);
  const interactAvatar = useHomieStore((s) => s.interactAvatar);
  const dismissBubble = useHomieStore((s) => s.dismissBubble);
  const syncPetDock = useHomieStore((s) => s.syncPetDock);

  const stageRef = useRef<HTMLDivElement | null>(null);
  const [fileDropHover, setFileDropHover] = useState(false);
  const [tapNonce, setTapNonce] = useState(0);
  const [dizzyNonce, setDizzyNonce] = useState(0);
  const [previewOverride, setPreviewOverride] = useState<Partial<AvatarIntent> | null>(null);

  const shakeRef = useRef({
    lastDir: 0,
    flips: 0,
    windowStart: 0,
    lastDizzyAt: 0,
  });

  useEffect(() => {
    void hydrate();
    let cleanup: (() => void) | undefined;
    void subscribe().then((unlisten) => {
      cleanup = unlisten;
    });
    return () => cleanup?.();
  }, [hydrate, subscribe]);

  // Native Finder drag-and-drop onto Homie (Drop-to-Ask)
  useEffect(() => {
    let cleanup: (() => void) | undefined;
    void homieBridge
      .onFileDrop(
        (paths) => {
          if (paths.length > 0) {
            void interactAvatar({ kind: 'drop_files', paths });
          }
        },
        (hovering) => setFileDropHover(hovering),
      )
      .then((unlisten) => {
        cleanup = unlisten;
      });
    return () => cleanup?.();
  }, [interactAvatar]);

  // Browser-only keyboard QA shortcuts (`1..9`, `b`, `f`, `l`, `r`, `0`, `p`)
  useEffect(() => {
    if (isTauriRuntime()) return;
    function onKey(ev: KeyboardEvent) {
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
            text: '刚帮你整理好今天的代码改动啦',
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

  const avatar: AvatarIntent = previewOverride
    ? { ...storeAvatar, ...previewOverride }
    : storeAvatar;

  function handlePointerDown(ev: ReactPointerEvent<HTMLDivElement>) {
    // Let double-click trigger playful love poke and let BoopFace handle native antenna-drag.
    if (ev.detail >= 2) return;
    if (isBoopFaceAntennaHit(stageRef.current, ev.clientX, ev.clientY)) return;

    beginWindowDrag(ev, {
      onDragStart: () => {
        shakeRef.current.flips = 0;
        shakeRef.current.lastDir = 0;
        shakeRef.current.windowStart = performance.now();
      },
      onDragMove: (vx) => {
        if (Math.abs(vx) < SHAKE_MIN_VX) return;
        const now = performance.now();
        const tracker = shakeRef.current;
        if (now - tracker.lastDizzyAt < 2500) return;

        if (now - tracker.windowStart > SHAKE_WINDOW_MS) {
          tracker.windowStart = now;
          tracker.flips = 0;
          tracker.lastDir = vx > 0 ? 1 : -1;
          return;
        }
        const dir = vx > 0 ? 1 : -1;
        if (tracker.lastDir !== 0 && dir !== tracker.lastDir) {
          tracker.flips += 1;
          if (tracker.flips >= SHAKE_FLIPS_TO_DIZZY) {
            tracker.lastDizzyAt = now;
            tracker.flips = 0;
            setDizzyNonce((n) => n + 1);
          }
        }
        tracker.lastDir = dir;
      },
      onDragEnd: (movedDist, holdMs) => {
        if (movedDist < CLICK_MAX_TRAVEL_PX) {
          // Crisp click wakes/toggles Panel + gives an instant happy tap bounce; longer holds let
          // BoopFace play its native mochi `press-squeeze` without toggling the panel on release.
          if (holdMs < CLICK_MAX_HOLD_MS) {
            setTapNonce((n) => n + 1);
            void interactAvatar({ kind: 'click' });
          }
        } else {
          void syncPetDock();
        }
      },
    });
  }

  function handleContextMenu(ev: MouseEvent<HTMLDivElement>) {
    ev.preventDefault();
    void homieBridge.showPetContextMenu();
  }

  function handleBubbleOpen() {
    void dismissBubble();
    void homieBridge.openPanel();
  }

  return (
    <MotionConfig reducedMotion="user">
      <IconContext.Provider value={{ weight: 'fill', mirrored: false }}>
        <div
          ref={stageRef}
          role="application"
          aria-label="Homie 桌宠舞台"
          onPointerDown={handlePointerDown}
          onContextMenu={handleContextMenu}
          className="flex h-full w-full cursor-grab flex-col items-center justify-end overflow-hidden bg-transparent select-none active:cursor-grabbing"
        >
          <PetBubble
            bubble={avatar.bubble}
            onOpen={handleBubbleOpen}
            onDismiss={() => void dismissBubble()}
          />

          <AvatarView
            intent={avatar}
            uiSkin={uiSkin}
            avatarSkin={avatarSkin}
            avatarRoundness={avatarRoundness}
            fileDropHover={fileDropHover}
            tapNonce={tapNonce}
            dizzyNonce={dizzyNonce}
            onInteract={(interaction) => void interactAvatar(interaction)}
          />
        </div>
      </IconContext.Provider>
    </MotionConfig>
  );
}
