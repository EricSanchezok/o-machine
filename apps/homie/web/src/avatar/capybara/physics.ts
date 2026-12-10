import type { DragVelocitySample } from '@/avatar/types';
import type { AvatarIntent } from '@/bridge/generated';

export interface ScarfNode {
  x: number;
  y: number;
  vx: number;
  vy: number;
}

export interface CapybaraSimState {
  time: number;
  // Body elastic spring dynamics
  scaleY: number;
  vScale: number;
  tilt: number;
  liftY: number;
  // Edge-dock smooth slide (-1 left tuck .. 0 free .. +1 right tuck)
  dockSlide: number;
  tailDir: number;
  // Smooth 2.5D cursor gaze & blinking
  gazeX: number;
  gazeY: number;
  blink: number;
  nextBlink: number;
  doubleBlinkQueued: boolean;
  // Subtle calm idle micro-habits (occasional ear twitch / gentle curious head tilt)
  earTwitch: number;
  nextMicroHabit: number;
  idleHeadTilt: number;
  idleHeadTiltTarget: number;
  // Local transient joy impulse on tap/pet/drop
  localHappyTimer: number;
  // Expressive blend weights (0..1)
  sleepyBlend: number;
  happyBlend: number;
  thinkingBlend: number;
  catchBlend: number;
  nearBlend: number;
  // 8-segment articulated Turing paper-tape scarf chain
  tail: ScarfNode[];
}

export const SCARF_SEGMENTS = 8;
export const SCARF_SEGMENT_LENGTH = 7.4;

export function createCapybaraSimState(anchorX: number, anchorY: number): CapybaraSimState {
  const tail: ScarfNode[] = Array.from({ length: SCARF_SEGMENTS }, (_, i) => ({
    x: anchorX + i * SCARF_SEGMENT_LENGTH,
    y: anchorY + i * 1.4,
    vx: 0,
    vy: 0,
  }));

  return {
    time: 0,
    scaleY: 1,
    vScale: 0,
    tilt: 0,
    liftY: 0,
    dockSlide: 0,
    tailDir: 1,
    gazeX: 0,
    gazeY: 0,
    blink: 0,
    nextBlink: 2.8,
    doubleBlinkQueued: false,
    earTwitch: 0,
    nextMicroHabit: 9.5,
    idleHeadTilt: 0,
    idleHeadTiltTarget: 0,
    localHappyTimer: 0,
    sleepyBlend: 0,
    happyBlend: 0,
    thinkingBlend: 0,
    catchBlend: 0,
    nearBlend: 0,
    tail,
  };
}

export function triggerImpulse(sim: CapybaraSimState, strength: number, happySeconds = 0): void {
  sim.vScale += strength;
  if (happySeconds > 0) {
    sim.localHappyTimer = Math.max(sim.localHappyTimer, happySeconds);
    sim.earTwitch = 1;
  }
}

function approach(current: number, target: number, rate: number, dt: number): number {
  return current + (target - current) * Math.min(1, dt * rate);
}

export interface StepInput {
  intent: AvatarIntent;
  drag: DragVelocitySample;
  fileDropHover: boolean;
  localPointerGaze: { dx: number; dy: number; active: boolean };
  reducedMotion: boolean;
  stageWidth: number;
  stageHeight: number;
}

export interface StepOutput {
  bodyX: number;
  bodyY: number;
  scaleX: number;
  scaleY: number;
  tilt: number;
  breathPhase: number;
  anchorX: number;
  anchorY: number;
}

