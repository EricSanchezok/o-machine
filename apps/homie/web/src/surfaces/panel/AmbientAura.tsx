import { motion } from 'motion/react';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { EASE_AURA } from '@/design/motion';

/**
 * Top-edge organic Ambient Aura reacting softly to Homie's live companion state.
 * Drives GPU-only opacity/scale transitions with zero structural borders.
 */
export function AmbientAura() {
  const phase = useHomieStore((s) => s.avatar.phase);
  const dnd = useHomieStore((s) => s.avatar.dnd);
  const connection = useHomieStore((s) => s.machine.connection);
  const streaming = useHomieStore((s) => s.chat.stream.active && !s.chat.stream.silent);

  const active = streaming || phase === 'thinking' || phase === 'speaking';
  const targetOpacity = dnd ? 0.18 : active ? 1 : connection === 'connected' ? 0.72 : 0.42;
  const toneClass =
    connection === 'reconnecting' || connection === 'offline' ? 'bg-warn-wash' : 'bg-accent-glow';

  return (
    <motion.div
      aria-hidden="true"
      initial={false}
      animate={{ opacity: targetOpacity }}
      transition={EASE_AURA}
      className={cn(
        'homie-aura-drift pointer-events-none absolute -top-24 left-1/2 z-0 h-44 w-88 rounded-pill blur-3xl',
        toneClass,
      )}
    />
  );
}
