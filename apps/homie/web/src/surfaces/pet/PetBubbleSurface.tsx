import { MotionConfig } from 'motion/react';
import { useMemo, useState } from 'react';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type {
  PetBubble as PetBubbleData,
  PetBubblePlacement,
  PetOverlayAlign,
} from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { useHomieSurfaceSync } from '@/bridge/useHomieSurfaceSync';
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
    replyPreview: null,
  },
  {
    id: 'qa-bubble-2',
    text: '**mac-scout 只读体检完成**\n\n磁盘剩余 184 GB，Homebrew / Docker / Git 均正常，全程只读零改动。',
    truncated: false,
    replyPreview: '帮我查一下本机环境和磁盘',
  },
  {
    id: 'qa-bubble-3',
    text: '**21:00 定时提醒**\n\n该写今天的三行总结啦，要不要顺手存入长期记忆库？',
    truncated: false,
    replyPreview: null,
  },
];

function readBrowserBubblePreview(): {
  demo: 'stack' | 'single' | null;
  align: PetOverlayAlign | null;
  placement: PetBubblePlacement | null;
} {
  if (isTauriRuntime() || typeof window === 'undefined') {
    return { demo: null, align: null, placement: null };
  }
  const params = new URLSearchParams(window.location.search);
  const rawDemo = params.get('demo');
  const rawAlign = params.get('align');
  const rawPlacement = params.get('placement');
  return {
    demo: rawDemo === 'single' ? 'single' : rawDemo === 'none' ? null : 'stack',
    align: rawAlign === 'left' || rawAlign === 'center' || rawAlign === 'right' ? rawAlign : null,
    placement:
      rawPlacement === 'above' ||
      rawPlacement === 'left' ||
      rawPlacement === 'right' ||
      rawPlacement === 'below'
        ? rawPlacement
        : null,
  };
}

/**
 * Companion satellite window (`pet-bubble`, fixed `348×308 pt`, non-focusable, zero WebGL)
 * hosting the live thinking pill and 5-card paper speech stack with quadrant-aware placement.
 */
export function PetBubbleSurface() {
  useHomieSurfaceSync('pet-bubble');
  const preview = useMemo(() => readBrowserBubblePreview(), []);

  const storeBubbles = useHomieStore((s) => s.avatar.bubbles);
  const dnd = useHomieStore((s) => s.avatar.dnd);
  const petOverlay = useHomieStore((s) => s.petOverlay);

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

  const usingPreview = !isTauriRuntime() && storeBubbles.length === 0 && demoBubbles.length > 0;
  const bubbles = usingPreview ? demoBubbles : storeBubbles;
  const placement = preview.placement ?? petOverlay.bubblePlacement;
  const align =
    preview.align ??
    (placement === 'left' ? 'right' : placement === 'right' ? 'left' : petOverlay.bubbleAlign);
  const anchorXPt =
    preview.align === 'left'
      ? 70
      : preview.align === 'right'
        ? PET_BUBBLE_WIDTH_PT - 70
        : petOverlay.bubbleAnchorXPt;
  const anchorYPt = preview.placement ? 76 : petOverlay.bubbleAnchorYPt;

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
          data-bubble-placement={placement}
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
            hostVisible={!isTauriRuntime() || petOverlay.bubbleVisible}
            stageWidthPx={PET_BUBBLE_WIDTH_PT}
            avatarCenterXPt={anchorXPt}
            avatarCenterYPt={anchorYPt}
            align={align}
            placement={placement}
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