export function stepCapybaraSim(
  sim: CapybaraSimState,
  dtRaw: number,
  input: StepInput,
): StepOutput {
  const dt = Math.min(0.04, Math.max(0.001, dtRaw));
  sim.time += dt;
  const t = sim.time;

  const { intent, drag, fileDropHover, localPointerGaze, reducedMotion, stageWidth, stageHeight } =
    input;

  if (sim.localHappyTimer > 0) {
    sim.localHappyTimer = Math.max(0, sim.localHappyTimer - dt);
  }

  const isSleepy = intent.phase === 'sleepy' || intent.dnd;
  const isThinking = !isSleepy && intent.phase === 'thinking';
  const isSpeaking = !isSleepy && intent.phase === 'speaking';
  const isHappy = !isSleepy && (intent.mood === 'happy' || sim.localHappyTimer > 0);
  const isNear = !isSleepy && (intent.gaze.isNear || localPointerGaze.active || fileDropHover);

  sim.sleepyBlend = approach(sim.sleepyBlend, isSleepy ? 1 : 0, 5.5, dt);
  sim.happyBlend = approach(sim.happyBlend, isHappy ? 1 : 0, 10, dt);
  sim.thinkingBlend = approach(sim.thinkingBlend, isThinking ? 1 : 0, 7, dt);
  sim.catchBlend = approach(sim.catchBlend, fileDropHover ? 1 : 0, 12, dt);
  sim.nearBlend = approach(sim.nearBlend, isNear ? 1 : 0, 9, dt);

  // Edge-dock slide target: tucked half-peek (-1 left / +1 right) when docked and not peeking
  const dockTucked = intent.dock.side !== 'none' && !intent.dock.peeking && !drag.dragging;
  const targetDockSlide = !dockTucked ? 0 : intent.dock.side === 'left' ? -1 : 1;
  sim.dockSlide = approach(sim.dockSlide, targetDockSlide, 8.5, dt);

  // Flip Turing paper-tape scarf inward when docked on the right edge so the fluttering tail peeks out!
  const targetTailDir = intent.dock.side === 'right' ? -1 : 1;
  sim.tailDir = approach(sim.tailDir, targetTailDir, 7, dt);

  // Damped harmonic squash-and-stretch spring
  const springForce = -135 * (sim.scaleY - 1) - 13 * sim.vScale;
  sim.vScale += springForce * dt;
  sim.scaleY = Math.max(0.84, Math.min(1.2, sim.scaleY + sim.vScale * dt));

  const dragSpeed = Math.hypot(drag.vx, drag.vy);
  const dragStretch = reducedMotion ? 0 : Math.min(0.085, dragSpeed * 0.0045);
  const speakBounce = !reducedMotion && isSpeaking ? Math.sin(t * 9.5) * 0.025 : 0;
  const happyBounce = !reducedMotion && isHappy ? Math.abs(Math.sin(t * 7.8)) * 0.032 : 0;
  const breathCycle = reducedMotion ? 0 : Math.sin(t * (isSleepy ? 1.15 : 1.65));
  const breathScale = breathCycle * 0.014;

  const finalScaleY = sim.scaleY + dragStretch + speakBounce + happyBounce + breathScale;
  const finalScaleX = 1 / Math.sqrt(Math.max(0.75, finalScaleY));

  // Calm idle micro-habits (occasional gentle ear flick or subtle head tilt, never noisy)
  sim.nextMicroHabit -= dt;
  if (sim.nextMicroHabit <= 0) {
    sim.nextMicroHabit = 12 + Math.random() * 10;
    if (!isSleepy && !drag.dragging && !reducedMotion) {
      if (Math.random() < 0.6) {
        sim.earTwitch = 1;
      } else {
        sim.idleHeadTiltTarget = (Math.random() < 0.5 ? -1 : 1) * 0.065;
        setTimeout(() => {
          sim.idleHeadTiltTarget = 0;
        }, 2200);
      }
    }
  }
  sim.earTwitch = Math.max(0, sim.earTwitch - dt * 3.4);
  sim.idleHeadTilt = approach(sim.idleHeadTilt, sim.idleHeadTiltTarget, 4.5, dt);

  // Tilt combines drag velocity, edge-dock peek lean, thinking tilt, and idle curiosity
  const dragTilt = drag.dragging ? Math.max(-0.26, Math.min(0.26, drag.vx * 0.015)) : 0;
  const dockTilt = sim.dockSlide * -0.22; // leans playfully into view from the screen edge
  const thinkTilt = sim.thinkingBlend * 0.07;
  const catchTilt = sim.catchBlend * -0.04;
  const targetTilt = reducedMotion
    ? dockTilt
    : dragTilt + dockTilt + thinkTilt + catchTilt + sim.idleHeadTilt;
  sim.tilt = approach(sim.tilt, targetTilt, 11, dt);

  // Subtle vertical hover & sleepy settle
  const hoverAmp = reducedMotion ? 0 : isSleepy ? 1.4 : isSpeaking ? 3.8 : 2.6;
  const targetLift =
    sim.sleepyBlend * 7 +
    (drag.dragging ? -5 : 0) -
    sim.catchBlend * 3 +
    Math.sin(t * (isSleepy ? 1.15 : 1.85)) * hoverAmp -
    (isHappy && !reducedMotion ? Math.abs(Math.sin(t * 7.8)) * 4.5 : 0);
  sim.liftY = approach(sim.liftY, targetLift, 10, dt);

  // Smooth 2.5D cursor gaze (local webview pointer takes priority when hovering directly,
  // falling back to Rust global OS cursor gaze from gaze.rs)
  const rawDx = localPointerGaze.active ? localPointerGaze.dx : intent.gaze.dx;
  const rawDy = localPointerGaze.active ? localPointerGaze.dy : intent.gaze.dy;
  const targetGX = isSleepy ? 0 : isThinking ? 0.45 : Math.max(-1, Math.min(1, rawDx));
  const targetGY = isSleepy ? 0.25 : isThinking ? -0.42 : Math.max(-1, Math.min(1, rawDy));
  sim.gazeX = approach(sim.gazeX, targetGX, 10, dt);
  sim.gazeY = approach(sim.gazeY, targetGY, 10, dt);

  // Natural irregular blinking (occasional cute double-blink)
  if (!isSleepy && !isHappy) {
    sim.nextBlink -= dt;
    if (sim.nextBlink <= 0) {
      sim.blink = 1;
      if (sim.doubleBlinkQueued) {
        sim.doubleBlinkQueued = false;
        sim.nextBlink = 3.2 + Math.random() * 2.8;
      } else if (Math.random() < 0.22) {
        sim.doubleBlinkQueued = true;
        sim.nextBlink = 0.24;
      } else {
        sim.nextBlink = 2.9 + Math.random() * 3.1;
      }
    } else if (sim.blink > 0) {
      sim.blink = Math.max(0, sim.blink - dt * 8.5);
    }
  } else {
    sim.blink = 0;
  }

  // Compute body center inside canvas
  const dockOffsetX = sim.dockSlide * 76;
  const bodyX = stageWidth * 0.5 + dockOffsetX;
  const bodyY = stageHeight * 0.57 + sim.liftY;

  // Scarf knot anchor on the active side of the neck collar (rotates with body tilt)
  const localAnchorX = 25.5 * sim.tailDir;
  const localAnchorY = -3.2;
  const cosT = Math.cos(sim.tilt);
  const sinT = Math.sin(sim.tilt);
  const anchorX = bodyX + localAnchorX * cosT - localAnchorY * sinT;
  const anchorY = bodyY + localAnchorX * sinT + localAnchorY * cosT;

  updateScarfChain(
    sim.tail,
    anchorX,
    anchorY,
    sim.tailDir,
    drag,
    dt,
    t,
    isSleepy,
    isThinking,
    isHappy,
    reducedMotion,
  );

  return {
    bodyX,
    bodyY,
    scaleX: finalScaleX,
    scaleY: finalScaleY,
    tilt: sim.tilt,
    breathPhase: breathCycle,
    anchorX,
    anchorY,
  };
}

