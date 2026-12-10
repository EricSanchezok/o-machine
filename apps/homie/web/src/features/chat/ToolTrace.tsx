import { AnimatePresence, motion } from 'motion/react';
import { useState } from 'react';
import { toast } from 'sonner';
import type { ChatToolCall } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { CaretDownIcon, CaretRightIcon, CheckIcon, CloseIcon, CopyIcon } from '@/design/icons';
import { SPRING_FLUID } from '@/design/motion';

function formatDuration(ms: number | null): string | null {
  if (ms === null || ms < 0) return null;
  if (ms < 1000) return `${ms}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

function summarizeStepNames(steps: readonly ChatToolCall[]): string {
  const unique: string[] = [];
  for (const step of steps) {
    if (!unique.includes(step.name)) {
      unique.push(step.name);
    }
  }
  const head = unique.slice(0, 3).join(', ');
  return unique.length > 3 ? `${head} +${unique.length - 3}` : head;
}

function StepStatusGlyph({ status }: { status: ChatToolCall['status'] }) {
  if (status === 'running') {
    return (
      <span className="relative flex h-2 w-2 shrink-0">
        <span className="homie-pulse-ring absolute inline-flex h-full w-full rounded-pill bg-accent" />
        <span className="relative inline-flex h-2 w-2 rounded-pill bg-accent" />
      </span>
    );
  }
  if (status === 'error') {
    return <CloseIcon className="h-3 w-3 shrink-0 text-err" />;
  }
  return <CheckIcon className="h-3 w-3 shrink-0 text-ok" />;
}

function ToolStepItem({ step }: { step: ChatToolCall }) {
  const [expanded, setExpanded] = useState(false);
  const [copiedField, setCopiedField] = useState<'args' | 'output' | null>(null);

  const hasDetail = Boolean(
    (step.argsJson && step.argsJson !== '{}') || step.outputText || step.outputSummary,
  );
  const duration = formatDuration(step.durationMs);

  async function handleCopy(field: 'args' | 'output', text: string) {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedField(field);
      window.setTimeout(() => setCopiedField(null), 1400);
    } catch {
      toast.error('复制失败');
    }
  }

  return (
    <div className="space-y-1">
      <button
        type="button"
        disabled={!hasDetail}
        onClick={() => {
          if (hasDetail) setExpanded((v) => !v);
        }}
        className={cn(
          'flex w-full items-center gap-2 rounded-sm px-2 py-1 text-left transition-colors outline-none',
          hasDetail ? 'cursor-pointer hover:bg-wash' : 'cursor-default',
        )}
      >
        <StepStatusGlyph status={step.status} />
        <span className="shrink-0 font-mono text-xs font-medium text-primary">{step.name}</span>
        {step.argsSummary ? (
          <span className="min-w-0 flex-1 truncate text-2xs text-muted">{step.argsSummary}</span>
        ) : (
          <span className="flex-1" />
        )}
        <span className="flex shrink-0 items-center gap-1.5">
          {step.status === 'error' ? (
            <span className="text-2xs font-medium text-err">失败</span>
          ) : duration ? (
            <span className="font-mono text-2xs text-muted">{duration}</span>
          ) : null}
          {hasDetail ? (
            expanded ? (
              <CaretDownIcon className="h-3 w-3 text-muted" />
            ) : (
              <CaretRightIcon className="h-3 w-3 text-muted" />
            )
          ) : null}
        </span>
      </button>

      <AnimatePresence initial={false}>
        {expanded && hasDetail ? (
          <motion.div
            initial={{ opacity: 0, height: 0 }}
            animate={{ opacity: 1, height: 'auto' }}
            exit={{ opacity: 0, height: 0 }}
            transition={SPRING_FLUID}
            className="overflow-hidden pl-5"
          >
            <div className="space-y-2 py-1">
              {step.argsJson && step.argsJson !== '{}' ? (
                <div className="space-y-1">
                  <div className="flex items-center justify-between px-0.5">
                    <span className="text-2xs text-muted">参数</span>
                    <button
                      type="button"
                      onClick={() => void handleCopy('args', step.argsJson)}
                      className="inline-flex cursor-pointer items-center gap-1 text-2xs text-muted transition-colors outline-none hover:text-primary"
                    >
                      {copiedField === 'args' ? (
                        <CheckIcon className="h-3 w-3 text-ok" />
                      ) : (
                        <CopyIcon className="h-3 w-3" />
                      )}
                      <span>{copiedField === 'args' ? '已复制' : '复制'}</span>
                    </button>
                  </div>
                  <pre className="homie-scroll max-h-44 overflow-auto rounded-sm bg-wash px-2.5 py-2 font-mono text-2xs leading-relaxed text-secondary">
                    {step.argsJson}
                  </pre>
                </div>
              ) : null}

              {step.outputText ? (
                <div className="space-y-1">
                  <div className="flex items-center justify-between px-0.5">
                    <span
                      className={cn(
                        'text-2xs',
                        step.status === 'error' ? 'text-err' : 'text-muted',
                      )}
                    >
                      {step.status === 'error' ? '错误输出' : '输出'}
                    </span>
                    <button
                      type="button"
                      onClick={() => void handleCopy('output', step.outputText ?? '')}
                      className="inline-flex cursor-pointer items-center gap-1 text-2xs text-muted transition-colors outline-none hover:text-primary"
                    >
                      {copiedField === 'output' ? (
                        <CheckIcon className="h-3 w-3 text-ok" />
                      ) : (
                        <CopyIcon className="h-3 w-3" />
                      )}
                      <span>{copiedField === 'output' ? '已复制' : '复制'}</span>
                    </button>
                  </div>
                  <pre
                    className={cn(
                      'homie-scroll max-h-48 overflow-auto rounded-sm px-2.5 py-2 font-mono text-2xs leading-relaxed whitespace-pre-wrap break-words',
                      step.status === 'error' ? 'bg-err-wash text-err' : 'bg-wash text-secondary',
                    )}
                  >
                    {step.outputText}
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

export interface ToolTraceProps {
  steps: readonly ChatToolCall[];
  live?: boolean;
}

/**
 * Two-level progressive disclosure trace for non-`send` Foreground tool invocations:
 * - Level 0 (resting collapsed): subtle single-line summary above an assistant reply.
 * - Level 1 (expanded): ordered step list (`status + tool name + key arg preview + duration`).
 * - Level 2 (step click): full formatted JSON arguments and bounded output text.
 */
export function ToolTrace({ steps, live = false }: ToolTraceProps) {
  const [open, setOpen] = useState(false);

  if (steps.length === 0) return null;

  const runningStep = steps.find((s) => s.status === 'running');
  const hasError = steps.some((s) => s.status === 'error');
  const aggregateStatus: ChatToolCall['status'] = runningStep
    ? 'running'
    : hasError
      ? 'error'
      : 'ok';

  const summaryLabel = runningStep
    ? runningStep.argsSummary
      ? `${runningStep.name} · ${runningStep.argsSummary}`
      : runningStep.name
    : `${steps.length} 项操作 · ${summarizeStepNames(steps)}`;

  return (
    <div className="mb-1.5 space-y-1">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className={cn(
          'inline-flex max-w-full cursor-pointer items-center gap-1.5 rounded-sm py-0.5 text-xs transition-colors outline-none',
          live && runningStep ? 'font-medium text-accent' : 'text-muted hover:text-primary',
        )}
      >
        <StepStatusGlyph status={aggregateStatus} />
        <span className="truncate font-mono text-2xs">{summaryLabel}</span>
        {open ? (
          <CaretDownIcon className="h-3 w-3 shrink-0 text-muted" />
        ) : (
          <CaretRightIcon className="h-3 w-3 shrink-0 text-muted" />
        )}
      </button>

      <AnimatePresence initial={false}>
        {open ? (
          <motion.div
            initial={{ opacity: 0, height: 0 }}
            animate={{ opacity: 1, height: 'auto' }}
            exit={{ opacity: 0, height: 0 }}
            transition={SPRING_FLUID}
            className="overflow-hidden"
          >
            <div className="ml-1.5 space-y-0.5 border-l border-hairline pl-2.5 pt-0.5 pb-1">
              {steps.map((step) => (
                <ToolStepItem key={step.callId} step={step} />
              ))}
            </div>
          </motion.div>
        ) : null}
      </AnimatePresence>
    </div>
  );
}
