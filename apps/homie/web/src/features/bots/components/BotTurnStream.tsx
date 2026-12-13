import { AnimatePresence, motion } from 'motion/react';
import { useState } from 'react';
import type { BotExecutionTrace } from '@/bridge/generated';
import { CaretDownIcon, CaretRightIcon } from '@/design/icons';
import { ITEM_VARIANTS, SPRING_FLUID } from '@/design/motion';
import { BotToolTrace } from '@/features/bots/components/BotToolTrace';

export interface BotTurnStreamProps {
  trace: BotExecutionTrace;
  live?: boolean;
}

/**
 * Transparent live/completed execution panel for a specialist `Bot` turn (collapsible reasoning
 * monologue + progressive-disclosure `BotToolTrace` + turn error banner), ready for composition
 * inside project-bound Bot threads alongside `@/design/Markdown`.
 */
export function BotTurnStream({ trace, live = false }: BotTurnStreamProps) {
  const [thinkingOpen, setThinkingOpen] = useState(false);

  const hasSteps = trace.steps.length > 0;
  const hasThinking = trace.thinkingText.trim().length > 0;
  const hasRunningStep = trace.steps.some((s) => s.status === 'running');
  const statusLabel = trace.activeCapability ?? (live ? '思考中' : '思考过程');

  return (
    <motion.div
      variants={ITEM_VARIANTS}
      initial="initial"
      animate="animate"
      exit="exit"
      transition={SPRING_FLUID}
      className="w-full space-y-2 py-0.5"
    >
      {hasSteps ? <BotToolTrace steps={trace.steps} live={live} /> : null}

      {(live && !hasRunningStep) || hasThinking ? (
        <div className="space-y-1.5">
          <button
            type="button"
            disabled={!hasThinking}
            onClick={() => {
              if (hasThinking) setThinkingOpen((v) => !v);
            }}
            className="inline-flex cursor-pointer items-center gap-1.5 text-xs font-medium text-accent outline-none disabled:cursor-default"
          >
            {live ? (
              <span className="relative flex h-2 w-2 shrink-0">
                <span className="homie-pulse-ring absolute inline-flex h-full w-full rounded-pill bg-accent" />
                <span className="relative inline-flex h-2 w-2 rounded-pill bg-accent" />
              </span>
            ) : null}
            <span className="font-mono">{statusLabel}</span>
            {hasThinking ? (
              thinkingOpen ? (
                <CaretDownIcon className="h-3 w-3 text-muted" />
              ) : (
                <CaretRightIcon className="h-3 w-3 text-muted" />
              )
            ) : null}
          </button>

          <AnimatePresence initial={false}>
            {thinkingOpen && hasThinking ? (
              <motion.div
                key="bot-live-thinking"
                initial={{ opacity: 0, height: 0 }}
                animate={{ opacity: 1, height: 'auto' }}
                exit={{ opacity: 0, height: 0 }}
                transition={SPRING_FLUID}
                className="overflow-hidden"
              >
                <p className="homie-scroll max-h-40 overflow-y-auto rounded-sm bg-wash px-3 py-2 text-xs leading-relaxed whitespace-pre-wrap text-secondary">
                  {trace.thinkingText}
                </p>
              </motion.div>
            ) : null}
          </AnimatePresence>
        </div>
      ) : null}

      {trace.lastError ? (
        <p className="rounded-sm bg-err-wash px-3 py-1.5 text-xs text-err">{trace.lastError}</p>
      ) : null}
    </motion.div>
  );
}
