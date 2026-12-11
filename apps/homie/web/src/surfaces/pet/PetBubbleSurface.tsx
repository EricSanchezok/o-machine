import { MotionConfig } from 'motion/react';
import { useEffect, useMemo, useState } from 'react';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { PetBubble as PetBubbleData, PetOverlayAlign } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { IconContext } from '@/design/icons';
import { PetBubble } from '@/surfaces/pet/PetBubble';

const PET_BUBBLE_WIDTH_PT = 348;
const PET_BUBBLE_HEIGHT_PT = 308;

const QA_DEMO_BUBBLES: PetBubbleData[] = [
  {
    id: 'qa-bubble-1',
    text: '现在真能跑了 ✅\n\n| 项 | 值 |\n|---|---|\n| 芯片/系统 | Apple Silicon arm64 / macOS |\n| 工作区节点 | `ws-homie-om1-6ga…` (Seatbelt) |\n| 工具链 | `rust 1.98` · `node 22` · `python 3.13` |',
    truncated: false,
  },
  {
    id: 'qa-bubble-2',
    text: '**mac-scout 只读体检完成**\n\n磁盘剩余 184 GB，Homebrew / Docker / Git 均正常，全程只读零改动。',
    truncated: false,
  },
  {
    id: 'qa-bubble-3',
    text: '**21:00 定时提醒**\n\n该写今天的三行总结啦，要不要顺手存入长期记忆库？',
    truncated: false,
  },
];

function readBrowserBubblePreview(): {
  demo: 'stack' | 'single' | null;
  align: PetOverlayAlign | null;
} {
  if (isTauriRuntime() || typeof window === 'undefined') {
    return { demo: null, align: null };
  }
  const params = new URLSearchParams(window.location.search);
  const rawDemo = params.get('demo');
  const rawAlign = params.get('align');
  return {
    demo: rawDemo === 'single' ? 'single' : rawDemo === 'none' ? null : 'stack',
    align: rawAlign === 'left' || rawAlign === 'center' || rawAlign === 'right' ? rawAlign : null,
  };
}

/**
 * Companion satellite window (`pet-bubble`, fixed `348×308 pt`, non-focusable, zero WebGL)
 * hosting the live thinking pill and 5-card paper speech stack above Homie.
 */
export function PetBubbleSurface() {
  const preview = useMemo(() => readBrowserBubblePreview(), []);

  const storeBubbles = useHomieStore((s) => s.avatar.bubbles);
  const dnd = useHomieStore((s) => s.avatar.dnd);
  const petOverlay = useHomieStore((s) => s.petOverlay);

  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);
  const cancelTurn = useHomieStore((s) => s.cancelTurn);
  const dismissAvatarBubble = useHomieStore((s) => s.dismissAvatarBubble);
  const setPetTray = useHomieStore((s) => s.setPetTray);
  const openPetComposer = useHomieStore((s) => s.openPetComposer);
  const setPetBubbleFolded = useHomieStore((s) => s.setPetBubbleFolded);

  const [demoBubbles, setDemoBubbles] = useState<PetBubbleData[]>(() => {
    if (preview.demo === 'single') return QA_DEMO_BUBBLES.slice(0, 1);
    if (preview.demo === 'stack') return QA_DEMO_BUBBLES;
    return [];
  });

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

  const usingPreview = !isTauriRuntime() && storeBubbles.length === 0 && demoBubbles.length > 0;
  const bubbles = usingPreview ? demoBubbles : storeBubbles;
  const align = preview.align ?? petOverlay.bubbleAlign;
  const anchorXPt =
    preview.align === 'left'
      ? 70
      : preview.align === 'right'
        ? PET_BUBBLE_WIDTH_PT - 70
        : petOverlay.bubbleAnchorXPt;

  function handleDismissOne(bubbleId: string) {
    if (usingPreview) {
      setDemoBubbles((prev) => prev.filter((item) => item.id !== bubbleId));
      return;
    }
    void dismissAvatarBubble(bubbleId);
  }

  function handleOpenPanel() {
    void setPetTray('closed');
    if (usingPreview) {
      setDemoBubbles([]);
    } else {
      void dismissAvatarBubble();
    }
    void homieBridge.openPanel();
  }

  return (
    <MotionConfig reducedMotion="user">
      <IconContext.Provider value={{ weight: 'fill', mirrored: false }}>
        <section
          aria-label="Homie 桌宠消息气泡"
          data-bubble-align={align}
          style={
            isTauriRuntime()
              ? undefined
              : { width: PET_BUBBLE_WIDTH_PT, height: PET_BUBBLE_HEIGHT_PT }
          }
          className={cn(
            'overflow-hidden bg-transparent select-none',
            isTauriRuntime() ? 'h-full w-full' : 'm-auto',
          )}
        >
          <PetBubble
            bubbles={bubbles}
            dnd={dnd}
            stageWidthPx={PET_BUBBLE_WIDTH_PT}
            avatarCenterXPt={anchorXPt}
            align={align}
            composerOpen={petOverlay.tray === 'composer'}
            foldedToBadge={petOverlay.bubbleFolded}
            onFoldToBadge={() => void setPetBubbleFolded(true)}
            onReply={() => void openPetComposer([])}
            onOpenPanel={handleOpenPanel}
            onCancelTurn={() => void cancelTurn()}
            onDismissOne={handleDismissOne}
            onExitComplete={() => void homieBridge.hidePetSatellite('bubble')}
          />
        </section>
      </IconContext.Provider>
    </MotionConfig>
  );
}
