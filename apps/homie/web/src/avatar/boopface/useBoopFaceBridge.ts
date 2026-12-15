import 'boopface';
import type { BoopFace, BoopFaceActionStateDetail, BoopFaceState } from 'boopface';
import { type RefObject, useCallback, useEffect, useRef } from 'react';
import { ensureBoopFaceSkinsLoaded, resolveBoopFaceSkin } from '@/avatar/boopface/skins';
import type { AvatarInteraction } from '@/bridge/generated';
import { bindPrimaryPointerSession, type PrimaryPointerSessionHandle } from '@/design/pointer';

const DEFAULT_BOOPFACE_SIZE_PX = 108;
const MIN_BOOPFACE_SIZE_PX = 72;
const MAX_BOOPFACE_SIZE_PX = 160;
const CHORD_HIT_PADDING_PX = 18;
const CENTER_EASE_LEAD_MS = 3_000;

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
      const hitRadius = Math.max(14, Math.max(ar.width, ar.height) * 0.65);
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

export interface BoopFaceBridgeHandle {
  hostRef: RefObject<HTMLDivElement | null>;
  avatarRef: RefObject<BoopFace | null>;
  boopFaceStateRef: RefObject<BoopFaceState>;
  gestureActiveRef: RefObject<boolean>;
  localPointerRef: RefObject<{ x: number; y: number; movedAt: number }>;
  isLocalInteractionActive: () => boolean;
  /** Synchronously exits static idle power-save (`motion="full"`) and resets idle rest timers. */
  wakeMotion: () => void;
  /** Configures whether calm idle static power-save may engage after `delayMs` of stillness. */
  setIdlePowerSavePolicy: (eligible: boolean, delayMs: number) => void;
}

export interface UseBoopFaceBridgeOptions {
  panelSkin: string;
  avatarSkin: string;
  avatarRoundness: number;
  avatarSize: number;
  dnd: boolean;
  pressActive: boolean;
  lifting: boolean;
  onInteract: (interaction: AvatarInteraction) => void;
}

/**
 * Owns `<boop-face>` Web Component lifecycle, 188-skin & roundness syncing, real BoopFace
 * `face-state`/`action-state` observation, chorded-button (`buttons & 1`) pointer bridging, and
 * seamless zero-CPU static idle power-saving via BoopFace's public `motion="reduce" | "full"` API.
 */
