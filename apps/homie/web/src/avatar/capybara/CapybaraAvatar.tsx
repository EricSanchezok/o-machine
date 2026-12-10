import { type PointerEvent as ReactPointerEvent, useEffect, useRef } from 'react';
import bodyUrl from '@/avatar/capybara/assets/body.webp';
import earLeftUrl from '@/avatar/capybara/assets/ear-left.webp';
import earRightUrl from '@/avatar/capybara/assets/ear-right.webp';
import pawLeftUrl from '@/avatar/capybara/assets/paw-left.webp';
import pawRightUrl from '@/avatar/capybara/assets/paw-right.webp';
import {
  type CapybaraSimState,
  createCapybaraSimState,
  stepCapybaraSim,
  triggerImpulse,
} from '@/avatar/capybara/physics';
import { drawScarfCollar, drawScarfKnot, drawScarfTail } from '@/avatar/capybara/scarfRenderer';
import type { AvatarViewProps } from '@/avatar/types';

interface LoadedParts {
  body: HTMLImageElement;
  earLeft: HTMLImageElement;
  earRight: HTMLImageElement;
  pawLeft: HTMLImageElement;
  pawRight: HTMLImageElement;
  ready: boolean;
}

const STAGE_WIDTH = 240;
const STAGE_HEIGHT = 198;
const BODY_W = 96;
const BODY_H = 130;

function loadImage(src: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.decoding = 'async';
    img.onload = () => resolve(img);
    img.onerror = reject;
    img.src = src;
  });
}

