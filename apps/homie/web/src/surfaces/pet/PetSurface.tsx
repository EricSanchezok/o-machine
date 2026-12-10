import { MotionConfig } from 'motion/react';
import {
  type MouseEvent,
  type PointerEvent as ReactPointerEvent,
  useEffect,
  useRef,
  useState,
} from 'react';
import { AvatarView, type DragVelocitySample } from '@/avatar';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { AvatarIntent } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { beginWindowDrag } from '@/bridge/windowDrag';
import { IconContext } from '@/design/icons';
import { PetBubble } from '@/surfaces/pet/PetBubble';

const CLICK_MAX_TRAVEL_PX = 6;

export function PetSurface() {
  const storeAvatar = useHomieStore((s) => s.avatar);
  const skin = useHomieStore((s) => s.settings.preferences.skin);
  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);
  const interactAvatar = useHomieStore((s) => s.interactAvatar);
  const dismissBubble = useHomieStore((s) => s.dismissBubble);
  const syncPetDock = useHomieStore((s) => s.syncPetDock);

  const [fileDropHover, setFileDropHover] = useState(false);
  const [previewOverride, setPreviewOverride] = useState<Partial<AvatarIntent> | null>(null);

  const dragVelocityRef = useRef<DragVelocitySample>({ vx: 0, vy: 0, dragging: false });
  const dragDecayRafRef = useRef<number>(0);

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

  // Browser-only keyboard preview shortcuts (`1..5`, `b`, `f`, `l`, `r`, `0`, `p`) for rapid visual QA
  useEffect(() => {
    if (isTauriRuntime()) return;
    function onKey(ev: KeyboardEvent) {
      if (ev.key === '1') {
        setPreviewOverride({ phase: 'idle', mood: 'neutral', dnd: false, bubble: null });
      } else if (ev.key === '2') {
        setPreviewOverride({ phase: 'thinking', mood: 'focused', dnd: false, bubble: null });
      } else if (ev.key === '3') {
        setPreviewOverride({
          phase: 'speaking',
          mood: 'neutral',
          dnd: false,
          bubble: {
            id: `demo-${Date.now()}`,
            text: '刚帮你整理好今天的代码改动啦',
            actionable: true,
          },
        });
      } else if (ev.key === '4') {
        setPreviewOverride({ phase: 'idle', mood: 'happy', dnd: false, bubble: null });
      } else if (ev.key === '5') {
        setPreviewOverride({ phase: 'sleepy', mood: 'neutral', dnd: true, bubble: null });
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

  useEffect(() => {
    return () => {
      if (dragDecayRafRef.current) cancelAnimationFrame(dragDecayRafRef.current);
    };
  }, []);

  const avatar: AvatarIntent = previewOverride
    ? { ...storeAvatar, ...previewOverride }
    : storeAvatar;

  function handlePointerDown(ev: ReactPointerEvent<HTMLDivElement>) {
    // Let double-click trigger the playful poke reaction without dragging or toggling panel.
    if (ev.detail >= 2) return;

    beginWindowDrag(ev, {
      onDragStart: () => {
        if (dragDecayRafRef.current) cancelAnimationFrame(dragDecayRafRef.current);
        dragVelocityRef.current = { vx: 0, vy: 0, dragging: true };
      },
      onDragMove: (vx, vy) => {
        // Low-pass filter instantaneous screen velocity so scarf trailing feels silky smooth
        const cur = dragVelocityRef.current;
        dragVelocityRef.current = {
          vx: cur.vx * 0.45 + vx * 0.55,
          vy: cur.vy * 0.45 + vy * 0.55,
          dragging: true,
        };
      },
      onDragEnd: (movedDist) => {
        dragVelocityRef.current = { vx: 0, vy: 0, dragging: false };
        if (movedDist < CLICK_MAX_TRAVEL_PX) {
          void interactAvatar({ kind: 'click' });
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
            skin={skin}
            dragVelocityRef={dragVelocityRef}
            fileDropHover={fileDropHover}
            onInteract={(interaction) => void interactAvatar(interaction)}
          />
        </div>
      </IconContext.Provider>
    </MotionConfig>
  );
}
