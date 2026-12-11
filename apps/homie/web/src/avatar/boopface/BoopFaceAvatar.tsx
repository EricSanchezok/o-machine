import { AnimatePresence, motion, useSpring } from 'motion/react';
import { isBoopFaceAntennaHit, useBoopFaceBridge } from '@/avatar/boopface/useBoopFaceBridge';
import { useBoopFaceGaze } from '@/avatar/boopface/useBoopFaceGaze';
import { useBoopFaceStateMachine } from '@/avatar/boopface/useBoopFaceStateMachine';
import type { AvatarViewProps } from '@/avatar/types';
import { cn } from '@/design/cn';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';

export { isBoopFaceAntennaHit };

const LIFT_TILT_SPRING = { stiffness: 320, damping: 22, mass: 0.65 };
const AVATAR_WIDTH_PADDING_PX = 32;
const AVATAR_SLOT_PADDING_PX = 28;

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
  avatarSize,
  stageWidthPx,
  avatarCenterXPt,
  unreadBadgeCount,
  bodyRef,
  fileDropHover,
  pressActive,
  lifting,
  nearEdge,
  tiltDeg,
  tapNonce,
  dizzyNonce,
  onOpenUnreadBadge,
  onContextMenu,
  onInteract,
}: AvatarViewProps) {
  const clampedSize = Math.max(72, Math.min(160, Math.round(avatarSize)));

  const bridge = useBoopFaceBridge({
    panelSkin,
    avatarSkin,
    avatarRoundness,
    avatarSize: clampedSize,
    dnd: intent.dnd,
    pressActive,
    lifting,
    onInteract,
  });

  const remoteGazeActiveRef = useBoopFaceGaze({
    bridge,
    avatarSize: clampedSize,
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

  // Edge-dock half-peek transform strictly proportional to tight avatar width (`clampedSize + 32`)
  // so ~44% peeks out flush with the monitor edge at every size, completely decoupled from expanded widths.
  const tightWidthPx = clampedSize + AVATAR_WIDTH_PADDING_PX;
  const dockTucked = !lifting && intent.dock.side !== 'none' && !intent.dock.peeking;
  const dockOffsetPx = Math.round(tightWidthPx / 2 - clampedSize * 0.22);
  const dockX = !dockTucked ? 0 : intent.dock.side === 'left' ? -dockOffsetPx : dockOffsetPx;
  const dockRotate = !dockTucked ? 0 : intent.dock.side === 'left' ? 14 : -14;
  const magnetLean = !lifting
    ? dockRotate
    : nearEdge === 'left'
      ? -8
      : nearEdge === 'right'
        ? 8
        : 0;

  // Orbiting Bot micro-orbs (1..3 calm companion orbs), shadow & drop halo scaled proportionally.
  const activeBots = !dockTucked ? intent.activeBots.slice(0, 3) : [];
  const showWarn = intent.connection === 'reconnecting' || intent.connection === 'offline';
  const showUnreadBadge = unreadBadgeCount > 0 && !lifting && !dockTucked;
  const accentColor = panelSkin === 'glass' ? '#5258E8' : '#C96C3A';
  const slotHeight = clampedSize + AVATAR_SLOT_PADDING_PX;
  const orbitSize = clampedSize + 18;
  const haloSize = clampedSize + 4;
  const shadowWidth = Math.round(clampedSize * 0.62);

  // Horizontal anchor lock: docked Left/Right align flush via flex justify (`0px` jump on every
  // OS resize frame even before React repaints); undocked near-edge clamping shifts synchronously.
  const undockedOffsetX =
    intent.dock.side === 'none' ? Math.round(avatarCenterXPt - stageWidthPx / 2) : 0;

  return (
    <div
      style={{ height: slotHeight }}
      className={cn(
        'relative flex w-full shrink-0 items-center overflow-visible select-none',
        intent.dock.side === 'left'
          ? 'justify-start'
          : intent.dock.side === 'right'
            ? 'justify-end'
            : 'justify-center',
      )}
    >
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
              'pointer-events-none absolute top-4 bottom-4 z-20 w-1.5 rounded-pill bg-accent shadow-glow blur-[1px]',
              nearEdge === 'left' ? 'left-1' : 'right-1',
            )}
          />
        ) : null}
      </AnimatePresence>

      {/* Fixed-width tight avatar anchor column (`tightWidthPx`) keeping Homie 0px locked */}
      <div
        style={{
          width: tightWidthPx,
          height: slotHeight,
          transform: undockedOffsetX !== 0 ? `translateX(${undockedOffsetX}px)` : undefined,
        }}
        className="relative flex shrink-0 items-center justify-center overflow-visible"
      >
        {/* Soft translucent floating shadow directly beneath Homie when picked up */}
        <motion.div
          aria-hidden="true"
          style={{ width: shadowWidth }}
          animate={{
            opacity: lifting ? 0.55 : 0,
            scale: lifting ? 1 : 0.65,
          }}
          transition={SPRING_SNAPPY}
          className="pointer-events-none absolute bottom-1 h-3 rounded-pill bg-scrim blur-md"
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
                className="pointer-events-none absolute rounded-full opacity-35 blur-2xl"
                style={{ width: haloSize, height: haloSize, background: accentColor }}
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
                  style={{ width: orbitSize, height: orbitSize }}
                  className="pointer-events-none absolute"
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

            {/* Tight interactive BoopFace hit zone (owns tap, drag, and native context menu) */}
            <div
              ref={bodyRef}
              role="application"
              aria-label="Homie 桌宠"
              onContextMenu={onContextMenu}
              style={{ width: clampedSize + 8, height: clampedSize + 8 }}
              className="relative z-10 flex cursor-grab items-center justify-center active:cursor-grabbing"
            >
              {/* Native 3D BoopFace Web Component mount */}
              <div
                ref={bridge.hostRef}
                className="relative flex items-center justify-center"
                style={{
                  opacity: intent.connection === 'offline' ? 0.84 : 1,
                }}
              />
            </div>

            {/* Jewel-like micro unread badge after 15s idle fold (click re-expands full card stack) */}
            <AnimatePresence>
              {showUnreadBadge ? (
                <motion.button
                  key="pet-unread-badge"
                  type="button"
                  data-no-drag="true"
                  title={`展开 ${unreadBadgeCount} 条未读消息`}
                  aria-label={`展开 ${unreadBadgeCount} 条未读消息`}
                  initial={{ opacity: 0, scale: 0.4 }}
                  animate={{ opacity: 1, scale: 1 }}
                  exit={{ opacity: 0, scale: 0.4 }}
                  whileHover={{ scale: 1.12 }}
                  whileTap={{ scale: 0.9 }}
                  transition={SPRING_SNAPPY}
                  onClick={(ev) => {
                    ev.stopPropagation();
                    onOpenUnreadBadge?.();
                  }}
                  className="homie-tactile-accent absolute top-1 right-0 z-30 flex h-6 min-w-6 cursor-pointer items-center justify-center rounded-pill px-1.5 text-2xs font-semibold text-accent-fg tabular-nums outline-none"
                >
                  {unreadBadgeCount}
                </motion.button>
              ) : null}
            </AnimatePresence>

            {/* Discreet connection warning dot ONLY when reconnecting/offline and badge is absent */}
            {showWarn && !showUnreadBadge ? (
              <span
                aria-hidden="true"
                className="pointer-events-none absolute top-5 right-3 z-20 h-2 w-2 rounded-pill bg-warn shadow-float"
              />
            ) : null}
          </motion.div>
        </motion.div>
      </div>
    </div>
  );
}
