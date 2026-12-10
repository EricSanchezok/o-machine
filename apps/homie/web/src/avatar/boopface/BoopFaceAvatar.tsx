import 'boopface';
import type { BoopFace, BoopFaceActionStateDetail } from 'boopface';
import { motion } from 'motion/react';
import { useEffect, useRef } from 'react';
import { ensureBoopFaceSkinsLoaded, resolveBoopFaceSkin } from '@/avatar/boopface/skins';
import type { AvatarViewProps } from '@/avatar/types';
import { SPRING_FLUID } from '@/design/motion';

const BOOPFACE_SIZE_PX = 160;
const BORED_IDLE_MS = 35_000;
const BORED_CHECK_INTERVAL_MS = 5_000;
// Optimal synthetic pointer radii for `size = 160px` (`near = 408px` in `boopface-core.js`):
// keeps `influence >= 0.64` across the entire desktop (even diagonals) while achieving ~97%
// of BoopFace's full eye reach (`48 × 34`) without triggering distance falloff toward center.
const GAZE_SYNTHETIC_RADIUS_X = 148;
const GAZE_SYNTHETIC_RADIUS_Y = 114;
// Refresh synthetic gaze well inside BoopFace's 900ms `pointerFresh` window so holding the cursor
// steadily or moving beyond `GAZE_RADIUS_PT` never snaps the eyes back to center.
const GAZE_KEEPALIVE_MS = 380;
const LOCAL_HOVER_IDLE_RELAX_MS = 6_000;
const CHORD_HIT_PADDING_PX = 18;

type ContinuousAvatarMode = 'idle' | 'waiting' | 'typing' | 'sleep' | 'voice' | 'continuous';

/**
 * Hit-tests whether a pointer coordinate lands on BoopFace's top antenna ball so `PetSurface`
 * lets BoopFace handle its playful native `antenna-drag` gesture instead of moving the OS window.
 *
 * Reads the live 3D camera-projected `.layer.antenna` (or SVG `#antennaDot`) bounding box first
 * so hit-testing stays accurate even while Homie's 3D head is turned or bobbing.
 */
export function isBoopFaceAntennaHit(
  stageEl: HTMLElement | null,
  clientX: number,
  clientY: number,
): boolean {
  if (!stageEl) return false;
  const boop = stageEl.querySelector('boop-face');
  if (!boop) return false;

  const view3d = boop.shadowRoot?.querySelector('.view-3d');
  const antennaLayer =
    view3d?.shadowRoot?.querySelector('.layer.antenna') ??
    view3d?.querySelector('.layer.antenna') ??
    boop.shadowRoot?.getElementById('antennaDot');
  if (antennaLayer) {
    const ar = antennaLayer.getBoundingClientRect();
    if (ar.width > 0 && ar.height > 0) {
      const cx = ar.left + ar.width * 0.5;
      const cy = ar.top + ar.height * 0.5;
      const hitRadius = Math.max(18, Math.max(ar.width, ar.height) * 0.65);
      if (Math.hypot(clientX - cx, clientY - cy) <= hitRadius) {
        return true;
      }
    }
  }

  const rect = boop.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) return false;
  const nx = (clientX - rect.left) / rect.width;
  const ny = (clientY - rect.top) / rect.height;
  return nx >= 0.36 && nx <= 0.64 && ny >= -0.06 && ny <= 0.18;
}