function updateScarfChain(
  chain: ScarfNode[],
  anchorX: number,
  anchorY: number,
  tailDir: number,
  drag: DragVelocitySample,
  dt: number,
  t: number,
  isSleepy: boolean,
  isThinking: boolean,
  isHappy: boolean,
  reducedMotion: boolean,
): void {
  const head = chain[0];
  if (!head) return;
  head.x = anchorX;
  head.y = anchorY;

  const dir = tailDir >= 0 ? 1 : -1;

  for (let i = 1; i < chain.length; i += 1) {
    const node = chain[i];
    const prev = chain[i - 1];
    if (!node || !prev) continue;
    const frac = i / (chain.length - 1);

    let windX = dir * (1.8 + (reducedMotion ? 0 : Math.sin(t * 2.2 - i * 0.65) * 0.65));
    let windY = 0.62 + (reducedMotion ? 0 : Math.cos(t * 1.75 - i * 0.55) * 0.32);

    if (isSleepy) {
      // Scarf gently tucks inward around the chin like a warm cozy blanket
      windX = -dir * (1.25 * (1 - frac * 0.35));
      windY = 0.72 + (reducedMotion ? 0 : Math.sin(t * 1.0 - i * 0.4) * 0.1);
    } else if (isThinking && !reducedMotion) {
      // Lifts gently in a subtle Turing tape wave
      windX = dir * (2.5 + Math.sin(t * 4.4 - i * 0.72) * 0.95);
      windY = -0.25 + Math.cos(t * 3.8 - i * 0.68) * 0.62;
    } else if (isHappy && !reducedMotion) {
      windX = dir * (2.25 + Math.sin(t * 6.2 - i * 0.75) * 1.25);
      windY = -0.65 + Math.cos(t * 5.2 - i * 0.7) * 0.75;
    }

    // Real OS window drag velocity streams the scarf behind movement!
    const dragForceX = drag.dragging ? -drag.vx * 0.36 : 0;
    const dragForceY = drag.dragging ? -drag.vy * 0.3 : 0;

    node.vx = (node.vx + (windX + dragForceX) * dt * 16) * 0.83;
    node.vy = (node.vy + (windY + dragForceY) * dt * 16) * 0.83;

    node.x += node.vx;
    node.y += node.vy;

    const dx = node.x - prev.x;
    const dy = node.y - prev.y;
    const dist = Math.hypot(dx, dy) || 0.001;
    node.x = prev.x + (dx / dist) * SCARF_SEGMENT_LENGTH;
    node.y = prev.y + (dy / dist) * SCARF_SEGMENT_LENGTH;
  }
}
