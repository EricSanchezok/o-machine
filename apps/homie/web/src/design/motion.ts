import type { Transition } from 'motion/react';

/** Fast tactile spring for taps, switches, and shared layoutId puddles. */
export const SPRING_SNAPPY: Transition = {
  type: 'spring',
  stiffness: 520,
  damping: 34,
  mass: 0.7,
};

/** Fluid spring for views, popovers, inline drawers, and incoming items. */
export const SPRING_FLUID: Transition = {
  type: 'spring',
  stiffness: 360,
  damping: 30,
  mass: 0.9,
};

/** Tactile IM bubble spring: brisk launch with subtle organic settle. */
export const SPRING_BUBBLE: Transition = {
  type: 'spring',
  stiffness: 440,
  damping: 28,
  mass: 0.72,
};

/** Smooth ease for organic ambient aura opacity/scale transitions. */
export const EASE_AURA: Transition = {
  duration: 0.5,
  ease: [0.22, 1, 0.36, 1],
};

/** View enter/exit choreography (GPU transform + opacity only, crisp exit without overlap). */
export const VIEW_VARIANTS = {
  initial: { opacity: 0, y: 4 },
  animate: {
    opacity: 1,
    y: 0,
    transition: { duration: 0.14, ease: [0.22, 1, 0.36, 1] as const },
  },
  exit: { opacity: 0, transition: { duration: 0.075, ease: 'easeOut' as const } },
} as const;

/** Newly inserted message or signal item entrance (suppressed on initial mount via initial={false}). */
export const ITEM_VARIANTS = {
  initial: { opacity: 0, y: 8 },
  animate: { opacity: 1, y: 0 },
  exit: { opacity: 0, scale: 0.97 },
} as const;

/** Outgoing user bubble entrance (blooms up from bottom-right near composer). */
export const OUTGOING_BUBBLE_VARIANTS = {
  initial: { opacity: 0, y: 12, x: 8, scale: 0.94 },
  animate: { opacity: 1, y: 0, x: 0, scale: 1 },
} as const;

/** Incoming O-Machine bubble entrance (blooms up from bottom-left). */
export const INCOMING_BUBBLE_VARIANTS = {
  initial: { opacity: 0, y: 12, x: -8, scale: 0.94 },
  animate: { opacity: 1, y: 0, x: 0, scale: 1 },
} as const;

/** Incoming typing-dots bubble enter/exit (tucks smoothly away as reply lands). */
export const TYPING_BUBBLE_VARIANTS = {
  initial: { opacity: 0, y: 8, scale: 0.86 },
  animate: { opacity: 1, y: 0, scale: 1 },
  exit: {
    opacity: 0,
    y: -4,
    scale: 0.88,
    transition: { duration: 0.14, ease: 'easeOut' as const },
  },
} as const;
