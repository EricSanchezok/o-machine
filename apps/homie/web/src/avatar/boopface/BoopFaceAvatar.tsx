import { AnimatePresence, motion, useSpring } from 'motion/react';
import { isBoopFaceAntennaHit, useBoopFaceBridge } from '@/avatar/boopface/useBoopFaceBridge';
import { useBoopFaceGaze } from '@/avatar/boopface/useBoopFaceGaze';
import { useBoopFaceStateMachine } from '@/avatar/boopface/useBoopFaceStateMachine';
import type { AvatarViewProps } from '@/avatar/types';
import { cn } from '@/design/cn';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';

export { isBoopFaceAntennaHit };

const LIFT_TILT_SPRING = { stiffness: 320, damping: 22, mass: 0.65 };

/**
 * Single-track 3D expressive companion powered by `boopface@0.9.2` (`view="3d"`).
 *
 * Thin presentation shell composing three focused controllers:
 * - `useBoopFaceBridge`: `<boop-face>` DOM lifecycle, 188-skin/roundness sync & chorded pointer bridge
 * - `useBoopFaceGaze`: 0-rerender imperative global/local gaze & 380ms keep-alive heartbeat
 * - `useBoopFaceStateMachine`: semantic phase/mood/cue translation & gesture-safe animation guardrails
 *
 * Also renders unmistakable physical affordances during drag: immediate lift (`y: -7, scale: 1.06`),
 * 60fps velocity-driven pendulum tilt (`useSpring`), floating ground shadow, and pre-release
 * magnetic screen-edge glow ribbons.
 */
export function BoopFaceAvatar({
  intent,
  panelSkin,
  avatarSkin,
  avatarRoundness,
  fileDropHover,
  pressActive,
  lifting,
  nearEdge,
  tiltDeg,
  tapNonce,
  dizzyNonce,
  onInteract,
}: AvatarViewProps) {
  const bridge = useBoopFaceBridge({
    panelSkin,
    avatarSkin,
    avatarRoundness,
    pressActive,
    lifting,
    onInteract,
  });

  const remoteGazeActiveRef = useBoopFaceGaze({
    bridge,
    dock: intent.dock,
    dnd: intent.dnd,
    sleepy: intent.phase === 'sleepy',
    pressActive,
  });

  useBoopFaceStateMachine({
    bridge,
    intent,
    fileDropHover,
    pressActive,
    tapNonce,
    dizzyNonce,
    remoteGazeActiveRef,
  });

  const springTilt = useSpring(tiltDeg, LIFT_TILT_SPRING);

  // Edge-dock half-peek transform (suppressed while actively lifted/dragged)
  const dockTucked = !lifting && intent.dock.side !== 'none' && !intent.dock.peeking;
  const dockX = !dockTucked ? 0 : intent.dock.side === 'left' ? -76 : 76;
  const dockRotate = !dockTucked ? 0 : intent.dock.side === 'left' ? 14 : -14;
  const magnetLean = !lifting
    ? dockRotate
    : nearEdge === 'left'
      ? -8
      : nearEdge === 'right'
        ? 8
        : 0;

  // Orbiting Bot micro-orbs (1..3 calm companion orbs)
  const activeBots = !dockTucked ? intent.activeBots.slice(0, 3) : [];
  const showUnread = intent.unreadCount > 0 && !intent.dnd;
  const showWarn = intent.connection === 'reconnecting' || intent.connection === 'offline';
  const accentColor = panelSkin === 'glass' ? '#5258E8' : '#C96C3A';

  return (
    <div className="relative flex h-[180px] w-full shrink-0 items-center justify-center overflow-visible select-none">
      {/* Pre-release magnetic screen-edge preview ribbon (`<= 32pt` from left or right edge) */}
      <AnimatePresence>
        {lifting && nearEdge !== 'none' ? (
          <motion.div
            key={nearEdge}
            aria-hidden="true"
            initial={{ opacity: 0, scaleY: 0.5 }}
            animate={{ opacity: 0.85, scaleY: 1 }}
            exit={{ opacity: 0, scaleY: 0.5 }}
            transition={SPRING_SNAPPY}
            className={cn(
              'pointer-events-none absolute top-6 bottom-6 z-20 w-1.5 rounded-pill bg-accent shadow-glow blur-[1px]',
              nearEdge === 'left' ? 'left-1' : 'right-1',
            )}
          />
        ) : null}
      </AnimatePresence>

      {/* Soft translucent floating shadow directly beneath Homie when picked up */}
      <motion.div
        aria-hidden="true"
        animate={{
          opacity: lifting ? 0.55 : 0,
          scale: lifting ? 1 : 0.65,
        }}
        transition={SPRING_SNAPPY}
        className="pointer-events-none absolute bottom-1.5 h-3.5 w-24 rounded-pill bg-scrim blur-md"
      />

      <motion.div
        animate={{
          x: dockX,
          y: lifting ? -7 : 0,
          rotate: magnetLean,
          scale: lifting ? 1.06 : fileDropHover ? 1.06 : 1,
        }}
        transition={lifting ? SPRING_SNAPPY : SPRING_FLUID}
        className="relative flex items-center justify-center"
      >
        <motion.div
          style={{ rotate: lifting ? springTilt : 0 }}
          className="relative flex items-center justify-center"
        >
          {/* Subtle warm catch halo while hovering files for Drop-to-Ask */}
          {fileDropHover ? (
            <div
              aria-hidden="true"
              className="pointer-events-none absolute h-40 w-40 rounded-full opacity-35 blur-2xl"
              style={{ background: accentColor }}
            />
          ) : null}

          {/* Orbiting Specialist Bot companion micro-orbs */}
          {activeBots.map((bot, idx) => {
            const angleDeg = idx * (360 / activeBots.length);
            const color = bot.status === 'failed' ? '#D9534F' : accentColor;
            return (
              <motion.div
                key={bot.id}
                aria-hidden="true"
                animate={{ rotate: [angleDeg, angleDeg + 360] }}
                transition={{
                  duration: 6.4 + idx * 1.4,
                  repeat: Number.POSITIVE_INFINITY,
                  ease: 'linear',
                }}
                className="pointer-events-none absolute h-[176px] w-[176px]"
              >
                <span
                  className="block rounded-full shadow-sm"
                  style={{
                    width: idx === 0 ? 8 : 6,
                    height: idx === 0 ? 8 : 6,
                    background: color,
                    opacity: idx === 0 ? 0.85 : 0.58,
                    marginLeft: '50%',
                  }}
                />
              </motion.div>
            );
          })}

          {/* Native 3D BoopFace Web Component mount */}
          <div
            ref={bridge.hostRef}
            className="relative z-10 flex items-center justify-center"
            style={{
              opacity: intent.connection === 'offline' ? 0.84 : 1,
            }}
          />

          {/* Ultra-discreet status dot ONLY for unread or offline/reconnecting alerts */}
          {showUnread || showWarn ? (
            <span
              aria-hidden="true"
              className="pointer-events-none absolute top-5 right-3 z-20 h-2 w-2 rounded-full ring-2 ring-white/80"
              style={{
                background: showUnread ? accentColor : '#C77D17',
              }}
            />
          ) : null}
        </motion.div>
      </motion.div>
    </div>
  );
}