function dispatchSyntheticPointerMove(clientX: number, clientY: number): void {
  window.dispatchEvent(new PointerEvent('pointermove', { clientX, clientY }));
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
  onInteract,
}: AvatarViewProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const avatarRef = useRef<BoopFace | null>(null);
  const localHoverRef = useRef(false);
  const localPointerRef = useRef<{ x: number; y: number; movedAt: number }>({
    x: 0,
    y: 0,
    movedAt: 0,
  });
  const gestureActiveRef = useRef(false);
  const lastUserActivityAtRef = useRef<number>(performance.now());
  const lastCueIdRef = useRef<number>(intent.cue?.id ?? 0);
  const lastTapNonceRef = useRef<number>(tapNonce);
  const lastDizzyNonceRef = useRef<number>(dizzyNonce);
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
  const activeModeRef = useRef<ContinuousAvatarMode>('idle');
  const prevMoodRef = useRef(intent.mood);
  const gazeTargetRef = useRef<{ active: boolean; dx: number; dy: number }>({
    active: false,
    dx: 0,
    dy: 0,
  });
  const pressActiveRef = useRef(pressActive);
  pressActiveRef.current = pressActive;
  const idleBlockedRef = useRef(false);
  idleBlockedRef.current = intent.dnd || intent.phase === 'sleepy';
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
      const { action, phase } = ev.detail;
      if (action === 'antenna-drag' || action === 'squeeze') {
        gestureActiveRef.current = phase === 'start';
        lastUserActivityAtRef.current = performance.now();
      } else if (action === 'reaction' && phase === 'start') {
        lastUserActivityAtRef.current = performance.now();
      }
    };
    const onDblClick = () => {
      lastUserActivityAtRef.current = performance.now();
      onInteractRef.current({ kind: 'poke' });
    };

    // Bridge W3C chorded-button `pointermove` transitions (`buttons: 16 <-> 17` when a secondary
    // macOS mouse/HID button bit is held) into crisp `pointerdown`/`pointerup` events for
    // `<boop-face>`. Dispatches `pointerdown` onto the inner `.view-3d` layer with
    // `bubbles: true, composed: true` so BoopFace's 3D camera antenna hit-box updater runs before
    // bubbling to `<boop-face>`'s own `_startGesture` handler.
    const chord = boopChordRef.current;
    const onWindowPointerDown = (ev: PointerEvent) => {
      if (!ev.isTrusted || ev.button !== 0) return;
      lastUserActivityAtRef.current = performance.now();
      chord.leftDown = true;
      chord.pointerId = ev.pointerId;
      chord.lastX = ev.clientX;
      chord.lastY = ev.clientY;
    };
    const onWindowPointerMove = (ev: PointerEvent) => {
      if (!ev.isTrusted) return;
      const now = performance.now();
      lastUserActivityAtRef.current = now;
      localPointerRef.current = { x: ev.clientX, y: ev.clientY, movedAt: now };
      chord.lastX = ev.clientX;
      chord.lastY = ev.clientY;
      const leftNow = (ev.buttons & 1) !== 0;
      if (!chord.leftDown && leftNow) {
        const rect = el.getBoundingClientRect();
        const inside =
          ev.clientX >= rect.left - CHORD_HIT_PADDING_PX &&
          ev.clientX <= rect.right + CHORD_HIT_PADDING_PX &&
          ev.clientY >= rect.top - CHORD_HIT_PADDING_PX &&
          ev.clientY <= rect.bottom + CHORD_HIT_PADDING_PX;
        if (!inside) return;
        chord.leftDown = true;
        chord.pointerId = ev.pointerId;
        const dispatchTarget = el.shadowRoot?.querySelector('.view-3d') ?? el;
        dispatchTarget.dispatchEvent(
          new PointerEvent('pointerdown', {
            pointerId: ev.pointerId,
            pointerType: ev.pointerType || 'mouse',
            isPrimary: true,
            button: 0,
            buttons: 1,
            clientX: ev.clientX,
            clientY: ev.clientY,
            bubbles: true,
            composed: true,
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
            composed: true,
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
      gestureActiveRef.current = false;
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
  // Crucially, NEVER calls `el.reset()` on `idle -> idle` mood relaxation (e.g. after a 2.6s
  // happy boost expires): finite one-shot actions settle cleanly on their own, whereas calling
  // `el.reset()` cancels any active `antenna-drag` gesture and snaps gaze back to center.
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;

    const prevMode = activeModeRef.current;
    const prevMood = prevMoodRef.current;
    prevMoodRef.current = intent.mood;

    const leavePreviousMode = (nextMode: ContinuousAvatarMode) => {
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
      leavePreviousMode('continuous');
      void el.play('observe');
      return;
    }

    switch (intent.phase) {
      case 'awaiting_approval':
        leavePreviousMode('continuous');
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
        leavePreviousMode('continuous');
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
        leavePreviousMode('idle');
        void el.play('bounce');
        return;
      case 'idle': {
        const wakingFromSleep = prevMode === 'sleep';
        const leavingContinuous = prevMode === 'voice' || prevMode === 'continuous';
        leavePreviousMode('idle');
        if (wakingFromSleep) {
          void el.wake();
        } else if (intent.mood === 'happy' && prevMood !== 'happy') {
          if (!gestureActiveRef.current && !boopChordRef.current.leftDown) {
            void el.play('love');
          }
        } else if (intent.mood === 'concerned' && prevMood !== 'concerned') {
          if (!gestureActiveRef.current && !boopChordRef.current.leftDown) {
            void el.play('failure');
          }
        } else if (
          leavingContinuous &&
          !gestureActiveRef.current &&
          !boopChordRef.current.leftDown
        ) {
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

  // Quiet idle "bored" micro-glance ONLY after 35s of true stillness (zero pointer movement,
  // zero active gesture/drag, and idle neutral state) so it never interrupts mouse following or
  // antenna tugging.
  useEffect(() => {
    if (intent.phase !== 'idle' || intent.dnd || intent.mood !== 'neutral' || fileDropHover) {
      return;
    }
    const timer = window.setInterval(() => {
      const el = avatarRef.current;
      if (!el) return;
      if (
        pressActiveRef.current ||
        gestureActiveRef.current ||
        boopChordRef.current.leftDown ||
        gazeTargetRef.current.active
      ) {
        return;
      }
      const now = performance.now();
      if (now - lastUserActivityAtRef.current < BORED_IDLE_MS) return;
      lastUserActivityAtRef.current = now;
      void el.play('bored');
    }, BORED_CHECK_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [fileDropHover, intent.dnd, intent.mood, intent.phase]);

  // Monotonic one-shot AvatarCue dispatcher (`celebrate`, `noted`, `nudge`, `reconnected`,
  // `wake`, `cancelled`, `error`).
  useEffect(() => {
    const cue = intent.cue;
    if (!cue || cue.id <= lastCueIdRef.current) return;
    lastCueIdRef.current = cue.id;

    const el = avatarRef.current;
    if (!el) return;
    if (gestureActiveRef.current || boopChordRef.current.leftDown) return;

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
    if (gestureActiveRef.current || boopChordRef.current.leftDown) return;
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
        composed: true,
      }),
    );
  }, [pressActive]);

  // Global OS cursor gaze bridge (`gaze.rs` -> BoopFace 3D head & pointer-lit skin reflections).
  //
  // Three critical invariants prevent sudden mid-follow centering:
  // 1. Disables BoopFace's random `idleGaze` while tracking an active cursor, and re-enables it
  //    when the cursor relaxes (instead of dispatching a synthetic pointer at nose center `(0,0)`).
  // 2. Maps `(dx, dy)` onto a circular `148 × 114` ellipse inside BoopFace's `408px` `near` zone
  //    so `influence` stays strong (`>= 0.64`) even at screen corners.
  // 3. Keeps BoopFace's 900ms `pointerFresh` clock alive via a 380ms heartbeat while gaze is
  //    active, and stays completely quiet during drags or `antenna-drag` gestures.
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;

    const dockTucked = intent.dock.side !== 'none' && !intent.dock.peeking;
    const hasRemoteGaze =
      dockTucked || Math.hypot(intent.gaze.dx, intent.gaze.dy) > 0.02 || intent.gaze.isNear;

    if (intent.dnd || intent.phase === 'sleepy') {
      gazeTargetRef.current = { active: false, dx: 0, dy: 0 };
      return;
    }

    if (!hasRemoteGaze) {
      gazeTargetRef.current = { active: false, dx: 0, dy: 0 };
      if (!localHoverRef.current) {
        el.setIdleGaze(true);
      }
      return;
    }

    lastUserActivityAtRef.current = performance.now();

    // Auto-clear stale `localHoverRef` if macOS WKWebView dropped `pointerleave` on a fast exit
    // from an unfocused transparent window (`> 170pt` away is strictly outside the 240x198 stage).
    if (
      localHoverRef.current &&
      !intent.gaze.isNear &&
      Math.hypot(intent.gaze.dx, intent.gaze.dy) > 0.36
    ) {
      localHoverRef.current = false;
    }

    let dx = dockTucked ? (intent.dock.side === 'left' ? 0.65 : -0.65) : intent.gaze.dx;
    let dy = dockTucked ? -0.1 : intent.gaze.dy;
    const mag = Math.hypot(dx, dy);
    if (mag > 1) {
      dx /= mag;
      dy /= mag;
    }
    gazeTargetRef.current = { active: true, dx, dy };
    el.setIdleGaze(false);

    if (
      pressActive ||
      localHoverRef.current ||
      gestureActiveRef.current ||
      boopChordRef.current.leftDown
    ) {
      return;
    }

    const rect = el.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    dispatchSyntheticPointerMove(
      rect.left + rect.width * 0.5 + dx * GAZE_SYNTHETIC_RADIUS_X,
      rect.top + rect.height * 0.5 + dy * GAZE_SYNTHETIC_RADIUS_Y,
    );
  }, [
    intent.dnd,
    intent.dock.peeking,
    intent.dock.side,
    intent.gaze.dx,
    intent.gaze.dy,
    intent.gaze.isNear,
    intent.phase,
    pressActive,
  ]);

  // 380ms keep-alive heartbeat so BoopFace's 900ms `pointerFresh` window never expires mid-follow.
  useEffect(() => {
    const timer = window.setInterval(() => {
      const el = avatarRef.current;
      if (!el || idleBlockedRef.current) return;
      if (pressActiveRef.current || gestureActiveRef.current || boopChordRef.current.leftDown) {
        return;
      }

      if (localHoverRef.current) {
        const lp = localPointerRef.current;
        if (lp.movedAt > 0 && performance.now() - lp.movedAt < LOCAL_HOVER_IDLE_RELAX_MS) {
          el.setIdleGaze(false);
          dispatchSyntheticPointerMove(lp.x, lp.y);
        } else {
          el.setIdleGaze(true);
        }
        return;
      }

      const target = gazeTargetRef.current;
      if (!target.active) return;
      const rect = el.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;
      dispatchSyntheticPointerMove(
        rect.left + rect.width * 0.5 + target.dx * GAZE_SYNTHETIC_RADIUS_X,
        rect.top + rect.height * 0.5 + target.dy * GAZE_SYNTHETIC_RADIUS_Y,
      );
    }, GAZE_KEEPALIVE_MS);
    return () => window.clearInterval(timer);
  }, []);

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
        avatarRef.current?.setIdleGaze(false);
      }}
      onPointerLeave={() => {
        localHoverRef.current = false;
        if (!gazeTargetRef.current.active) {
          avatarRef.current?.setIdleGaze(true);
        }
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
