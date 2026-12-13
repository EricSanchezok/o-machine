import { AnimatePresence, motion } from 'motion/react';
import { useEffect, useRef, useState } from 'react';
import type { PetBubble as PetBubbleData, PetOverlayAlign } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { CloseIcon, ExpandDetailIcon, ReplyIcon, StopIcon } from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { extractBubbleHeadline, PetMarkdown } from '@/surfaces/pet/petMarkdown';

export interface PetBubbleProps {
  bubbles: PetBubbleData[];
  dnd: boolean;
  hostVisible?: boolean;
  stageWidthPx: number;
  avatarCenterXPt: number;
  align: PetOverlayAlign;
  composerOpen: boolean;
  foldedToBadge: boolean;
  onFoldToBadge: () => void;
  onReply: () => void;
  onOpenPanel: () => void;
  onCancelTurn: () => void;
  onDismissOne: (bubbleId: string) => void;
  onExitComplete?: () => void;
}

const BUBBLE_FOLD_DELAY_MS = 15_000;
const MAX_VISIBLE_STACK_LAYERS = 5;

function CornerHoverIcons({
  onReply,
  onOpenPanel,
  onDismiss,
}: {
  onReply: () => void;
  onOpenPanel: () => void;
  onDismiss: () => void;
}) {
  return (
    <div
      data-no-drag="true"
      className="homie-tactile pointer-events-none absolute top-2 right-2 z-30 flex items-center gap-0.5 rounded-pill px-1 py-0.5 opacity-0 transition-opacity duration-150 group-hover:pointer-events-auto group-hover:opacity-100"
    >
      <motion.button
        type="button"
        title="追问"
        aria-label="追问"
        whileTap={{ scale: 0.88 }}
        transition={SPRING_SNAPPY}
        onClick={(ev) => {
          ev.stopPropagation();
          onReply();
        }}
        className="flex h-5 w-5 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
      >
        <ReplyIcon className="h-3 w-3" />
      </motion.button>
      <motion.button
        type="button"
        title="在主面板打开"
        aria-label="在主面板打开"
        whileTap={{ scale: 0.88 }}
        transition={SPRING_SNAPPY}
        onClick={(ev) => {
          ev.stopPropagation();
          onOpenPanel();
        }}
        className="flex h-5 w-5 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
      >
        <ExpandDetailIcon className="h-3 w-3" />
      </motion.button>
      <motion.button
        type="button"
        title="收起"
        aria-label="收起"
        whileTap={{ scale: 0.88 }}
        transition={SPRING_SNAPPY}
        onClick={(ev) => {
          ev.stopPropagation();
          onDismiss();
        }}
        className="flex h-5 w-5 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
      >
        <CloseIcon className="h-3 w-3" />
      </motion.button>
    </div>
  );
}

/**
 * Tactile zero-footer speech card stack floating organically above Homie.
 *
 * - Single rule for incoming replies: 15s SMS-style active card display (pauses on hover,
 *   fanned stack, composer open, or streaming), then folds cleanly into a micro unread badge
 *   on Homie's shoulder while shrinking the OS window back to tight idle (`140×136`).
 * - Multiple replies arriving within 15s stack as crisp, close-up solid paper cards (up to 5
 *   visible protruding layers); clicking any peeking shoulder fans the stack open vertically
 *   like macOS Notifications.
 * - Zero permanent text footer: pure content at rest, hover reveals quiet top-right micro-icons.
 * - Pointer beads lock strictly to `avatarCenterXPt` so docked Left/Right bubbles point straight
 *   at Homie's antenna with 0px shift.
 */
