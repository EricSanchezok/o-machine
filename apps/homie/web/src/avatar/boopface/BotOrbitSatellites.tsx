import { AnimatePresence, motion } from 'motion/react';
import { Fragment, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { AvatarBotIndicator } from '@/bridge/generated';
import { SPRING_SNAPPY } from '@/design/motion';

const MAX_ORBIT_TRACKS = 3;
const WAKE_LAGS_RAD = [0.12, 0.25, 0.39] as const;
const WAKE_SCALES = [0.58, 0.38, 0.24] as const;
const WAKE_OPACITIES = [0.42, 0.22, 0.1] as const;
const HIT_PAD_PX = 22;
const PILL_EDGE_MARGIN_PX = 6;

interface TrackPreset {
  tiltRad: number;
  periodSec: number;
  ryFactor: number;
  initialAngle: number;
}

const TRACK_PRESETS: readonly [TrackPreset, TrackPreset, TrackPreset] = [
  { tiltRad: (-15 * Math.PI) / 180, periodSec: 10.8, ryFactor: 1.0, initialAngle: 0.45 },
  { tiltRad: (12 * Math.PI) / 180, periodSec: 12.6, ryFactor: 1.06, initialAngle: 2.65 },
  { tiltRad: (-6 * Math.PI) / 180, periodSec: 14.4, ryFactor: 1.16, initialAngle: 4.55 },
];

interface SatellitePalette {
  light: string;
  main: string;
  deep: string;
  glow: string;
  ring: string;
}

const IVORY_PALETTES: readonly [SatellitePalette, ...SatellitePalette[]] = [
  {
    light: '#F3B48B',
    main: '#C96C3A',
    deep: '#8F421B',
    glow: 'rgba(201, 108, 58, 0.46)',
    ring: 'rgba(201, 108, 58, 0.24)',
  },
  {
    light: '#86DFB9',
    main: '#2F926B',
    deep: '#1C6247',
    glow: 'rgba(47, 146, 107, 0.44)',
    ring: 'rgba(47, 146, 107, 0.24)',
  },
  {
    light: '#F5CF86',
    main: '#D18D2B',
    deep: '#915C12',
    glow: 'rgba(209, 141, 43, 0.44)',
    ring: 'rgba(209, 141, 43, 0.24)',
  },
  {
    light: '#B2C1EA',
    main: '#6A7AA6',
    deep: '#414F75',
    glow: 'rgba(106, 122, 166, 0.44)',
    ring: 'rgba(106, 122, 166, 0.24)',
  },
  {
    light: '#DFAAC8',
    main: '#A5648C',
    deep: '#6E395A',
    glow: 'rgba(165, 100, 140, 0.44)',
    ring: 'rgba(165, 100, 140, 0.24)',
  },
];

const GLASS_PALETTES: readonly [SatellitePalette, ...SatellitePalette[]] = [
  {
    light: '#AAB0FF',
    main: '#5258E8',
    deep: '#3338A8',
    glow: 'rgba(82, 88, 232, 0.48)',
    ring: 'rgba(82, 88, 232, 0.24)',
  },
  {
    light: '#7CE4BE',
    main: '#0A9668',
    deep: '#076345',
    glow: 'rgba(10, 150, 104, 0.44)',
    ring: 'rgba(10, 150, 104, 0.24)',
  },
  {
    light: '#8CD8FA',
    main: '#0284C7',
    deep: '#035785',
    glow: 'rgba(2, 132, 199, 0.46)',
    ring: 'rgba(2, 132, 199, 0.24)',
  },
  {
    light: '#F8CE7E',
    main: '#D97706',
    deep: '#964E04',
    glow: 'rgba(217, 119, 6, 0.44)',
    ring: 'rgba(217, 119, 6, 0.24)',
  },
  {
    light: '#D9AEFB',
    main: '#9333EA',
    deep: '#621DA3',
    glow: 'rgba(147, 51, 234, 0.44)',
    ring: 'rgba(147, 51, 234, 0.24)',
  },
];

const FAILED_PALETTE: SatellitePalette = {
  light: '#F9A8A8',
  main: '#D94B4B',
  deep: '#982626',
  glow: 'rgba(217, 75, 75, 0.52)',
  ring: 'rgba(217, 75, 75, 0.28)',
};

function resolveTrackPreset(index: number): TrackPreset {
  return TRACK_PRESETS[index % TRACK_PRESETS.length] ?? TRACK_PRESETS[0];
}

function hashBotId(id: string): number {
  let hash = 2166136261;
  for (let i = 0; i < id.length; i += 1) {
    hash ^= id.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

function resolvePaletteByIndex(
  bot: AvatarBotIndicator,
  colorIndex: number,
  panelSkin: string,
): SatellitePalette {
  if (bot.status === 'failed') return FAILED_PALETTE;
  const palettes = panelSkin === 'glass' ? GLASS_PALETTES : IVORY_PALETTES;
  return palettes[colorIndex % palettes.length] ?? palettes[0];
}

interface OrbitParticle {
  id: string;
  trackIndex: number;
  colorIndex: number;
  theta: number;
  enterProgress: number;
  leaving: boolean;
  hoverBoost: number;
  lastX: number;
  lastY: number;
  lastZ: number;
}

interface RenderEntry {
  bot: AvatarBotIndicator;
  leaving: boolean;
}

interface ProjectedPoint {
  x: number;
  y: number;
  z: number;
  scale: number;
  opacity: number;
}

function projectOrbitPoint(
  theta: number,
  rx: number,
  ry: number,
  centerY: number,
  tiltRad: number,
  enterProgress: number,
): ProjectedPoint {
  const cosT = Math.cos(theta);
  const sinT = Math.sin(theta);
  const cosA = Math.cos(tiltRad);
  const sinA = Math.sin(tiltRad);

  const ex = rx * enterProgress * cosT;
  const ey = ry * enterProgress * sinT;
  const x = ex * cosA - ey * sinA;
  const y = centerY * enterProgress + ex * sinA + ey * cosA;
  const z = sinT;
  const depthNorm = (z + 1) * 0.5;
  const scale = (0.72 + 0.38 * depthNorm) * (0.25 + 0.75 * enterProgress);
  const opacity = (0.44 + 0.56 * depthNorm) * enterProgress;
  return { x, y, z, scale, opacity };
}

function projectFailedPoint(
  bobPhase: number,
  slotOrder: number,
  rx: number,
  ry: number,
  centerY: number,
  enterProgress: number,
): ProjectedPoint {
  const baseAngle = 0.62 + slotOrder * 0.36;
  const x = rx * 0.8 * Math.cos(baseAngle) * enterProgress;
  const y = (centerY + ry * 0.78 * Math.sin(baseAngle) + Math.sin(bobPhase) * 2.2) * enterProgress;
  return {
    x,
    y,
    z: 0.75,
    scale: 1.04 * (0.25 + 0.75 * enterProgress),
    opacity: enterProgress,
  };
}

function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false;
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

export interface BotOrbitSatellitesProps {
  /** Active running or failed specialist Bots (up to 3 rendered). */
  bots: readonly AvatarBotIndicator[];
  /** Current clamped BoopFace avatar size (`72..160`). */
  avatarSize: number;
  /** Exact tight Pet stage width (`avatarSize + 32`). */
  stageWidth: number;
  /** Exact tight Pet stage height (`avatarSize + 28`). */
  stageHeight: number;
  /** Active Homie panel skin (`ivory` | `glass`) for harmonious jewel tones. */
  panelSkin: string;
  /** While dragging Homie, suppress hover capture and clear any name pill. */
  lifting: boolean;
}

/**
 * 3D tilted-ellipse orbiting Bot satellites around `BoopFaceAvatar`.
 *
 * Returns a Fragment of direct sibling layers so front-arc satellites (`z-20`) glide physically
 * in front of BoopFace (`z-10`) while back-arc satellites (`z-5`) occlude behind Homie's 3D body.
 * All 60fps orbital transforms mutate DOM nodes imperatively with zero React re-renders per frame.
 */
export function BotOrbitSatellites({
  bots,
  avatarSize,
  stageWidth,
  stageHeight,
  panelSkin,
  lifting,
}: BotOrbitSatellitesProps) {
  const [entries, setEntries] = useState<RenderEntry[]>(() =>
    bots.slice(0, MAX_ORBIT_TRACKS).map((bot) => ({ bot, leaving: false })),
  );
  const [hoveredId, setHoveredId] = useState<string | null>(null);

  const particlesRef = useRef<Map<string, OrbitParticle>>(new Map());
  const orbNodeRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const wakeNodeRefs = useRef<Map<string, Array<HTMLSpanElement | null>>>(new Map());
  const entriesRef = useRef<RenderEntry[]>(entries);
  entriesRef.current = entries;

  const hoveredIdRef = useRef<string | null>(hoveredId);
  hoveredIdRef.current = hoveredId;

  const liftingRef = useRef(lifting);
  liftingRef.current = lifting;

  const speedFactorRef = useRef(1);
  const bobPhaseRef = useRef(0);

  const pillAnchorRef = useRef<HTMLDivElement | null>(null);
  const pillBubbleRef = useRef<HTMLDivElement | null>(null);
  const pillSizeRef = useRef<{ width: number; height: number }>({ width: 72, height: 22 });

  const geomRef = useRef({ avatarSize, stageWidth, stageHeight });
  geomRef.current = { avatarSize, stageWidth, stageHeight };

  // Clear hover immediately whenever the user starts lifting/dragging Homie.
  useEffect(() => {
    if (lifting) {
      setHoveredId(null);
    }
  }, [lifting]);

  // Reconcile incoming `bots` list cleanly without snapping existing satellites' orbital angles.
  useEffect(() => {
    const incoming = bots.slice(0, MAX_ORBIT_TRACKS);
    const incomingMap = new Map(incoming.map((b) => [b.id, b]));
    const particles = particlesRef.current;
    const reducedMotion = prefersReducedMotion();

    // Assign stable track & distinct jewel palette indices to newly added Bots.
    const usedTracks = new Set<number>();
    const usedColors = new Set<number>();
    const removedInReducedMotion: string[] = [];
    for (const [id, p] of particles) {
      const fresh = incomingMap.get(id);
      if (fresh) {
        p.leaving = false;
        usedTracks.add(p.trackIndex);
        if (fresh.status !== 'failed') {
          usedColors.add(p.colorIndex);
        }
      } else if (reducedMotion) {
        removedInReducedMotion.push(id);
      } else {
        p.leaving = true;
      }
    }
    for (const id of removedInReducedMotion) {
      particles.delete(id);
      orbNodeRefs.current.delete(id);
      wakeNodeRefs.current.delete(id);
    }

    for (const bot of incoming) {
      if (!particles.has(bot.id)) {
        let trackIndex = 0;
        while (usedTracks.has(trackIndex) && trackIndex < MAX_ORBIT_TRACKS - 1) {
          trackIndex += 1;
        }
        usedTracks.add(trackIndex);
        const paletteCount = IVORY_PALETTES.length;
        let colorIndex = hashBotId(bot.id) % paletteCount;
        if (bot.status !== 'failed') {
          for (let step = 0; step < paletteCount; step += 1) {
            const candidate = (colorIndex + step) % paletteCount;
            if (!usedColors.has(candidate)) {
              colorIndex = candidate;
              break;
            }
          }
          usedColors.add(colorIndex);
        }
        const preset = resolveTrackPreset(trackIndex);
        particles.set(bot.id, {
          id: bot.id,
          trackIndex,
          colorIndex,
          theta: preset.initialAngle + ((hashBotId(bot.id) % 100) / 100) * 0.8,
          enterProgress: reducedMotion ? 1 : 0.02,
          leaving: false,
          hoverBoost: 0,
          lastX: 0,
          lastY: 0,
          lastZ: 0.5,
        });
      }
    }

    setEntries((prev) => {
      if (reducedMotion) {
        return incoming.map((bot) => ({ bot, leaving: false }));
      }
      const next: RenderEntry[] = [];
      const seen = new Set<string>();
      for (const item of prev) {
        const fresh = incomingMap.get(item.bot.id);
        if (fresh) {
          next.push({ bot: fresh, leaving: false });
          seen.add(fresh.id);
        } else if (particles.has(item.bot.id)) {
          next.push({ bot: item.bot, leaving: true });
          seen.add(item.bot.id);
        }
      }
      for (const bot of incoming) {
        if (!seen.has(bot.id)) {
          next.push({ bot, leaving: false });
        }
      }
      return next;
    });

    if (hoveredIdRef.current && !incomingMap.has(hoveredIdRef.current)) {
      setHoveredId(null);
    }
  }, [bots]);

  const placePillClamped = useCallback((satX: number, satY: number) => {
    const anchorEl = pillAnchorRef.current;
    if (!anchorEl) return;
    if (pillBubbleRef.current) {
      const w = pillBubbleRef.current.offsetWidth;
      const h = pillBubbleRef.current.offsetHeight;
      if (w > 0 && h > 0) {
        pillSizeRef.current = { width: w, height: h };
      }
    }
    const { stageWidth: sw, stageHeight: sh } = geomRef.current;
    const { width: pw, height: ph } = pillSizeRef.current;

    const satStageX = sw * 0.5 + satX;
    const satStageY = sh * 0.5 + satY;

    const maxLeft = Math.max(PILL_EDGE_MARGIN_PX, sw - pw - PILL_EDGE_MARGIN_PX);
    const clampedLeft = Math.max(PILL_EDGE_MARGIN_PX, Math.min(maxLeft, satStageX - pw * 0.5));

    // Prefer placing below lower-half satellites so Homie's eyes remain unobstructed; flip above if tight.
    const belowTop = satStageY + 11;
    const aboveTop = satStageY - ph - 11;
    const fitsBelow = belowTop + ph <= sh - PILL_EDGE_MARGIN_PX;
    const fitsAbove = aboveTop >= PILL_EDGE_MARGIN_PX;
    const rawTop = satY >= 2 ? (fitsBelow ? belowTop : aboveTop) : fitsAbove ? aboveTop : belowTop;
    const maxTop = Math.max(PILL_EDGE_MARGIN_PX, sh - ph - PILL_EDGE_MARGIN_PX);
    const clampedTop = Math.max(PILL_EDGE_MARGIN_PX, Math.min(maxTop, rawTop));

    const offsetX = clampedLeft - sw * 0.5;
    const offsetY = clampedTop - sh * 0.5;
    anchorEl.style.transform = `translate3d(${offsetX.toFixed(1)}px, ${offsetY.toFixed(1)}px, 0)`;
  }, []);

  // Measure pill immediately on hover change so its very first paint is clamped with 0px jump,
  // and recompute static satellite positions immediately when reduced-motion is enabled (even when
  // entries, status, or avatarSize change while the rAF loop is idle).
  useLayoutEffect(() => {
    if (prefersReducedMotion()) {
      const rx = Math.min(avatarSize * 0.54, stageWidth * 0.5 - 11);
      const ry = avatarSize * 0.17;
      const centerY = avatarSize * 0.08;
      let failedIdx = 0;

      for (const entry of entries) {
        const p = particlesRef.current.get(entry.bot.id);
        if (!p) continue;
        p.enterProgress = 1;
        const preset = resolveTrackPreset(p.trackIndex);
        const pt =
          entry.bot.status === 'failed'
            ? projectFailedPoint(0, failedIdx++, rx, ry, centerY, 1)
            : projectOrbitPoint(p.theta, rx, ry * preset.ryFactor, centerY, preset.tiltRad, 1);
        p.lastX = pt.x;
        p.lastY = pt.y;
        p.lastZ = pt.z;

        const orbEl = orbNodeRefs.current.get(p.id);
        if (orbEl) {
          const isHovered = !lifting && hoveredId === p.id;
          const finalScale = pt.scale * (isHovered ? 1.28 : 1);
          const finalOpacity = isHovered ? 1 : pt.opacity;
          orbEl.style.transform = `translate3d(${pt.x.toFixed(2)}px, ${pt.y.toFixed(2)}px, 0) scale(${finalScale.toFixed(3)})`;
          orbEl.style.opacity = finalOpacity.toFixed(3);
          orbEl.style.zIndex = isHovered ? '28' : pt.z >= 0 ? '20' : '5';
          const canHit = !lifting && (pt.z >= -0.22 || isHovered);
          orbEl.style.pointerEvents = canHit ? 'auto' : 'none';
        }
        const wakeEls = wakeNodeRefs.current.get(p.id);
        if (wakeEls) {
          for (const wakeEl of wakeEls) {
            if (wakeEl) wakeEl.style.opacity = '0';
          }
        }
      }
    }
    if (!hoveredId) return;
    const p = particlesRef.current.get(hoveredId);
    if (p) {
      placePillClamped(p.lastX, p.lastY);
    }
  }, [avatarSize, entries, hoveredId, lifting, placePillClamped, stageWidth]);

  // Imperative 60fps 3D orbital physics loop (stops completely when `entries.length === 0`).
  const activeEntryCount = entries.length;
  useEffect(() => {
    if (activeEntryCount === 0) return;

    const reducedMotion = prefersReducedMotion();
    let rafId = 0;
    let lastTs = performance.now();

    const step = (ts: number) => {
      const dt = Math.min(0.05, Math.max(0.001, (ts - lastTs) / 1000));
      lastTs = ts;

      const { avatarSize: sz, stageWidth: sw } = geomRef.current;
      const rx = Math.min(sz * 0.54, sw * 0.5 - 11);
      const ry = sz * 0.17;
      const centerY = sz * 0.08;

      const activeHover = liftingRef.current ? null : hoveredIdRef.current;
      const targetSpeed = reducedMotion || activeHover !== null ? 0 : 1;
      const brakeRate = targetSpeed === 0 ? 15 : 6.5;
      speedFactorRef.current +=
        (targetSpeed - speedFactorRef.current) * Math.min(1, dt * brakeRate);
      if (Math.abs(speedFactorRef.current - targetSpeed) < 0.002) {
        speedFactorRef.current = targetSpeed;
      }

      const speed = speedFactorRef.current;
      if (!reducedMotion && activeHover === null) {
        bobPhaseRef.current += dt * 2.2;
      }

      const currentEntries = entriesRef.current;
      const particles = particlesRef.current;
      const toPrune: string[] = [];
      let failedIdx = 0;

      for (const entry of currentEntries) {
        const p = particles.get(entry.bot.id);
        if (!p) continue;

        const targetEnter = p.leaving ? 0 : 1;
        if (reducedMotion) {
          p.enterProgress = targetEnter;
        } else {
          const enterRate = p.leaving ? 12 : 8.5;
          p.enterProgress += (targetEnter - p.enterProgress) * Math.min(1, dt * enterRate);
        }
        if (p.leaving && p.enterProgress <= 0.025) {
          toPrune.push(p.id);
          continue;
        }
        if (!p.leaving && p.enterProgress > 0.995) {
          p.enterProgress = 1;
        }

        const isHovered = activeHover === p.id;
        const targetHoverBoost = isHovered ? 1 : 0;
        p.hoverBoost = reducedMotion
          ? targetHoverBoost
          : p.hoverBoost + (targetHoverBoost - p.hoverBoost) * Math.min(1, dt * 16);

        const preset = resolveTrackPreset(p.trackIndex);
        const isFailed = entry.bot.status === 'failed';

        let pt: ProjectedPoint;
        if (isFailed) {
          pt = projectFailedPoint(
            bobPhaseRef.current + failedIdx * 1.1,
            failedIdx,
            rx,
            ry,
            centerY,
            p.enterProgress,
          );
          failedIdx += 1;
        } else {
          if (!reducedMotion && speed > 0.0005) {
            const baseOmega = (Math.PI * 2) / preset.periodSec;
            // Subtle Keplerian warmth: slightly brisker across Homie's front, calmer behind.
            const keplerMod = 1 + 0.14 * Math.sin(p.theta);
            p.theta = (p.theta + baseOmega * keplerMod * speed * dt) % (Math.PI * 2);
          }
          pt = projectOrbitPoint(
            p.theta,
            rx,
            ry * preset.ryFactor,
            centerY,
            preset.tiltRad,
            p.enterProgress,
          );
        }

        p.lastX = pt.x;
        p.lastY = pt.y;
        p.lastZ = pt.z;

        const orbEl = orbNodeRefs.current.get(p.id);
        if (orbEl) {
          const finalScale = pt.scale * (1 + 0.28 * p.hoverBoost);
          const finalOpacity = Math.min(1, pt.opacity + (1 - pt.opacity) * p.hoverBoost);
          orbEl.style.transform = `translate3d(${pt.x.toFixed(2)}px, ${pt.y.toFixed(2)}px, 0) scale(${finalScale.toFixed(3)})`;
          orbEl.style.opacity = finalOpacity.toFixed(3);
          orbEl.style.zIndex = isHovered ? '28' : pt.z >= 0 ? '20' : '5';
          const canHit = !p.leaving && !liftingRef.current && (pt.z >= -0.22 || isHovered);
          orbEl.style.pointerEvents = canHit ? 'auto' : 'none';
        }

        const wakeEls = wakeNodeRefs.current.get(p.id);
        if (wakeEls) {
          for (let w = 0; w < WAKE_LAGS_RAD.length; w += 1) {
            const wakeEl = wakeEls[w];
            if (!wakeEl) continue;
            const wakeVisibility = isFailed || reducedMotion ? 0 : speed * p.enterProgress;
            if (wakeVisibility <= 0.03) {
              wakeEl.style.opacity = '0';
              continue;
            }
            const lag = (WAKE_LAGS_RAD[w] ?? 0.15) * speed;
            const wPt = projectOrbitPoint(
              p.theta - lag,
              rx,
              ry * preset.ryFactor,
              centerY,
              preset.tiltRad,
              p.enterProgress,
            );
            const wScale = wPt.scale * (WAKE_SCALES[w] ?? 0.35);
            const wOpacity = wPt.opacity * (WAKE_OPACITIES[w] ?? 0.2) * wakeVisibility;
            wakeEl.style.transform = `translate3d(${wPt.x.toFixed(2)}px, ${wPt.y.toFixed(2)}px, 0) scale(${wScale.toFixed(3)})`;
            wakeEl.style.opacity = wOpacity.toFixed(3);
            wakeEl.style.zIndex = wPt.z >= 0 ? '19' : '4';
          }
        }

        if (isHovered) {
          placePillClamped(pt.x, pt.y);
        }
      }

      if (toPrune.length > 0) {
        const pruneSet = new Set(toPrune);
        for (const id of toPrune) {
          particles.delete(id);
          orbNodeRefs.current.delete(id);
          wakeNodeRefs.current.delete(id);
        }
        setEntries((prev) => prev.filter((item) => !pruneSet.has(item.bot.id)));
      }

      if (!reducedMotion || toPrune.length > 0 || entriesRef.current.some((e) => e.leaving)) {
        rafId = window.requestAnimationFrame(step);
      }
    };

    rafId = window.requestAnimationFrame(step);
    return () => window.cancelAnimationFrame(rafId);
  }, [activeEntryCount, placePillClamped]);

  if (entries.length === 0) return null;

  const orbDiameter = Math.max(7.5, Math.min(11, Math.round((avatarSize / 108) * 9 * 2) / 2));
  const halfHit = HIT_PAD_PX / 2;
  const halfOrb = orbDiameter / 2;
  const hoveredBot =
    !lifting && hoveredId
      ? (entries.find((e) => e.bot.id === hoveredId && !e.leaving)?.bot ?? null)
      : null;

  return (
    <>
      {entries.map(({ bot }) => {
        const colorIndex =
          particlesRef.current.get(bot.id)?.colorIndex ?? hashBotId(bot.id) % IVORY_PALETTES.length;
        const palette = resolvePaletteByIndex(bot, colorIndex, panelSkin);
        const isHovered = hoveredBot?.id === bot.id;
        const isFailed = bot.status === 'failed';
        const sphereBackground = `radial-gradient(circle at 30% 26%, #ffffff 0%, ${palette.light} 32%, ${palette.main} 70%, ${palette.deep} 100%)`;

        return (
          <Fragment key={bot.id}>
            {/* Curved 3D stardust wake beads (individually depth-sorted around BoopFace) */}
            {WAKE_LAGS_RAD.map((_, wakeIdx) => (
              <span
                // biome-ignore lint/suspicious/noArrayIndexKey: fixed 3-bead wake slots per satellite
                key={`${bot.id}-w-${wakeIdx}`}
                aria-hidden="true"
                ref={(el) => {
                  if (el) {
                    const arr = wakeNodeRefs.current.get(bot.id) ?? [null, null, null];
                    arr[wakeIdx] = el;
                    wakeNodeRefs.current.set(bot.id, arr);
                  } else {
                    const arr = wakeNodeRefs.current.get(bot.id);
                    if (arr) {
                      arr[wakeIdx] = null;
                      if (arr.every((node) => node === null)) {
                        wakeNodeRefs.current.delete(bot.id);
                      }
                    }
                  }
                }}
                style={{
                  width: orbDiameter,
                  height: orbDiameter,
                  marginLeft: -halfOrb,
                  marginTop: -halfOrb,
                  background: palette.light,
                  boxShadow: `0 0 6px ${palette.glow}`,
                  opacity: 0,
                }}
                className="pointer-events-none absolute top-1/2 left-1/2 rounded-full will-change-transform"
              />
            ))}

            {/* 3D sculpted companion satellite sphere with forgiving display-only hover pad */}
            <div
              role="presentation"
              data-bot-satellite={bot.id}
              data-bot-name={bot.name}
              data-bot-status={bot.status}
              ref={(el) => {
                if (el) {
                  orbNodeRefs.current.set(bot.id, el);
                } else {
                  orbNodeRefs.current.delete(bot.id);
                }
              }}
              onPointerEnter={() => {
                if (!liftingRef.current) {
                  setHoveredId(bot.id);
                }
              }}
              onPointerLeave={() => {
                setHoveredId((cur) => (cur === bot.id ? null : cur));
              }}
              style={{
                width: HIT_PAD_PX,
                height: HIT_PAD_PX,
                marginLeft: -halfHit,
                marginTop: -halfHit,
                opacity: 0,
              }}
              className="absolute top-1/2 left-1/2 flex cursor-default items-center justify-center will-change-transform"
            >
              {/* Soft breathing attention halo for failed Bots */}
              {isFailed ? (
                <span
                  aria-hidden="true"
                  style={{
                    width: orbDiameter + 4,
                    height: orbDiameter + 4,
                    background: palette.ring,
                  }}
                  className="homie-pulse-ring pointer-events-none absolute rounded-full"
                />
              ) : null}

              {/* Sculpted 3D pearl satellite body */}
              <span
                aria-hidden="true"
                style={{
                  width: orbDiameter,
                  height: orbDiameter,
                  background: sphereBackground,
                  boxShadow: isHovered
                    ? `0 0 0 2.5px ${palette.ring}, 0 0 12px ${palette.glow}`
                    : `0 0 7px ${palette.glow}, 0 1px 2px rgba(0, 0, 0, 0.16)`,
                }}
                className="pointer-events-none relative block rounded-full transition-[box-shadow] duration-150"
              />
            </div>
          </Fragment>
        );
      })}

      {/* Smart-clamped, display-only Bot name pill (zero click, strictly inside tight Pet bounds) */}
      <div
        ref={pillAnchorRef}
        className="pointer-events-none absolute top-1/2 left-1/2 z-30 will-change-transform"
      >
        <AnimatePresence>
          {hoveredBot ? (
            <motion.div
              key={hoveredBot.id}
              ref={pillBubbleRef}
              initial={{ opacity: 0, y: 4, scale: 0.88 }}
              animate={{ opacity: 1, y: 0, scale: 1 }}
              exit={{ opacity: 0, y: 3, scale: 0.9 }}
              transition={SPRING_SNAPPY}
              style={{ maxWidth: Math.max(64, stageWidth - PILL_EDGE_MARGIN_PX * 2) }}
              className="homie-tactile truncate rounded-pill px-2.5 py-0.5 text-2xs leading-snug font-medium whitespace-nowrap text-primary select-none"
            >
              {hoveredBot.name}
            </motion.div>
          ) : null}
        </AnimatePresence>
      </div>
    </>
  );
}
