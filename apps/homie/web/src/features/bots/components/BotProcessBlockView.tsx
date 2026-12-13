import { AnimatePresence, motion } from 'motion/react';
import { useEffect, useState } from 'react';
import type { BotProcessBlock, BotProcessItem, BotToolCall } from '@/bridge/generated';
import { useCopyFeedback } from '@/design/clipboard';
import { cn } from '@/design/cn';
import { CaretDownIcon, CaretRightIcon } from '@/design/icons';
import { SPRING_FLUID } from '@/design/motion';

function shortToolName(raw: string): string {
  const idx = raw.lastIndexOf('__');
  if (idx >= 0 && idx + 2 < raw.length) {
    return raw.slice(idx + 2);
  }
  return raw;
}

function formatBlockDuration(ms: number | null): string | null {
  if (ms === null || !Number.isFinite(ms) || ms <= 0) return null;
  if (ms < 1_000) return `${(ms / 1_000).toFixed(1)}s`;
  const totalSec = ms / 1_000;
  if (totalSec < 60) return `${totalSec.toFixed(1)}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = Math.round(totalSec % 60);
  return secs > 0 ? `${mins}m ${secs}s` : `${mins}m`;
}

function formatLiveElapsed(ms: number): string {
  const secs = Math.max(0, Math.floor(ms / 1_000));
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  const rem = secs % 60;
  return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`;
}

function formatStepDuration(ms: number | null): string | null {
  if (ms === null || !Number.isFinite(ms) || ms < 0) return null;
  if (ms < 1_000) return `${Math.round(ms)}ms`;
  return formatBlockDuration(ms);
}

function firstLinePreview(raw: string): string {
  const line = raw
    .split(/\r?\n/)
    .map((s) => s.trim())
    .find((s) => s.length > 0);
  return line ?? '';
}

function CopyLabelButton({ text }: { text: string }) {
  const { copied, copy } = useCopyFeedback();
  return (
    <button
      type="button"
      onClick={() => void copy(text)}
      className="cursor-pointer text-2xs text-muted transition-colors outline-none hover:text-primary"
    >
      {copied ? '已复制' : '复制'}
    </button>
  );
}

function ProcessReasoningRow({ text, durationMs }: { text: string; durationMs: number | null }) {
  const [open, setOpen] = useState(false);
  const preview = firstLinePreview(text);
  const duration = formatStepDuration(durationMs);

  return (
    <div className="space-y-1">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2 py-1 text-left transition-colors outline-none hover:bg-wash"
      >
        <span className="shrink-0 text-2xs font-medium text-muted">思考</span>
        <span className="min-w-0 flex-1 truncate text-2xs text-secondary">{preview}</span>
        <span className="flex shrink-0 items-center gap-1.5">
          {duration ? <span className="font-mono text-2xs text-muted">{duration}</span> : null}
          {open ? (
            <CaretDownIcon className="h-3 w-3 text-muted" />
          ) : (
            <CaretRightIcon className="h-3 w-3 text-muted" />
          )}
        </span>
      </button>

      <AnimatePresence initial={false}>
        {open ? (
          <motion.div
            key="reasoning-detail"
            initial={{ opacity: 0, height: 0 }}
            animate={{ opacity: 1, height: 'auto' }}
            exit={{ opacity: 0, height: 0 }}
            transition={SPRING_FLUID}
            className="overflow-hidden pl-2"
          >
            <p className="homie-scroll max-h-56 overflow-y-auto rounded-sm bg-wash px-3 py-2 text-xs leading-relaxed whitespace-pre-wrap text-secondary select-text">
              {text}
            </p>
          </motion.div>
        ) : null}
      </AnimatePresence>
    </div>
  );
}

