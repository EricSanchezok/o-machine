import 'boopface';
import type { BoopFace, BoopFaceActionStateDetail } from 'boopface';
import { motion } from 'motion/react';
import { useEffect, useRef } from 'react';
import { ensureBoopFaceSkinsLoaded, resolveBoopFaceSkin } from '@/avatar/boopface/skins';
import type { AvatarViewProps } from '@/avatar/types';
import { SPRING_FLUID } from '@/design/motion';

const BOOPFACE_SIZE_PX = 160;
const BORED_IDLE_MS = 35_000;

/**
 * Hit-tests whether a pointer coordinate lands on BoopFace's top antenna stem/tip so `PetSurface`
 * lets BoopFace handle its playful native `antenna-drag` gesture instead of moving the OS window.
 */
export function isBoopFaceAntennaHit(
  stageEl: HTMLElement | null,
  clientX: number,
  clientY: number,
): boolean {
  if (!stageEl) return false;
  const boop = stageEl.querySelector('boop-face');
  if (!boop) return false;
  const rect = boop.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) return false;
  const nx = (clientX - rect.left) / rect.width;
  const ny = (clientY - rect.top) / rect.height;
  return nx >= 0.42 && nx <= 0.58 && ny >= 0.0 && ny <= 0.15;
}

/**
 * Single-track 3D expressive companion powered by `boopface@0.9.2` (`view="3d"`).
 *
 * Consumes ONLY Homie's engine-agnostic `AvatarIntent` contract plus user material preferences,
 * translating every O-Machine cognitive phase, one-shot `AvatarCue`, global OS cursor vector,
 * fast-shake dizzy impulse, and edge-dock half-peek state into live 3D motion.
 */
