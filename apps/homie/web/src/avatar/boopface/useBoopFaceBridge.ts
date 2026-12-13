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
  lastUserActivityAtRef: RefObject<number>;
  isLocalInteractionActive: () => boolean;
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
 * `face-state`/`action-state` observation, and chorded-button (`buttons & 1`) pointer bridging
 * (including forehead petting forwarding when a secondary HID button bit such as `16` is held).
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
  const lastUserActivityAtRef = useRef<number>(performance.now());
  const sessionRef = useRef<PrimaryPointerSessionHandle | null>(null);
  const onInteractRef = useRef(onInteract);
  onInteractRef.current = onInteract;

  // Mount native <boop-face> once so its internal 60fps loop never resets on React re-renders.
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
      el.setAttribute('motion', motionQuery.matches ? 'reduce' : 'full');
    };
    applyMotionPref();
    motionQuery.addEventListener('change', applyMotionPref);

    const onFaceState = (ev: CustomEvent<{ state: BoopFaceState }>) => {
      boopFaceStateRef.current = ev.detail.state;
      // If a temporary physical gesture (e.g. squeeze or antenna pull) finishes while DND is still
      // enabled, drift cleanly back to sleep so the visual posture stays honest to DND.
      if (ev.detail.state === 'idle' && dndRef.current && !gestureActiveRef.current) {
        void el.sleep();
      }
    };
    const onActionState = (ev: CustomEvent<BoopFaceActionStateDetail>) => {
      const { action, phase } = ev.detail;
      if (action === 'antenna-drag' || action === 'squeeze') {
        gestureActiveRef.current = phase === 'start';
        lastUserActivityAtRef.current = performance.now();
        if (phase !== 'start' && dndRef.current && boopFaceStateRef.current === 'idle') {
          void el.sleep();
        }
      } else if (action === 'reaction' && phase === 'start') {
        lastUserActivityAtRef.current = performance.now();
      }
    };
    const onDblClick = () => {
      lastUserActivityAtRef.current = performance.now();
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
        lastUserActivityAtRef.current = performance.now();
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
        lastUserActivityAtRef.current = now;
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
  }, []);

  // Sync BoopFace 188 pointer-lit material skins live.
  useEffect(() => {
    let cancelled = false;
    const targetSkin = resolveBoopFaceSkin(avatarSkin, panelSkin);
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
  }, [avatarSkin, panelSkin]);

  // Sync companion size (`72..160px`) live — `boopface-3d.js` scales smoothly at 60fps during
  // slider drags and debounces its crisp Retina 3D rebuild 150ms after release.
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;
    const clamped = Math.max(
      MIN_BOOPFACE_SIZE_PX,
      Math.min(MAX_BOOPFACE_SIZE_PX, Math.round(avatarSize)),
    );
    el.setAttribute('size', String(clamped));
  }, [avatarSize]);

  // Sync head roundness (`0..100`) and wake paused sleep frames if needed.
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;
    const clamped = Math.max(0, Math.min(100, Math.round(avatarRoundness)));
    el.setHeadRoundness(clamped);
    el.setView('3d');
  }, [avatarRoundness]);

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
    if (!pressActive || lifting) {
      sessionRef.current?.reset(true);
    }
  }, [lifting, pressActive]);

  const isLocalInteractionActive = useCallback(
    () => gestureActiveRef.current || Boolean(sessionRef.current?.isActive()),
    [],
  );

  return {
    hostRef,
    avatarRef,
    boopFaceStateRef,
    gestureActiveRef,
    localPointerRef,
    lastUserActivityAtRef,
    isLocalInteractionActive,
  };
}