function ProcessToolRow({ call }: { call: BotToolCall }) {
  const [open, setOpen] = useState(false);
  const hasDetail = Boolean(
    (call.argsJson && call.argsJson !== '{}') || call.outputText || call.outputSummary,
  );
  const displayName = shortToolName(call.name);
  const duration = formatStepDuration(call.durationMs);

  return (
    <div className="space-y-1">
      <button
        type="button"
        disabled={!hasDetail}
        onClick={() => {
          if (hasDetail) setOpen((v) => !v);
        }}
        className={cn(
          'flex w-full items-center gap-2 rounded-sm px-2 py-1 text-left transition-colors outline-none',
          hasDetail ? 'cursor-pointer hover:bg-wash' : 'cursor-default',
        )}
      >
        {call.status === 'running' ? (
          <span className="h-1.5 w-1.5 shrink-0 animate-pulse rounded-pill bg-accent" />
        ) : call.status === 'staged' ? (
          <span className="h-1.5 w-1.5 shrink-0 rounded-pill bg-warn" />
        ) : call.status === 'error' ? (
          <span className="h-1.5 w-1.5 shrink-0 rounded-pill bg-err" />
        ) : null}

        <span title={call.name} className="shrink-0 font-mono text-xs font-medium text-primary">
          {displayName}
        </span>

        {call.argsSummary ? (
          <span className="min-w-0 flex-1 truncate text-2xs text-muted">{call.argsSummary}</span>
        ) : (
          <span className="flex-1" />
        )}

        <span className="flex shrink-0 items-center gap-1.5">
          {call.status === 'error' ? (
            <span className="text-2xs font-medium text-err">失败</span>
          ) : call.status === 'staged' ? (
            <span className="text-2xs text-muted">待生效</span>
          ) : duration ? (
            <span className="font-mono text-2xs text-muted">{duration}</span>
          ) : null}
          {hasDetail ? (
            open ? (
              <CaretDownIcon className="h-3 w-3 text-muted" />
            ) : (
              <CaretRightIcon className="h-3 w-3 text-muted" />
            )
          ) : null}
        </span>
      </button>

      <AnimatePresence initial={false}>
        {open && hasDetail ? (
          <motion.div
            key="tool-detail"
            initial={{ opacity: 0, height: 0 }}
            animate={{ opacity: 1, height: 'auto' }}
            exit={{ opacity: 0, height: 0 }}
            transition={SPRING_FLUID}
            className="overflow-hidden pl-2"
          >
            <div className="space-y-2 py-1">
              {call.argsJson && call.argsJson !== '{}' ? (
                <div className="space-y-1">
                  <div className="flex items-center justify-between px-0.5">
                    <span className="text-2xs text-muted">参数</span>
                    <CopyLabelButton text={call.argsJson} />
                  </div>
                  <pre className="homie-scroll max-h-44 overflow-auto rounded-sm bg-wash px-2.5 py-2 font-mono text-2xs leading-relaxed text-secondary select-text">
                    {call.argsJson}
                  </pre>
                </div>
              ) : null}

              {call.outputText || call.outputSummary ? (
                <div className="space-y-1">
                  <div className="flex items-center justify-between px-0.5">
                    <span
                      className={cn(
                        'text-2xs',
                        call.status === 'error' ? 'text-err' : 'text-muted',
                      )}
                    >
                      {call.status === 'error' ? '错误输出' : '输出'}
                    </span>
                    <CopyLabelButton text={call.outputText ?? call.outputSummary ?? ''} />
                  </div>
                  <pre
                    className={cn(
                      'homie-scroll max-h-52 overflow-auto rounded-sm px-2.5 py-2 font-mono text-2xs leading-relaxed whitespace-pre-wrap break-words select-text',
                      call.status === 'error' ? 'bg-err-wash text-err' : 'bg-wash text-secondary',
                    )}
                  >
                    {call.outputText ?? call.outputSummary}
                  </pre>
                </div>
              ) : null}
            </div>
          </motion.div>
        ) : null}
      </AnimatePresence>
    </div>
  );
}

function renderProcessItem(item: BotProcessItem) {
  if (item.type === 'reasoning') {
    return <ProcessReasoningRow key={item.id} text={item.text} durationMs={item.durationMs} />;
  }
  return <ProcessToolRow key={item.call.callId} call={item.call} />;
}

export interface BotProcessBlockViewProps {
  block: BotProcessBlock;
  live?: boolean;
  defaultOpen?: boolean;
  onOpenChange?: (open: boolean) => void;
}

/**
 * Unified chronological process block for a specialist `Bot` turn segment:
 * - Pure single-reasoning blocks expand directly in 1 click (`思考了 2.1s`).
 * - Tool-bearing or mixed blocks expand in 2 levels (`工作了 14.3s · 3 项操作`) preserving exact
 *   chronological interleaving of reasoning segments and tool invocations inside.
 * - Live running blocks stay collapsed as a calm single-line dynamic pill and converge in-place
 *   with zero layout shift when settled.
 */