export function BoopFaceAvatar({
  intent,
  uiSkin,
  avatarSkin,
  avatarRoundness,
  fileDropHover,
  pressActive,
  tapNonce,
  dizzyNonce,
  releaseNonce,
  onInteract,
}: AvatarViewProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const avatarRef = useRef<BoopFace | null>(null);
  const localHoverRef = useRef(false);
  const lastCueIdRef = useRef<number>(intent.cue?.id ?? 0);
  const lastPetEmitRef = useRef<number>(0);
  const lastTapNonceRef = useRef<number>(tapNonce);
  const lastDizzyNonceRef = useRef<number>(dizzyNonce);
  const lastReleaseNonceRef = useRef<number>(releaseNonce);
  const boopChordRef = useRef<{
    leftDown: boolean;
    pointerId: number;
    lastX: number;
    lastY: number;
  }>({
    leftDown: false,
    pointerId: 1,
    lastX: 0,
    lastY: 0,
  });
  const activeModeRef = useRef<'waiting' | 'typing' | 'sleep' | 'voice' | 'other'>('other');
  const onInteractRef = useRef(onInteract);
  onInteractRef.current = onInteract;

  // Mount native <boop-face> Web Component once so its internal 60fps loop never resets on re-render.
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;

    const el = document.createElement('boop-face') as BoopFace;
    el.setAttribute('size', String(BOOPFACE_SIZE_PX));
    el.setAttribute('view', '3d');
    el.setAttribute('auto-sleep', '0');
    el.setAttribute('aria-label', 'Homie Companion');
    el.style.display = 'block';

    host.replaceChildren(el);
    avatarRef.current = el;

    el.setView('3d');
    el.setPointerFollow(true);
    el.setIdleGaze(true);
    el.setPetting(true);
    el.setPressSqueeze(true);
    el.setAntennaDrag(true);

    const motionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
    const applyMotionPref = () => {
      el.setAttribute('motion', motionQuery.matches ? 'reduce' : 'full');
    };
    applyMotionPref();
    motionQuery.addEventListener('change', applyMotionPref);

    const onActionState = (ev: CustomEvent<BoopFaceActionStateDetail>) => {
      if (
        ev.detail.action === 'reaction' &&
        ev.detail.phase === 'start' &&
        ev.detail.source === 'interaction'
      ) {
        const now = performance.now();
        if (now - lastPetEmitRef.current > 1800) {
          lastPetEmitRef.current = now;
          onInteractRef.current({ kind: 'pet' });
        }
      }
    };
    const onDblClick = () => {
      void el.play('love');
      onInteractRef.current({ kind: 'poke' });
    };

    // Bridge W3C chorded-button `pointermove` transitions (`buttons: 16 <-> 17` when a secondary
    // macOS mouse/HID button bit is held) into crisp `pointerdown`/`pointerup` events for
    // `<boop-face>` so `press-squeeze`, `antenna-drag`, and release spring-back never get latched.
    const chord = boopChordRef.current;
    const onWindowPointerDown = (ev: PointerEvent) => {
      if (!ev.isTrusted || ev.button !== 0) return;
      chord.leftDown = true;
      chord.pointerId = ev.pointerId;
      chord.lastX = ev.clientX;
      chord.lastY = ev.clientY;
    };
    const onWindowPointerMove = (ev: PointerEvent) => {
      if (!ev.isTrusted) return;
      chord.lastX = ev.clientX;
      chord.lastY = ev.clientY;
      const leftNow = (ev.buttons & 1) !== 0;
      if (!chord.leftDown && leftNow) {
        const rect = el.getBoundingClientRect();
        const inside =
          ev.clientX >= rect.left &&
          ev.clientX <= rect.right &&
          ev.clientY >= rect.top &&
          ev.clientY <= rect.bottom;
        if (!inside) return;
        chord.leftDown = true;
        chord.pointerId = ev.pointerId;
        el.dispatchEvent(
          new PointerEvent('pointerdown', {
            pointerId: ev.pointerId,
            pointerType: ev.pointerType || 'mouse',
            isPrimary: true,
            button: 0,
            buttons: 1,
            clientX: ev.clientX,
            clientY: ev.clientY,
            bubbles: false,
          }),
        );
      } else if (chord.leftDown && !leftNow) {
        chord.leftDown = false;
        try {
          if (el.hasPointerCapture(chord.pointerId)) {
            el.releasePointerCapture(chord.pointerId);
          }
        } catch {
          // Ignore if capture was already released.
        }
        el.dispatchEvent(
          new PointerEvent('pointerup', {
            pointerId: chord.pointerId,
            pointerType: ev.pointerType || 'mouse',
            isPrimary: true,
            button: 0,
            buttons: 0,
            clientX: ev.clientX,
            clientY: ev.clientY,
            bubbles: true,
          }),
        );
      }
    };
    const onWindowPointerEnd = (ev: PointerEvent) => {
      if (!ev.isTrusted) return;
      if ((ev.buttons & 1) === 0) {
        chord.leftDown = false;
      }
    };

    el.addEventListener('action-state', onActionState);
    el.addEventListener('dblclick', onDblClick);
    window.addEventListener('pointerdown', onWindowPointerDown, true);
    window.addEventListener('pointermove', onWindowPointerMove, true);
    window.addEventListener('pointerup', onWindowPointerEnd, true);
    window.addEventListener('pointercancel', onWindowPointerEnd, true);

    return () => {
      el.removeEventListener('action-state', onActionState);
      el.removeEventListener('dblclick', onDblClick);
      window.removeEventListener('pointerdown', onWindowPointerDown, true);
      window.removeEventListener('pointermove', onWindowPointerMove, true);
      window.removeEventListener('pointerup', onWindowPointerEnd, true);
      window.removeEventListener('pointercancel', onWindowPointerEnd, true);
      motionQuery.removeEventListener('change', applyMotionPref);
      host.replaceChildren();
      avatarRef.current = null;
    };
  }, []);

  // Sync BoopFace skin (188 pointer-lit skins) and head roundness live.
  useEffect(() => {
    let cancelled = false;
    const targetSkin = resolveBoopFaceSkin(avatarSkin, uiSkin);
    void ensureBoopFaceSkinsLoaded().then(() => {
      if (cancelled) return;
      const el = avatarRef.current;
      if (!el) return;
      try {
        el.setSkin(targetSkin);
      } catch {
        el.setSkin('1010');
      }
    });
    return () => {
      cancelled = true;
    };
  }, [avatarSkin, uiSkin]);

  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;
    const clamped = Math.max(0, Math.min(100, Math.round(avatarRoundness)));
    el.setHeadRoundness(clamped);
    // `setHeadRoundness` does not wake paused sleep frames, whereas `setView('3d')` calls
    // `_resumeFrames()` so live roundness edits repaint immediately even while in DND sleep.
    el.setView('3d');
  }, [avatarRoundness]);

  // Drive continuous semantic phases (`sleepy`, `awaiting_approval`, `fileDropHover`, `typing`,
  // `listening`, `speaking`, `inspecting`, `thinking`, `proactive`, `idle`) and moods.
  // Only tears down `waiting` or `input` when actually leaving those modes so BoopFace's internal
  // `_transitionToken` never stomps `sleep()`, `wake()`, or one-shot cues.
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;

    const prevMode = activeModeRef.current;
    const leavePreviousMode = (nextMode: typeof prevMode) => {
      if (prevMode === 'waiting' && nextMode !== 'waiting') {
        el.stopWaiting();
      }
      if (prevMode === 'typing' && nextMode !== 'typing') {
        void el.input(false);
      }
      activeModeRef.current = nextMode;
    };

    const isSleepy = intent.phase === 'sleepy' || intent.dnd;
    if (isSleepy) {
      leavePreviousMode('sleep');
      void el.sleep();
      return;
    }

    if (fileDropHover) {
      leavePreviousMode('other');
      void el.play('observe');
      return;
    }

    switch (intent.phase) {
      case 'awaiting_approval':
        leavePreviousMode('other');
        void el.play('wary');
        return;
      case 'speaking':
        leavePreviousMode('voice');
        void el.startSpeaking();
        return;
      case 'listening':
        leavePreviousMode('voice');
        void el.startListening();
        return;
      case 'inspecting':
        leavePreviousMode('other');
        void el.play('inspect');
        return;
      case 'thinking':
        leavePreviousMode('waiting');
        void el.startWaiting({ variant: 'bloom' });
        return;
      case 'typing':
        leavePreviousMode('typing');
        void el.input(true);
        return;
      case 'proactive':
        leavePreviousMode('other');
        void el.play('bounce');
        return;
      case 'idle': {
        const wakingFromSleep = prevMode === 'sleep';
        leavePreviousMode('other');
        if (wakingFromSleep) {
          void el.wake();
        } else if (intent.mood === 'happy') {
          void el.play('love');
        } else if (intent.mood === 'concerned') {
          void el.play('failure');
        } else {
          el.reset();
        }
        return;
      }
    }
  }, [fileDropHover, intent.dnd, intent.mood, intent.phase]);

  // Stream live voice amplitude into BoopFace without restarting `startSpeaking`/`startListening`.
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;
    if ((intent.phase === 'speaking' || intent.phase === 'listening') && intent.audioLevel > 0.01) {
      el.setVoiceLevel(intent.audioLevel);
    }
  }, [intent.audioLevel, intent.phase]);

  // Quiet idle "bored" micro-glance after 35s of stillness (non-distracting ambient life).
  useEffect(() => {
    if (intent.phase !== 'idle' || intent.dnd || intent.mood !== 'neutral' || fileDropHover) {
      return;
    }
    const timer = window.setTimeout(() => {
      const el = avatarRef.current;
      if (el) void el.play('bored');
    }, BORED_IDLE_MS);
    return () => window.clearTimeout(timer);
  }, [fileDropHover, intent.dnd, intent.mood, intent.phase]);

  // Monotonic one-shot AvatarCue dispatcher (`celebrate`, `noted`, `nudge`, `reconnected`,
  // `wake`, `cancelled`, `error`).
  useEffect(() => {
    const cue = intent.cue;
    if (!cue || cue.id <= lastCueIdRef.current) return;
    lastCueIdRef.current = cue.id;

    const el = avatarRef.current;
    if (!el) return;

    switch (cue.kind) {
      case 'celebrate':
        void el.play('success');
        break;
      case 'noted':
        void el.play('affirm');
        break;
      case 'nudge':
        void el.play('surprise');
        break;
      case 'reconnected':
        void el.play('wink');
        break;
      case 'wake':
        void el.wake();
        break;
      case 'cancelled':
        void el.play('affirm');
        break;
      case 'error':
        void el.play('failure');
        break;
    }
  }, [intent.cue]);

  // Instant lively tap bounce when clicking Homie in idle state.
  useEffect(() => {
    if (tapNonce === lastTapNonceRef.current) return;
    lastTapNonceRef.current = tapNonce;
    if (intent.phase !== 'idle' || intent.dnd) return;
    const el = avatarRef.current;
    if (el) void el.play('bounce');
  }, [intent.dnd, intent.phase, tapNonce]);

  // Fast-shake dizzy Easter egg triggered by high-speed drag oscillations in `PetSurface`.
  useEffect(() => {
    if (dizzyNonce === lastDizzyNonceRef.current) return;
    lastDizzyNonceRef.current = dizzyNonce;
    const el = avatarRef.current;
    if (el) void el.play('dizzy');
  }, [dizzyNonce]);

  // When Rust hardware button polling confirms left-button release (`pressActive` -> false),
  // immediately unlatch `<boop-face>` if WebKit suppressed `pointerup` due to a chorded button bit.
  useEffect(() => {
    if (pressActive) return;
    const chord = boopChordRef.current;
    const el = avatarRef.current;
    if (!chord.leftDown || !el) return;
    chord.leftDown = false;
    try {
      if (el.hasPointerCapture(chord.pointerId)) {
        el.releasePointerCapture(chord.pointerId);
      }
    } catch {
      // Ignore if capture was already released.
    }
    el.dispatchEvent(
      new PointerEvent('pointerup', {
        pointerId: chord.pointerId,
        pointerType: 'mouse',
        isPrimary: true,
        button: 0,
        buttons: 0,
        clientX: chord.lastX,
        clientY: chord.lastY,
        bubbles: true,
      }),
    );
  }, [pressActive]);

  // After a native OS window drag or long hold finishes, wait for BoopFace's ~450ms mochi
  // spring-back ripple to complete, then guarantee any lingering internal gesture lock clears
  // if WebKit dropped `pointerup` (only while idle so active cognitive phases are never disturbed).
  useEffect(() => {
    if (releaseNonce === lastReleaseNonceRef.current) return;
    lastReleaseNonceRef.current = releaseNonce;
    if (intent.phase !== 'idle' || intent.dnd || pressActive) return;
    const el = avatarRef.current;
    if (!el) return;
    const timer = window.setTimeout(() => {
      if (avatarRef.current === el) {
        el.reset();
      }
    }, 520);
    return () => window.clearTimeout(timer);
  }, [intent.dnd, intent.phase, pressActive, releaseNonce]);

  // Global OS cursor gaze bridge (`gaze.rs` -> BoopFace 3D head & pointer-lit skin reflections).
  useEffect(() => {
    if (pressActive || localHoverRef.current || intent.dnd || intent.phase === 'sleepy') return;
    const el = avatarRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;

    // When tucked on an edge, glance curiously outward into the desktop.
    const dockTucked = intent.dock.side !== 'none' && !intent.dock.peeking;
    const dx = dockTucked ? (intent.dock.side === 'left' ? 0.65 : -0.65) : intent.gaze.dx;
    const dy = dockTucked ? -0.1 : intent.gaze.dy;

    const clientX = rect.left + rect.width * 0.5 + dx * 260;
    const clientY = rect.top + rect.height * 0.5 + dy * 220;
    window.dispatchEvent(new PointerEvent('pointermove', { clientX, clientY }));
  }, [
    intent.dnd,
    intent.dock.peeking,
    intent.dock.side,
    intent.gaze.dx,
    intent.gaze.dy,
    intent.phase,
    pressActive,
  ]);

  // Edge-dock half-peek transform
  const dockTucked = intent.dock.side !== 'none' && !intent.dock.peeking;
  const dockX = !dockTucked ? 0 : intent.dock.side === 'left' ? -76 : 76;
  const dockRotate = !dockTucked ? 0 : intent.dock.side === 'left' ? 14 : -14;

  // Orbiting Bot micro-orbs (1..3 calm companion orbs)
  const activeBots = !dockTucked ? intent.activeBots.slice(0, 3) : [];
  const showUnread = intent.unreadCount > 0 && !intent.dnd;
  const showWarn = intent.connection === 'reconnecting' || intent.connection === 'offline';
  const accentColor = uiSkin === 'glass' ? '#5258E8' : '#C96C3A';

  return (
    <div
      onPointerEnter={() => {
        localHoverRef.current = true;
      }}
      onPointerLeave={() => {
        localHoverRef.current = false;
      }}
      className="relative flex h-[198px] w-[240px] items-center justify-center overflow-visible select-none"
    >
      <motion.div
        animate={{
          x: dockX,
          rotate: dockRotate,
          scale: fileDropHover ? 1.06 : 1,
        }}
        transition={SPRING_FLUID}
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
          ref={hostRef}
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
    </div>
  );
}