function drawObsidianEyes(
  ctx: CanvasRenderingContext2D,
  sim: CapybaraSimState,
  isConcerned: boolean,
): void {
  // Subtle 2.5D parallax shift across the rounded wool face
  const gx = sim.gazeX * 5.0;
  const gy = sim.gazeY * 3.0;
  const baseY = -31 + gy;
  const spacing = 21.5;

  ctx.save();
  ctx.translate(gx, baseY);

  // Soft warm rosy wool cheek blush when happy or petted
  if (sim.happyBlend > 0.04) {
    ctx.save();
    ctx.globalAlpha = sim.happyBlend * 0.42;
    for (const side of [-1, 1]) {
      const cx = side * (spacing + 5.5);
      const cy = 9.5;
      const blush = ctx.createRadialGradient(cx, cy, 1, cx, cy, 9.5);
      blush.addColorStop(0, 'rgba(226, 108, 92, 0.92)');
      blush.addColorStop(1, 'rgba(226, 108, 92, 0)');
      ctx.fillStyle = blush;
      ctx.beginPath();
      ctx.arc(cx, cy, 9.5, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();
  }

  if (sim.happyBlend > 0.48) {
    // Warm joyful curved smile eyes (◠ ◠)
    ctx.strokeStyle = '#24140B';
    ctx.lineWidth = 2.6;
    ctx.lineCap = 'round';
    for (const side of [-1, 1]) {
      ctx.beginPath();
      ctx.arc(side * spacing, 1.5, 4.9, Math.PI * 1.12, Math.PI * 1.88);
      ctx.stroke();
    }
    ctx.restore();
    return;
  }

  if (sim.sleepyBlend > 0.48) {
    // Serene restful sleeping arcs (ᴗ ᴗ)
    ctx.strokeStyle = '#2D1A0E';
    ctx.globalAlpha = 0.85;
    ctx.lineWidth = 2.2;
    ctx.lineCap = 'round';
    for (const side of [-1, 1]) {
      ctx.beginPath();
      ctx.arc(side * spacing, -0.5, 4.7, Math.PI * 0.14, Math.PI * 0.86);
      ctx.stroke();
    }
    ctx.restore();
    return;
  }

  // Glossy black obsidian glass-bead eyes pressed snugly into the caramel wool felt
  const catchBoost = 1 + sim.catchBlend * 0.17 + (isConcerned ? 0.08 : 0);
  const openRatio = Math.max(0.08, 1 - sim.blink);
  const rx = 4.65 * catchBoost;
  const ry = 4.85 * catchBoost;
  const sparkleShiftX = sim.gazeX * 0.85;
  const sparkleShiftY = sim.gazeY * 0.65;

  for (const side of [-1, 1]) {
    const ex = side * spacing;

    // Subtle recessed wool-felt socket ambient occlusion ring
    ctx.beginPath();
    ctx.ellipse(ex, 0.7, rx + 1.4, ry + 1.3, 0, 0, Math.PI * 2);
    ctx.fillStyle = 'rgba(66, 36, 15, 0.28)';
    ctx.fill();

    // Solid glossy obsidian bead sphere
    ctx.save();
    ctx.beginPath();
    ctx.ellipse(ex, 0, rx, ry, 0, 0, Math.PI * 2);
    const beadGrad = ctx.createRadialGradient(
      ex - 1.4 + sparkleShiftX * 0.4,
      -1.6 + sparkleShiftY * 0.4,
      0.5,
      ex,
      0.5,
      rx + 1.5,
    );
    beadGrad.addColorStop(0, '#362D27');
    beadGrad.addColorStop(0.35, '#120D0A');
    beadGrad.addColorStop(1, '#060403');
    ctx.fillStyle = beadGrad;
    ctx.fill();

    // Crisp dual glass specular catchlights
    if (openRatio > 0.35) {
      ctx.beginPath();
      ctx.arc(ex - 1.55 + sparkleShiftX, -1.65 + sparkleShiftY, 1.55 * catchBoost, 0, Math.PI * 2);
      ctx.fillStyle = 'rgba(255, 253, 248, 0.94)';
      ctx.fill();

      ctx.beginPath();
      ctx.arc(ex + 1.45 + sparkleShiftX * 0.6, 1.7 + sparkleShiftY * 0.6, 0.72, 0, Math.PI * 2);
      ctx.fillStyle = 'rgba(255, 244, 224, 0.46)';
      ctx.fill();
    }

    // Organic caramel-wool upper eyelid during blink or focused thinking squint
    const lidCover = Math.max(1 - openRatio, sim.thinkingBlend * 0.22);
    if (lidCover > 0.04) {
      ctx.clip();
      const lidBottom = -ry + ry * 2 * lidCover;
      ctx.fillStyle = '#AE7C4F';
      ctx.fillRect(ex - rx - 2, -ry - 2, rx * 2 + 4, lidBottom + ry + 2);
      ctx.beginPath();
      ctx.moveTo(ex - rx - 1, lidBottom);
      ctx.quadraticCurveTo(ex, lidBottom + 1.3, ex + rx + 1, lidBottom);
      ctx.strokeStyle = 'rgba(54, 29, 12, 0.42)';
      ctx.lineWidth = 1.1;
      ctx.stroke();
    }
    ctx.restore();
  }

  ctx.restore();
}

/**
 * 2.5D layered tactile needle-felted Capybara companion with live obsidian glass-bead eyes,
 * animated ears/paws, orbiting Bot micro-orbs, and 60fps spring-physics Turing paper-tape scarf.
 */
export function CapybaraAvatar({
  intent,
  skin,
  dragVelocityRef,
  fileDropHover,
  onInteract,
}: AvatarViewProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const partsRef = useRef<LoadedParts | null>(null);
  const intentRef = useRef(intent);
  const skinRef = useRef(skin);
  const fileDropHoverRef = useRef(fileDropHover);
  const onInteractRef = useRef(onInteract);

  intentRef.current = intent;
  skinRef.current = skin;
  fileDropHoverRef.current = fileDropHover;
  onInteractRef.current = onInteract;

  const simRef = useRef<CapybaraSimState | null>(null);
  const localGazeRef = useRef({ dx: 0, dy: 0, active: false });
  const rubTrackerRef = useRef({
    lastX: 0,
    lastDir: 0,
    flips: 0,
    windowStart: 0,
    lastPetAt: 0,
  });

  // Trigger a gentle tactile bounce when key semantic states pulse
  const prevMoodRef = useRef(intent.mood);
  const prevPhaseRef = useRef(intent.phase);
  const prevHoverRef = useRef(fileDropHover);

  useEffect(() => {
    const sim = simRef.current;
    if (!sim) return;
    if (intent.mood === 'happy' && prevMoodRef.current !== 'happy') {
      triggerImpulse(sim, 0.24, 1.4);
    } else if (intent.phase !== prevPhaseRef.current) {
      triggerImpulse(sim, 0.14);
    }
    if (fileDropHover && !prevHoverRef.current) {
      triggerImpulse(sim, 0.18);
    }
    prevMoodRef.current = intent.mood;
    prevPhaseRef.current = intent.phase;
    prevHoverRef.current = fileDropHover;
  }, [fileDropHover, intent.mood, intent.phase]);

  // Preload all 5 halo-free transparent needle-felted WebP layers once
  useEffect(() => {
    let cancelled = false;
    void Promise.all([
      loadImage(bodyUrl),
      loadImage(earLeftUrl),
      loadImage(earRightUrl),
      loadImage(pawLeftUrl),
      loadImage(pawRightUrl),
    ])
      .then(([body, earLeft, earRight, pawLeft, pawRight]) => {
        if (cancelled) return;
        partsRef.current = { body, earLeft, earRight, pawLeft, pawRight, ready: true };
      })
      .catch(() => {
        // Non-fatal: canvas keeps clean frame loop until assets resolve.
      });
    return () => {
      cancelled = true;
    };
  }, []);

  // Main 60fps Canvas rendering loop
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = Math.round(STAGE_WIDTH * dpr);
    canvas.height = Math.round(STAGE_HEIGHT * dpr);

    if (!simRef.current) {
      simRef.current = createCapybaraSimState(STAGE_WIDTH * 0.5 + 27, STAGE_HEIGHT * 0.57 - 3);
    }

    const mediaQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
    let reducedMotion = mediaQuery.matches;
    const onMotionPrefChange = (ev: MediaQueryListEvent) => {
      reducedMotion = ev.matches;
    };
    mediaQuery.addEventListener('change', onMotionPrefChange);

    let rafId = 0;
    let lastTs = performance.now();

    const renderFrame = (now: number) => {
      const dt = (now - lastTs) / 1000;
      lastTs = now;

      const sim = simRef.current;
      if (!sim) return;

      const curIntent = intentRef.current;
      const curSkin = skinRef.current;
      const curDrag = dragVelocityRef.current ?? { vx: 0, vy: 0, dragging: false };
      const curDropHover = fileDropHoverRef.current;

      const pose = stepCapybaraSim(sim, dt, {
        intent: curIntent,
        drag: curDrag,
        fileDropHover: curDropHover,
        localPointerGaze: localGazeRef.current,
        reducedMotion,
        stageWidth: STAGE_WIDTH,
        stageHeight: STAGE_HEIGHT,
      });

      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, STAGE_WIDTH, STAGE_HEIGHT);

      const accentRgb = curSkin === 'glass' ? '92, 99, 240' : '212, 115, 59';
      const isConcerned = curIntent.mood === 'concerned';

      // 1. Subtle ambient catch/thinking halo behind body
      const haloAlpha = Math.max(sim.catchBlend * 0.24, sim.thinkingBlend * 0.14);
      if (haloAlpha > 0.01) {
        const halo = ctx.createRadialGradient(
          pose.bodyX,
          pose.bodyY,
          16,
          pose.bodyX,
          pose.bodyY,
          76,
        );
        halo.addColorStop(0, `rgba(${accentRgb}, ${haloAlpha.toFixed(3)})`);
        halo.addColorStop(1, `rgba(${accentRgb}, 0)`);
        ctx.fillStyle = halo;
        ctx.beginPath();
        ctx.arc(pose.bodyX, pose.bodyY, 76, 0, Math.PI * 2);
        ctx.fill();
      }

      // 2. Soft floating ground shadow (fades cleanly when tucked at screen edge)
      const shadowVisibility = Math.max(0, 1 - Math.abs(sim.dockSlide) * 1.15);
      if (shadowVisibility > 0.02) {
        const liftFactor = Math.max(0.65, 1 - (STAGE_HEIGHT * 0.58 - pose.bodyY) / 110);
        ctx.save();
        ctx.globalAlpha = shadowVisibility * 0.22;
        ctx.beginPath();
        ctx.ellipse(
          pose.bodyX,
          STAGE_HEIGHT - 12,
          36 * liftFactor,
          7.5 * liftFactor,
          0,
          0,
          Math.PI * 2,
        );
        ctx.fillStyle = '#24160C';
        ctx.filter = 'blur(3.5px)';
        ctx.fill();
        ctx.filter = 'none';
        ctx.restore();
      }

      // 3. Orbiting Specialist Bot micro-orbs (1..3 serene orbs echoing Set B BotsIcon)
      const activeBots = curIntent.activeBots.slice(0, 3);
      if (activeBots.length > 0 && shadowVisibility > 0.15) {
        for (let i = 0; i < activeBots.length; i += 1) {
          const bot = activeBots[i];
          if (!bot) continue;
          const phase = sim.time * 1.65 + (i * Math.PI * 2) / activeBots.length;
          const ox = pose.bodyX + Math.cos(phase) * 63;
          const oy = pose.bodyY - 12 + Math.sin(phase) * 20;
          const orbR = i === 0 ? 4.4 : 3.3;
          ctx.save();
          ctx.fillStyle =
            bot.status === 'failed' ? '#D9534F' : curSkin === 'glass' ? '#6068F4' : '#C96C3A';
          ctx.globalAlpha = (i === 0 ? 0.82 : 0.55) * shadowVisibility;
          ctx.beginPath();
          ctx.arc(ox, oy, orbR, 0, Math.PI * 2);
          ctx.fill();
          ctx.restore();
        }
      }

      // 4. Layered 2.5D Needle-Felted Capybara body + ears + paws + eyes + collar
      const parts = partsRef.current;
      ctx.save();
      ctx.translate(pose.bodyX, pose.bodyY);
      ctx.rotate(pose.tilt);
      ctx.scale(pose.scaleX, pose.scaleY);

      if (curIntent.connection === 'offline' || curIntent.connection === 'reconnecting') {
        ctx.globalAlpha = 0.88;
      }

      if (parts?.ready) {
        // 4a. Left & Right espresso-brown needle-felted ears (behind crown with counter-parallax)
        const earParallaxX = -sim.gazeX * 1.4;
        const earTwitchWave = Math.sin(sim.time * 26) * sim.earTwitch * 0.2;
        const earDroop = sim.sleepyBlend * 0.34;
        const earPerk = sim.nearBlend * 0.12 + sim.catchBlend * 0.16 + sim.happyBlend * 0.14;

        for (const side of [-1, 1]) {
          const earImg = side < 0 ? parts.earLeft : parts.earRight;
          const earW = 24;
          const earH = earW * (earImg.height / Math.max(1, earImg.width));
          const pivotX = side * 30 + earParallaxX;
          const pivotY = -43 + sim.sleepyBlend * 2.5;
          const rot = side * (earDroop - earPerk) + earTwitchWave * (side < 0 ? 1 : -0.7);

          ctx.save();
          ctx.translate(pivotX, pivotY);
          ctx.rotate(rot);
          ctx.drawImage(earImg, -earW * 0.5, -earH * 0.72, earW, earH);
          ctx.restore();
        }

        // 4b. Main toasted caramel-cocoa needle-felted wool body
        ctx.drawImage(parts.body, -BODY_W * 0.5, -BODY_H * 0.5, BODY_W, BODY_H);

        // 4c. Left & Right espresso-tipped front paws (tucked cleanly beneath scarf collar seam)
        const pawBreathY = pose.breathPhase * 1.1;
        const pawLift =
          sim.happyBlend * 3.2 +
          sim.catchBlend * 4.5 +
          (curIntent.phase === 'speaking' ? Math.sin(sim.time * 8) * 1.8 : 0);

        for (const side of [-1, 1]) {
          const pawImg = side < 0 ? parts.pawLeft : parts.pawRight;
          const pawW = 24;
          const pawH = pawW * (pawImg.height / Math.max(1, pawImg.width));
          const shoulderX = side * 24;
          const shoulderY = -2 + pawBreathY - pawLift * 0.45;
          const pawRot =
            side *
            (-0.04 +
              sim.sleepyBlend * 0.12 -
              sim.catchBlend * 0.26 -
              sim.happyBlend * 0.18 +
              (curDrag.dragging ? Math.sin(sim.time * 12 + side) * 0.14 : 0));

          ctx.save();
          ctx.translate(shoulderX, shoulderY);
          ctx.rotate(pawRot);
          ctx.shadowColor = 'rgba(54, 29, 12, 0.22)';
          ctx.shadowBlur = 4;
          ctx.shadowOffsetY = 1.5;
          ctx.drawImage(pawImg, -pawW * 0.5, -2, pawW, pawH);
          ctx.restore();
        }
      }

      // 4d. Procedural obsidian glass-bead eyes + rosy cheek blush
      drawObsidianEyes(ctx, sim, isConcerned);

      // 4e. Snug woven ivory Turing paper-tape scarf collar (cleanly overlaps neck + paw tops)
      drawScarfCollar(ctx);

      ctx.restore();

      // 5. 60fps physics-driven fluttering woven Turing paper-tape tail (isolated hole punch!)
      drawScarfTail(
        ctx,
        STAGE_WIDTH,
        STAGE_HEIGHT,
        dpr,
        sim.tail,
        sim.time,
        sim.thinkingBlend,
        curSkin,
      );

      // 5b. Folded linen knot layered OVER the tail origin so the ribbon emerges cleanly from inside
      ctx.save();
      ctx.translate(pose.bodyX, pose.bodyY);
      ctx.rotate(pose.tilt);
      ctx.scale(pose.scaleX, pose.scaleY);
      drawScarfKnot(ctx, sim.tailDir);
      ctx.restore();

      // 6. Calm slow-rising breath dot when in sleepy / DND rest mode
      if (sim.sleepyBlend > 0.5 && !reducedMotion) {
        const phase = (sim.time * 0.52) % 1;
        ctx.save();
        ctx.globalAlpha = Math.sin(phase * Math.PI) * 0.5 * sim.sleepyBlend;
        ctx.fillStyle = curSkin === 'glass' ? '#7078F8' : '#D48A5A';
        ctx.beginPath();
        ctx.arc(
          pose.bodyX + 26 + phase * 10,
          pose.bodyY - 46 - phase * 22,
          2.9 - phase * 1.1,
          0,
          Math.PI * 2,
        );
        ctx.fill();
        ctx.restore();
      }

      // 7. Ultra-discreet micro indicator dot ONLY for unread or offline/reconnecting alerts
      const showUnread = curIntent.unreadCount > 0 && !curIntent.dnd;
      const showWarn =
        curIntent.connection === 'reconnecting' || curIntent.connection === 'offline';
      if (showUnread || showWarn) {
        const dotX = pose.bodyX + (sim.dockSlide > 0.4 ? -28 : 34);
        const dotY = pose.bodyY - 48;
        ctx.save();
        ctx.fillStyle = showUnread ? (curSkin === 'glass' ? '#5258E8' : '#C96C3A') : '#C77D17';
        ctx.beginPath();
        ctx.arc(dotX, dotY, 3.6, 0, Math.PI * 2);
        ctx.fill();
        ctx.strokeStyle = 'rgba(255, 255, 255, 0.85)';
        ctx.lineWidth = 1.4;
        ctx.stroke();
        ctx.restore();
      }

      rafId = requestAnimationFrame(renderFrame);
    };

    rafId = requestAnimationFrame(renderFrame);
    return () => {
      cancelAnimationFrame(rafId);
      mediaQuery.removeEventListener('change', onMotionPrefChange);
    };
  }, [dragVelocityRef]);

  function handlePointerMove(ev: ReactPointerEvent<HTMLCanvasElement>) {
    const rect = ev.currentTarget.getBoundingClientRect();
    const x = ev.clientX - rect.left;
    const y = ev.clientY - rect.top;

    // Update immediate local 2.5D eye tracking
    const cx = STAGE_WIDTH * 0.5;
    const cy = STAGE_HEIGHT * 0.52;
    localGazeRef.current = {
      dx: Math.max(-1, Math.min(1, (x - cx) / 96)),
      dy: Math.max(-1, Math.min(1, (y - cy) / 96)),
      active: true,
    };

    // Detect gentle back-and-forth head rub on the capybara's crown!
    const inCrown = x >= cx - 44 && x <= cx + 44 && y >= 32 && y <= 104;
    if (!inCrown || dragVelocityRef.current?.dragging) return;

    const tracker = rubTrackerRef.current;
    const now = performance.now();
    if (now - tracker.lastPetAt < 1600) return;

    if (now - tracker.windowStart > 950) {
      tracker.windowStart = now;
      tracker.flips = 0;
      tracker.lastX = x;
      tracker.lastDir = 0;
      return;
    }

    const dx = x - tracker.lastX;
    if (Math.abs(dx) >= 5) {
      const dir = dx > 0 ? 1 : -1;
      if (tracker.lastDir !== 0 && dir !== tracker.lastDir) {
        tracker.flips += 1;
        if (tracker.flips >= 3) {
          tracker.lastPetAt = now;
          tracker.flips = 0;
          if (simRef.current) triggerImpulse(simRef.current, 0.24, 2.2);
          onInteractRef.current({ kind: 'pet' });
        }
      }
      tracker.lastDir = dir;
      tracker.lastX = x;
    }
  }

  function handlePointerLeave() {
    localGazeRef.current.active = false;
  }

  function handleDoubleClick() {
    if (simRef.current) triggerImpulse(simRef.current, 0.28, 2.2);
    onInteractRef.current({ kind: 'poke' });
  }

  return (
    <canvas
      ref={canvasRef}
      aria-label="Homie 焦糖毛毡小水豚"
      onPointerMove={handlePointerMove}
      onPointerLeave={handlePointerLeave}
      onDoubleClick={handleDoubleClick}
      className="block h-[198px] w-[240px] select-none"
    />
  );
}