export function BotProcessBlockView({
  block,
  live = false,
  defaultOpen = false,
  onOpenChange,
}: BotProcessBlockViewProps) {
  const [open, setOpen] = useState(defaultOpen);
  const [nowMs, setNowMs] = useState(() => Date.now());

  useEffect(() => {
    if (!live) return;
    setNowMs(Date.now());
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
    }, 1_000);
    return () => window.clearInterval(timer);
  }, [live]);

  const toggleOpen = () => {
    setOpen((prev) => {
      const next = !prev;
      onOpenChange?.(next);
      return next;
    });
  };

  const toolCalls = block.items.filter(
    (item): item is Extract<BotProcessItem, { type: 'tool_call' }> => item.type === 'tool_call',
  );
  const toolCount = toolCalls.length;
  const hasToolError = toolCalls.some((item) => item.call.status === 'error');
  const hasError = hasToolError || Boolean(block.lastError);

  const singleReasoning =
    !live && !block.lastError && block.items.length === 1 && block.items[0]?.type === 'reasoning'
      ? block.items[0]
      : null;

  const canExpand = block.items.length > 0;
  const durationText = formatBlockDuration(block.durationMs);

  let headerLabel: string;
  if (live) {
    const elapsedMs = block.startedAtMs ? Math.max(0, nowMs - block.startedAtMs) : 0;
    const elapsedText = elapsedMs >= 1_000 ? ` ${formatLiveElapsed(elapsedMs)}` : '';
    if (block.activeCapability) {
      headerLabel = `工作中${elapsedText} · ${shortToolName(block.activeCapability)}`;
    } else if (toolCount > 0) {
      headerLabel = `工作中${elapsedText} · ${toolCount} 项操作`;
    } else {
      headerLabel = `思考中${elapsedText}`;
    }
  } else if (singleReasoning) {
    headerLabel = durationText ? `思考了 ${durationText}` : '思考过程';
  } else if (durationText && toolCount > 0) {
    headerLabel = `工作了 ${durationText} · ${toolCount} 项操作`;
  } else if (durationText) {
    headerLabel = `工作了 ${durationText}`;
  } else if (toolCount > 0) {
    headerLabel = `${toolCount} 项操作`;
  } else {
    headerLabel = '执行过程';
  }

  return (
    <div className="w-full space-y-1.5">
      <button
        type="button"
        disabled={!canExpand}
        onClick={() => {
          if (canExpand) toggleOpen();
        }}
        className={cn(
          'inline-flex max-w-full items-center gap-1.5 rounded-sm py-0.5 text-left text-xs transition-colors outline-none',
          canExpand ? 'cursor-pointer hover:text-primary' : 'cursor-default',
          live ? 'text-secondary' : 'text-muted',
        )}
      >
        {live ? (
          <span className="h-1.5 w-1.5 shrink-0 animate-pulse rounded-pill bg-accent" />
        ) : null}

        <span className="truncate font-medium">{headerLabel}</span>

        {!live && hasError ? (
          <span className="shrink-0 text-2xs font-medium text-err">· 有异常</span>
        ) : null}

        {canExpand ? (
          open ? (
            <CaretDownIcon className="h-3 w-3 shrink-0 text-muted" />
          ) : (
            <CaretRightIcon className="h-3 w-3 shrink-0 text-muted" />
          )
        ) : null}
      </button>

      <AnimatePresence initial={false}>
        {open && canExpand ? (
          <motion.div
            key="process-body"
            initial={{ opacity: 0, height: 0 }}
            animate={{ opacity: 1, height: 'auto' }}
            exit={{ opacity: 0, height: 0 }}
            transition={SPRING_FLUID}
            className="overflow-hidden"
          >
            {singleReasoning ? (
              <p className="homie-scroll max-h-56 overflow-y-auto rounded-sm bg-wash px-3 py-2 text-xs leading-relaxed whitespace-pre-wrap text-secondary select-text">
                {singleReasoning.text}
              </p>
            ) : (
              <div className="ml-1 space-y-0.5 border-l border-hairline pl-2.5">
                {block.items.map(renderProcessItem)}
              </div>
            )}
          </motion.div>
        ) : null}
      </AnimatePresence>

      {block.lastError ? (
        <p className="rounded-sm bg-err-wash px-3 py-1.5 text-xs text-err">{block.lastError}</p>
      ) : null}
    </div>
  );
}