export function PetBubble({
  bubbles,
  dnd,
  hostVisible = true,
  stageWidthPx,
  avatarCenterXPt,
  align,
  composerOpen,
  foldedToBadge,
  onFoldToBadge,
  onReply,
  onOpenPanel,
  onCancelTurn,
  onDismissOne,
  onExitComplete,
}: PetBubbleProps) {
  const activeCount = useHomieStore((s) => s.chat.activity.activeCount);
  const presenceKind = useHomieStore((s) => s.chat.activity.kind);
  const streaming = activeCount > 0;
  const presenceLabel =
    activeCount > 1
      ? `处理 ${activeCount} 项中`
      : presenceKind === 'working'
        ? '查阅中'
        : presenceKind === 'replying'
          ? '回复中'
          : '思考中';

  const [hovered, setHovered] = useState(false);
  const [fanned, setFanned] = useState(false);
  const [isOverflowing, setIsOverflowing] = useState(false);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const onFoldRef = useRef(onFoldToBadge);
  onFoldRef.current = onFoldToBadge;

  const hasCards = !dnd && !foldedToBadge && bubbles.length > 0;
  const isThinkingPill = !dnd && !hasCards && streaming;
  const visible = hostVisible && (isThinkingPill || hasCards);
  const frontCard = hasCards ? (bubbles[0] ?? null) : null;
  const topCardId = frontCard?.id ?? null;
  const cardCount = bubbles.length;

  useEffect(() => {
    if (cardCount <= 1) {
      setFanned(false);
    }
  }, [cardCount]);

  useEffect(() => {
    const box = scrollRef.current;
    if (box && topCardId) {
      box.scrollTop = 0;
    }
  }, [topCardId]);

  const frontText = frontCard?.text ?? '';
  useEffect(() => {
    const box = scrollRef.current;
    if (!box || !visible || fanned || frontText.length === 0) {
      setIsOverflowing(false);
      return;
    }
    setIsOverflowing(box.scrollHeight > box.clientHeight + 3);
  }, [fanned, frontText, visible]);

  // Unified 15-second SMS-style auto-fold into micro unread badge (pauses on hover, fan-out,
  // active composer, or live streaming; resets whenever a newer bubble arrives or re-opens).
  useEffect(() => {
    if (!hasCards || !topCardId || hovered || fanned || composerOpen || streaming) return;
    const timer = window.setTimeout(() => {
      onFoldRef.current();
    }, BUBBLE_FOLD_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [composerOpen, fanned, hasCards, hovered, streaming, topCardId]);

  const alignClass =
    align === 'right' ? 'items-end' : align === 'left' ? 'items-start' : 'items-center';
  const beadX = Math.max(24, Math.min(stageWidthPx - 24, Math.round(avatarCenterXPt)));

  const visibleStackCount = Math.min(cardCount, MAX_VISIBLE_STACK_LAYERS);
  const stepPx = hovered ? 12 : 9;
  const topHeadroom = !fanned && visibleStackCount > 1 ? (visibleStackCount - 1) * stepPx : 0;

  return (
    <div className="flex h-full w-full flex-col justify-end pt-2 pb-1">
      <AnimatePresence onExitComplete={onExitComplete}>
        {visible ? (
          <motion.div
            key="pet-bubble"
            data-no-drag="true"
            initial={{ opacity: 0, y: 10, scale: 0.94 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{
              opacity: 0,
              y: 6,
              scale: 0.94,
              transition: { duration: 0.14, ease: 'easeIn' },
            }}
            transition={SPRING_FLUID}
            onMouseEnter={() => setHovered(true)}
            onMouseLeave={() => setHovered(false)}
            className="flex w-full flex-col"
          >
            <div className={cn('flex w-full flex-col px-3', alignClass)}>
              {isThinkingPill ? (
                <div className="homie-tactile inline-flex items-center gap-2 rounded-pill py-1.5 pr-2 pl-3 text-xs text-secondary">
                  <span aria-hidden="true" className="inline-flex items-center gap-1">
                    <span
                      className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-accent"
                      style={{ animationDelay: '0ms' }}
                    />
                    <span
                      className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-accent"
                      style={{ animationDelay: '160ms' }}
                    />
                    <span
                      className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-accent"
                      style={{ animationDelay: '320ms' }}
                    />
                  </span>
                  <span className="max-w-[180px] truncate font-medium">{presenceLabel}</span>
                  <motion.button
                    type="button"
                    title="停止"
                    aria-label="停止"
                    whileTap={{ scale: 0.88 }}
                    transition={SPRING_SNAPPY}
                    onClick={onCancelTurn}
                    className="flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-pill bg-wash text-muted transition-colors outline-none hover:bg-err-wash hover:text-err"
                  >
                    <StopIcon className="h-2.5 w-2.5" />
                  </motion.button>
                </div>
              ) : fanned && cardCount > 1 ? (
                <div className="w-[324px] max-w-full">
                  <div className="mb-1.5 flex items-center justify-between px-1 text-2xs text-muted">
                    <span className="tabular-nums">共 {cardCount} 条未读</span>
                    <button
                      type="button"
                      onClick={() => setFanned(false)}
                      className="homie-tactile cursor-pointer rounded-pill px-2.5 py-0.5 text-2xs font-medium text-secondary transition-colors outline-none hover:text-primary"
                    >
                      收拢
                    </button>
                  </div>
                  <div className="homie-scroll max-h-[244px] space-y-1.5 overflow-y-auto pr-0.5">
                    {bubbles
                      .slice()
                      .reverse()
                      .map((card) => (
                        <div
                          key={card.id}
                          className="group homie-tactile relative overflow-hidden rounded-lg px-3.5 py-2.5 text-left text-xs leading-relaxed text-primary select-text"
                        >
                          <CornerHoverIcons
                            onReply={onReply}
                            onOpenPanel={onOpenPanel}
                            onDismiss={() => onDismissOne(card.id)}
                          />
                          {card.replyPreview ? (
                            <p className="mb-1 truncate border-l-2 border-accent/45 pl-2 text-2xs text-muted">
                              {card.replyPreview}
                            </p>
                          ) : null}
                          <PetMarkdown text={card.text} streaming={false} />
                          {card.truncated ? (
                            <button
                              type="button"
                              onClick={onOpenPanel}
                              className="mt-1.5 inline-flex cursor-pointer items-center text-2xs font-medium text-accent transition-colors outline-none hover:text-accent-hover"
                            >
                              在主面板查看完整回复 ↗
                            </button>
                          ) : null}
                        </div>
                      ))}
                  </div>
                </div>
              ) : frontCard ? (
                <div
                  className={cn(
                    'relative',
                    cardCount > 1 ? 'w-[324px] max-w-full' : 'w-fit max-w-[324px]',
                  )}
                  style={{ paddingTop: topHeadroom }}
                >
                  {/* Close-up solid tactile back cards protruding cleanly above front card top edge */}
                  {cardCount > 1
                    ? bubbles
                        .slice(1, MAX_VISIBLE_STACK_LAYERS)
                        .map((backCard, idx) => {
                          const depth = idx + 1;
                          const topOffset = (visibleStackCount - 1 - depth) * stepPx;
                          const scaleX = 1 - depth * 0.024;
                          const opacity = 1 - depth * 0.06;
                          return { backCard, depth, topOffset, scaleX, opacity };
                        })
                        .reverse()
                        .map(({ backCard, depth, topOffset, scaleX, opacity }) => (
                          <button
                            key={backCard.id}
                            type="button"
                            title={extractBubbleHeadline(backCard.text)}
                            aria-label={`展开 ${cardCount} 条叠层消息`}
                            onClick={() => setFanned(true)}
                            style={{
                              top: topOffset,
                              bottom: depth * 2,
                              transform: `scaleX(${scaleX})`,
                              opacity,
                              zIndex: 20 - depth,
                            }}
                            className="homie-tactile absolute inset-x-0 cursor-pointer rounded-lg transition-all duration-200 outline-none"
                          />
                        ))
                    : null}

                  {/* Subtle floating stack pill strictly above the top shoulder (zero card overlap) */}
                  {cardCount > 1 ? (
                    <button
                      type="button"
                      onClick={() => setFanned(true)}
                      aria-label={`展开 ${cardCount} 条叠层消息`}
                      className="homie-tactile absolute -top-6 right-1 z-40 cursor-pointer rounded-pill px-2 py-0.5 text-2xs font-medium text-secondary tabular-nums transition-colors outline-none hover:text-primary"
                    >
                      叠层 · {cardCount}
                    </button>
                  ) : null}

                  {/* Front active card (pure content, zero permanent footer, hover micro-icons) */}
                  <div className="group homie-tactile relative z-30 overflow-hidden rounded-lg text-left text-xs leading-relaxed text-primary">
                    <CornerHoverIcons
                      onReply={onReply}
                      onOpenPanel={onOpenPanel}
                      onDismiss={() => onDismissOne(frontCard.id)}
                    />
                    <div
                      ref={scrollRef}
                      className={cn(
                        'homie-scroll max-h-[220px] overflow-y-auto px-3.5 py-2.5 select-text',
                        isOverflowing && 'pet-bubble-scroll',
                      )}
                    >
                      {frontCard.replyPreview ? (
                        <p className="mb-1 truncate border-l-2 border-accent/45 pl-2 text-2xs text-muted">
                          {frontCard.replyPreview}
                        </p>
                      ) : null}
                      <PetMarkdown text={frontCard.text} streaming={false} />
                      {frontCard.truncated ? (
                        <button
                          type="button"
                          onClick={onOpenPanel}
                          className="mt-1.5 inline-flex cursor-pointer items-center text-2xs font-medium text-accent transition-colors outline-none hover:text-accent-hover"
                        >
                          在主面板查看完整回复 ↗
                        </button>
                      ) : null}
                    </div>
                  </div>
                </div>
              ) : null}
            </div>

            {/* Two tiny porcelain pointer beads strictly locked to Homie's antenna X */}
            <div aria-hidden="true" className="pointer-events-none relative mt-1 h-3.5 w-full">
              <span
                style={{ left: beadX }}
                className="homie-tactile absolute top-0 block h-2 w-2 -translate-x-1/2 rounded-pill"
              />
              <span
                style={{ left: beadX }}
                className="homie-tactile absolute top-2.5 block h-1 w-1 -translate-x-1/2 rounded-pill opacity-85"
              />
            </div>
          </motion.div>
        ) : null}
      </AnimatePresence>
    </div>
  );
}