export function useBoopFaceBridge({
  panelSkin,
  avatarSkin,
  avatarRoundness,
  avatarSize,
  dnd,
  pressActive,
  lifting,
  onInteract,
}: UseBoopFaceBridgeOptions): BoopFaceBridgeHandle {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const avatarRef = useRef<BoopFace | null>(null);
  const boopFaceStateRef = useRef<BoopFaceState>('idle');
  const gestureActiveRef = useRef(false);
  const dndRef = useRef(dnd);
  dndRef.current = dnd;
  const localPointerRef = useRef<{ x: number; y: number; movedAt: number }>({
    x: 0,
    y: 0,
    movedAt: 0,
  });
  const sessionRef = useRef<PrimaryPointerSessionHandle | null>(null);
  const onInteractRef = useRef(onInteract);
  onInteractRef.current = onInteract;

  // Zero-CPU idle power-save state (all ref-backed -> zero React re-renders).
  const osReducedMotionRef = useRef(false);
  const powerSaveActiveRef = useRef(false);
  const idlePolicyRef = useRef<{ eligible: boolean; delayMs: number }>({
    eligible: false,
    delayMs: 15_000,
  });
  const centerTimerRef = useRef<number | null>(null);
  const restTimerRef = useRef<number | null>(null);

  const isLocalInteractionActive = useCallback(
    () => gestureActiveRef.current || Boolean(sessionRef.current?.isActive()),
    [],
  );

  const clearIdleTimers = useCallback(() => {
    if (centerTimerRef.current !== null) {
      window.clearTimeout(centerTimerRef.current);
      centerTimerRef.current = null;
    }
    if (restTimerRef.current !== null) {
      window.clearTimeout(restTimerRef.current);
      restTimerRef.current = null;
    }
  }, []);

  const applyMotionAttribute = useCallback(() => {
    const el = avatarRef.current;
    if (!el) return;
    const next = osReducedMotionRef.current || powerSaveActiveRef.current ? 'reduce' : 'full';
    if (el.getAttribute('motion') !== next) {
      el.setAttribute('motion', next);
    }
  }, []);

  const armIdleRestTimers = useCallback(() => {
    clearIdleTimers();
    const { eligible, delayMs } = idlePolicyRef.current;
    if (!eligible || osReducedMotionRef.current || powerSaveActiveRef.current) {
      return;
    }

    if (delayMs > CENTER_EASE_LEAD_MS) {
      centerTimerRef.current = window.setTimeout(() => {
        centerTimerRef.current = null;
        if (!idlePolicyRef.current.eligible || isLocalInteractionActive()) return;
        // Stop ambient eye wandering 3s early so gaze glides naturally to center before resting.
        avatarRef.current?.setIdleGaze(false);
      }, delayMs - CENTER_EASE_LEAD_MS);
    }

    restTimerRef.current = window.setTimeout(() => {
      restTimerRef.current = null;
      const el = avatarRef.current;
      if (!el || !idlePolicyRef.current.eligible || isLocalInteractionActive()) return;
      if (boopFaceStateRef.current !== 'idle') {
        armIdleRestTimers();
        return;
      }
      powerSaveActiveRef.current = true;
      applyMotionAttribute();
    }, delayMs);
  }, [applyMotionAttribute, clearIdleTimers, isLocalInteractionActive]);

  const wakeMotion = useCallback(() => {
    clearIdleTimers();
    if (powerSaveActiveRef.current) {
      powerSaveActiveRef.current = false;
      applyMotionAttribute();
      avatarRef.current?.setIdleGaze(true);
    }
    if (idlePolicyRef.current.eligible) {
      armIdleRestTimers();
    }
  }, [applyMotionAttribute, armIdleRestTimers, clearIdleTimers]);

  const setIdlePowerSavePolicy = useCallback(
    (eligible: boolean, delayMs: number) => {
      const prev = idlePolicyRef.current;
      idlePolicyRef.current = { eligible, delayMs };
      if (!eligible) {
        clearIdleTimers();
        if (powerSaveActiveRef.current) {
          powerSaveActiveRef.current = false;
          applyMotionAttribute();
        }
        return;
      }
      if (!prev.eligible || prev.delayMs !== delayMs) {
        armIdleRestTimers();
      }
    },
    [applyMotionAttribute, armIdleRestTimers, clearIdleTimers],
  );

  // Mount native <boop-face> once so its internal loop never resets on React re-renders.
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;

    const el = document.createElement('boop-face') as BoopFace;
    el.setAttribute('size', String(DEFAULT_BOOPFACE_SIZE_PX));
    el.setAttribute('view', '3d');
    el.setAttribute('auto-sleep', '0');
    // Keep sleep/wake strictly under Homie's semantic DND state machine (`useBoopFaceStateMachine`)
    // so incidental pointer/keyboard events never wake a sleeping DND companion with wide-open eyes.
    el.setAttribute('wake-on', 'manual');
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
      osReducedMotionRef.current = motionQuery.matches;
      if (motionQuery.matches) {
        clearIdleTimers();
      } else {
        armIdleRestTimers();
      }
      applyMotionAttribute();
    };
    applyMotionPref();
    motionQuery.addEventListener('change', applyMotionPref);

    const onFaceState = (ev: CustomEvent<{ state: BoopFaceState }>) => {
      boopFaceStateRef.current = ev.detail.state;
      // If a temporary physical gesture (e.g. squeeze or antenna pull) finishes while DND is still
      // enabled, drift cleanly back to sleep so the visual posture stays honest to DND.
      if (ev.detail.state === 'idle' && dndRef.current && !gestureActiveRef.current) {
        void el.sleep();
      } else if (ev.detail.state === 'idle' && idlePolicyRef.current.eligible) {
        armIdleRestTimers();
      }
    };
    const onActionState = (ev: CustomEvent<BoopFaceActionStateDetail>) => {
      const { action, phase } = ev.detail;
      if (action === 'antenna-drag' || action === 'squeeze') {
        gestureActiveRef.current = phase === 'start';
        wakeMotion();
        if (phase !== 'start' && dndRef.current && boopFaceStateRef.current === 'idle') {
          void el.sleep();
        }
      } else if (action === 'reaction' && phase === 'start') {
        wakeMotion();
      }
    };
    const onDblClick = () => {
      wakeMotion();
      onInteractRef.current({ kind: 'poke' });
    };

    let activePointerId = 1;
    let lastX = 0;
    let lastY = 0;

    const session = bindPrimaryPointerSession({
      shouldStart: (ev) => {
        const rect = el.getBoundingClientRect();
        return (
          ev.clientX >= rect.left - CHORD_HIT_PADDING_PX &&
          ev.clientX <= rect.right + CHORD_HIT_PADDING_PX &&
          ev.clientY >= rect.top - CHORD_HIT_PADDING_PX &&
          ev.clientY <= rect.bottom + CHORD_HIT_PADDING_PX
        );
      },
      onStart: (ev, source) => {
        wakeMotion();
        activePointerId = ev instanceof PointerEvent ? ev.pointerId : 1;
        lastX = ev.clientX;
        lastY = ev.clientY;
        if (source !== 'chord') return;

        // Dispatch onto `.view-3d` with `bubbles: true, composed: true` so BoopFace's 3D camera
        // antenna hit-box updater runs before bubbling to `<boop-face>`'s `_startGesture`.
        const dispatchTarget = el.shadowRoot?.querySelector('.view-3d') ?? el;
        dispatchTarget.dispatchEvent(
          new PointerEvent('pointerdown', {
            pointerId: activePointerId,
            pointerType: ev instanceof PointerEvent ? ev.pointerType || 'mouse' : 'mouse',
            isPrimary: true,
            button: 0,
            buttons: 1,
            clientX: ev.clientX,
            clientY: ev.clientY,
            bubbles: true,
            composed: true,
          }),
        );
      },
      onMove: (ev) => {
        lastX = ev.clientX;
        lastY = ev.clientY;
      },
      onEnd: (reason, ev) => {
        if (reason !== 'chord' && reason !== 'manual') return;
        const x = ev instanceof MouseEvent ? ev.clientX : lastX;
        const y = ev instanceof MouseEvent ? ev.clientY : lastY;
        try {
          if (el.hasPointerCapture(activePointerId)) {
            el.releasePointerCapture(activePointerId);
          }
        } catch {
          // Ignore if capture was already released.
        }
        el.dispatchEvent(
          new PointerEvent('pointerup', {
            pointerId: activePointerId,
            pointerType: ev instanceof PointerEvent ? ev.pointerType || 'mouse' : 'mouse',
            isPrimary: true,
            button: 0,
            buttons: 0,
            clientX: x,
            clientY: y,
            bubbles: true,
            composed: true,
          }),
        );
      },
      onTrustedPointerMove: (ev) => {
        const now = performance.now();
        wakeMotion();
        localPointerRef.current = { x: ev.clientX, y: ev.clientY, movedAt: now };
        lastX = ev.clientX;
        lastY = ev.clientY;

        // Under macOS chorded mouse state (`buttons = 16` with bit 0 clear), `boopface-petting.js`
        // bails out because `e.buttons` is truthy. Forward a non-trusted `buttons: 0` hover inside
        // the forehead stroke band so head-rubbing still works cleanly (zero loop: only trusted
        // events enter `onTrustedPointerMove`).
        if (ev.buttons !== 0 && (ev.buttons & 1) === 0) {
          const rect = el.getBoundingClientRect();
          if (rect.width > 0 && rect.height > 0) {
            const nx = (ev.clientX - rect.left) / rect.width;
            const ny = (ev.clientY - rect.top) / rect.height;
            if (nx > 0.14 && nx < 0.86 && ny > 0.04 && ny < 0.42) {
              window.dispatchEvent(
                new PointerEvent('pointermove', {
                  clientX: ev.clientX,
                  clientY: ev.clientY,
                  buttons: 0,
                }),
              );
            }
          }
        }
      },
    });
    sessionRef.current = session;

    el.addEventListener('face-state', onFaceState);
    el.addEventListener('action-state', onActionState);
    el.addEventListener('dblclick', onDblClick);

    return () => {
      clearIdleTimers();
      powerSaveActiveRef.current = false;
      session.dispose();
      sessionRef.current = null;
      el.removeEventListener('face-state', onFaceState);
      el.removeEventListener('action-state', onActionState);
      el.removeEventListener('dblclick', onDblClick);
      motionQuery.removeEventListener('change', applyMotionPref);
      gestureActiveRef.current = false;
      boopFaceStateRef.current = 'idle';
      host.replaceChildren();
      avatarRef.current = null;
    };
  }, [applyMotionAttribute, armIdleRestTimers, clearIdleTimers, wakeMotion]);

  // Sync BoopFace 188 pointer-lit material skins live.
  useEffect(() => {
    let cancelled = false;
    const targetSkin = resolveBoopFaceSkin(avatarSkin, panelSkin);
    void ensureBoopFaceSkinsLoaded().then(() => {
      if (cancelled) return;
      const el = avatarRef.current;
      if (!el) return;
      wakeMotion();
      try {
        el.setSkin(targetSkin);
      } catch {
        el.setSkin('1010');
      }
    });
    return () => {
      cancelled = true;
    };
  }, [avatarSkin, panelSkin, wakeMotion]);

  // Sync companion size (`72..160px`) live — `boopface-3d.js` scales smoothly at 60fps during
  // slider drags and debounces its crisp Retina 3D rebuild 150ms after release.
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;
    wakeMotion();
    const clamped = Math.max(
      MIN_BOOPFACE_SIZE_PX,
      Math.min(MAX_BOOPFACE_SIZE_PX, Math.round(avatarSize)),
    );
    el.setAttribute('size', String(clamped));
  }, [avatarSize, wakeMotion]);

  // Sync head roundness (`0..100`) and wake paused sleep frames if needed.
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;
    wakeMotion();
    const clamped = Math.max(0, Math.min(100, Math.round(avatarRoundness)));
    el.setHeadRoundness(clamped);
    el.setView('3d');
  }, [avatarRoundness, wakeMotion]);

  // Disable forehead petting while sleeping in DND so accidental cursor sweeps over a resting
  // companion never trigger petting and wake his eyes.
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;
    el.setPetting(!dnd);
  }, [dnd]);

  // Release `<boop-face>`'s native `press-squeeze` immediately the moment window dragging engages
  // (`lifting = true`) OR when Rust hardware polling confirms left-button release (`pressActive = false`),
  // so squishing never visually fights lifting/moving Homie across the desktop.
  useEffect(() => {
    if (pressActive || lifting) {
      wakeMotion();
    }
    if (!pressActive || lifting) {
      sessionRef.current?.reset(true);
    }
  }, [lifting, pressActive, wakeMotion]);

  return {
    hostRef,
    avatarRef,
    boopFaceStateRef,
    gestureActiveRef,
    localPointerRef,
    isLocalInteractionActive,
    wakeMotion,
    setIdlePowerSavePolicy,
  };
}
