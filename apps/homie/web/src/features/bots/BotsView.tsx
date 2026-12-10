import { AnimatePresence, motion } from 'motion/react';
import { type FormEvent, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import type { BotSummary } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { ArchiveIcon, ArrowUpIcon, BotsIcon, SendBotIcon, StopIcon } from '@/design/icons';
import { ITEM_VARIANTS, SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { EmptyState, IconButton, Input, ScrollArea, SurfaceRow } from '@/design/primitives';

function BotRow({ bot }: { bot: BotSummary }) {
  const talkBot = useHomieStore((s) => s.talkBot);
  const stopBot = useHomieStore((s) => s.stopBot);
  const closeBot = useHomieStore((s) => s.closeBot);

  const [talkOpen, setTalkOpen] = useState(false);
  const [draft, setDraft] = useState('');
  const [busy, setBusy] = useState(false);

  const running = bot.status === 'running';
  const failed = bot.status === 'failed';
  const dotClass = running ? 'bg-ok' : failed ? 'bg-err' : 'bg-muted';

  async function handleTalk(ev: FormEvent) {
    ev.preventDefault();
    const text = draft.trim();
    if (!text || busy) return;
    setBusy(true);
    try {
      await talkBot({ botId: bot.id, text, urgent: false });
      setDraft('');
      setTalkOpen(false);
      toast.success(`已投递至 ${bot.name}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusy(false);
    }
  }

  async function handleStop() {
    setBusy(true);
    try {
      await stopBot(bot.id);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusy(false);
    }
  }

  async function handleClose() {
    setBusy(true);
    try {
      await closeBot(bot.id);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <motion.div
      layout="position"
      variants={ITEM_VARIANTS}
      initial="initial"
      animate="animate"
      exit="exit"
      transition={SPRING_FLUID}
    >
      <SurfaceRow className="space-y-2.5">
        <div className="flex items-center justify-between gap-3">
          <div className="flex min-w-0 items-center gap-3">
            <span className="relative flex h-2 w-2 shrink-0">
              {running ? (
                <span className="homie-pulse-ring absolute inline-flex h-full w-full rounded-pill bg-ok" />
              ) : null}
              <span className={cn('relative inline-flex h-2 w-2 rounded-pill', dotClass)} />
            </span>
            <div className="min-w-0">
              <p className="truncate text-sm font-medium text-primary">{bot.name}</p>
              {bot.statusNote || bot.role ? (
                <p className="truncate text-xs text-muted">{bot.statusNote ?? bot.role}</p>
              ) : null}
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-0.5">
            <IconButton
              label="发消息"
              tooltipSide="top"
              active={talkOpen}
              disabled={busy}
              onClick={() => setTalkOpen((v) => !v)}
              className={cn(talkOpen && 'bg-accent-wash text-accent')}
            >
              <SendBotIcon className="h-3.5 w-3.5" />
            </IconButton>

            {running ? (
              <IconButton
                label="停止"
                tooltipSide="top"
                disabled={busy}
                onClick={() => void handleStop()}
                className="text-err hover:bg-err-wash hover:text-err"
              >
                <StopIcon className="h-3.5 w-3.5" />
              </IconButton>
            ) : null}

            <IconButton
              label="归档"
              tooltipSide="top"
              disabled={busy}
              onClick={() => void handleClose()}
            >
              <ArchiveIcon className="h-3.5 w-3.5" />
            </IconButton>
          </div>
        </div>

        <AnimatePresence initial={false}>
          {talkOpen ? (
            <motion.form
              initial={{ opacity: 0, height: 0 }}
              animate={{ opacity: 1, height: 'auto' }}
              exit={{ opacity: 0, height: 0 }}
              transition={SPRING_FLUID}
              onSubmit={handleTalk}
              className="flex items-center gap-1.5 overflow-hidden pt-0.5"
            >
              <Input
                autoFocus
                value={draft}
                onChange={(ev) => setDraft(ev.target.value)}
                placeholder={`给 ${bot.name} 留句话…`}
                disabled={busy}
                className="h-8 rounded-pill bg-floating text-xs"
              />
              <motion.button
                type="submit"
                disabled={busy || !draft.trim()}
                whileTap={{ scale: 0.9 }}
                transition={SPRING_SNAPPY}
                aria-label="发送"
                className="flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-pill bg-accent text-accent-fg disabled:opacity-40"
              >
                <ArrowUpIcon className="h-3.5 w-3.5" />
              </motion.button>
            </motion.form>
          ) : null}
        </AnimatePresence>
      </SurfaceRow>
    </motion.div>
  );
}

export function BotsView() {
  const bots = useHomieStore((s) => s.bots.bots);

  if (bots.length === 0) {
    return (
      <div className="flex h-full items-center justify-center px-6">
        <EmptyState icon={<BotsIcon className="h-7 w-7" />} label="暂无分身" />
      </div>
    );
  }

  return (
    <ScrollArea feathered className="h-full" viewportClassName="px-5 py-4 space-y-2.5">
      <AnimatePresence initial={false}>
        {bots.map((bot) => (
          <BotRow key={bot.id} bot={bot} />
        ))}
      </AnimatePresence>
    </ScrollArea>
  );
}
