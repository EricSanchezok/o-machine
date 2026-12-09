import { AnimatePresence, motion } from 'motion/react';
import { useEffect } from 'react';
import { AvatarView } from '@/avatar';
import { homieBridge } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';

export function PetSurface() {
  const avatar = useHomieStore((s) => s.avatar);
  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);
  const interactAvatar = useHomieStore((s) => s.interactAvatar);

  useEffect(() => {
    void hydrate();
    let cleanup: (() => void) | undefined;
    void subscribe().then((unlisten) => {
      cleanup = unlisten;
    });
    return () => cleanup?.();
  }, [hydrate, subscribe]);

  const statusColor =
    avatar.connection === 'connected'
      ? 'bg-ok'
      : avatar.connection === 'reconnecting'
        ? 'bg-warn'
        : 'bg-muted';

  return (
    <div className="flex h-full w-full flex-col items-center justify-end gap-2 bg-transparent p-3 select-none">
      {/* Top non-activating bubble slot */}
      <div className="flex min-h-10 items-end justify-center">
        <AnimatePresence>
          {avatar.bubble ? (
            <motion.button
              key={avatar.bubble.id}
              type="button"
              initial={{ opacity: 0, y: 6, scale: 0.94 }}
              animate={{ opacity: 1, y: 0, scale: 1 }}
              exit={{ opacity: 0, y: 4, scale: 0.96 }}
              transition={{ type: 'spring', stiffness: 380, damping: 26 }}
              onClick={() => void homieBridge.openPanel()}
              className="max-w-48 cursor-pointer rounded-lg border border-border-subtle bg-elevated px-2.5 py-1.5 text-left text-xs text-primary shadow-panel"
            >
              {avatar.bubble.text}
            </motion.button>
          ) : null}
        </AnimatePresence>
      </div>

      {/* Isolated character sandbox */}
      <AvatarView intent={avatar} onInteract={(interaction) => void interactAvatar(interaction)} />

      {/* Micro connection & unread dot */}
      <div className="flex items-center gap-1.5 rounded-full border border-border-subtle bg-elevated px-2 py-0.5 text-xs text-muted shadow-sm">
        <span className={`h-1.5 w-1.5 rounded-full ${statusColor}`} />
        <span>{avatar.dnd ? 'dnd' : avatar.connection}</span>
      </div>
    </div>
  );
}
