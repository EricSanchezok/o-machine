import { MotionConfig } from 'motion/react';
import { type MouseEvent, useEffect, useRef, useState } from 'react';
import { AvatarView, isBoopFaceAntennaHit } from '@/avatar';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { AvatarIntent } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { bindWindowDragSurface } from '@/bridge/windowDrag';
import { IconContext } from '@/design/icons';
import { PetBubble } from '@/surfaces/pet/PetBubble';

const CLICK_MAX_HOLD_MS = 320;
const DOUBLE_CLICK_GUARD_MS = 320;

export function PetSurface() {
  const storeAvatar = useHomieStore((s) => s.avatar);
  const uiSkin = useHomieStore((s) => s.settings.preferences.skin);
  const avatarSkin = useHomieStore((s) => s.settings.preferences.avatarSkin);
  const avatarRoundness = useHomieStore((s) => s.settings.preferences.avatarRoundness);
  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);
  const interactAvatar = useHomieStore((s) => s.interactAvatar);
  const dismissBubble = useHomieStore((s) => s.dismissBubble);

  const stageRef = useRef<HTMLDivElement | null>(null);
  const lastDownAtRef = useRef<number>(0);
  const [fileDropHover, setFileDropHover] = useState(false);
  const [pressActive, setPressActive] = useState(false);
  const [tapNonce, setTapNonce] = useState(0);
  const [dizzyNonce, setDizzyNonce] = useState(0);
  const [releaseNonce, setReleaseNonce] = useState(0);
  const [previewOverride, setPreviewOverride] = useState<Partial<AvatarIntent> | null>(null);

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

  // Native 120Hz OS-cursor drag + click/hold arbitration (supports both normal and chorded mice).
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
          return true;
        }
        lastDownAtRef.current = now;
        return false;
      },
      onStart: () => setPressActive(true),
      onEnd: (outcome) => {
        setPressActive(false);
        if (outcome.shook) {
          setDizzyNonce((n) => n + 1);
        } else if (outcome.moved) {
          setReleaseNonce((n) => n + 1);
        } else if (outcome.holdMs < CLICK_MAX_HOLD_MS) {
          setTapNonce((n) => n + 1);
          if (!isTauriRuntime()) {
            void interactAvatar({ kind: 'click' });
          }
        } else {
          setReleaseNonce((n) => n + 1);
        }
      },
    });
  }, [interactAvatar]);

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
            pressActive={pressActive}
            tapNonce={tapNonce}
            dizzyNonce={dizzyNonce}
            releaseNonce={releaseNonce}
            onInteract={(interaction) => void interactAvatar(interaction)}
          />
        </div>
      </IconContext.Provider>
    </MotionConfig>
  );
}
