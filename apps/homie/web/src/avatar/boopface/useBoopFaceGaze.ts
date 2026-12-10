import { type RefObject, useEffect, useRef } from 'react';
import type { BoopFaceBridgeHandle } from '@/avatar/boopface/useBoopFaceBridge';
import type { AvatarGaze, PetDockState } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';

// Reference synthetic pointer radii calibrated at `160px` (`near = 408px` in `boopface-core.js`)
// and scaled linearly by `avatarSize / 160` so 3D eye-turn reach stays ~97% across `72..160px`.
const GAZE_SYNTHETIC_REF_SIZE = 160;
const GAZE_SYNTHETIC_RADIUS_X_REF = 148;
const GAZE_SYNTHETIC_RADIUS_Y_REF = 114;
// Refresh synthetic gaze well inside BoopFace's 900ms `pointerFresh` window so steady holds or
// motion outside `GAZE_RADIUS_PT` never snap eyes back to center.
const GAZE_KEEPALIVE_MS = 380;
const LOCAL_HOVER_IDLE_RELAX_MS = 6_000;

function dispatchSyntheticPointerMove(clientX: number, clientY: number): void {
  window.dispatchEvent(new PointerEvent('pointermove', { clientX, clientY }));
}

export interface UseBoopFaceGazeOptions {
  bridge: BoopFaceBridgeHandle;
  avatarSize: number;
  dock: PetDockState;
  dnd: boolean;
  sleepy: boolean;
  pressActive: boolean;
}

/**
 * Imperative 0-rerender global + local cursor gaze controller for `<boop-face>`.
 *
 * Subscribes directly to `useHomieStore.subscribe` for 20Hz `avatar.gaze` changes so `PetSurface`
 * and `PetBubble` experience zero React re-renders during cursor movement, and listens on
 * `document.documentElement` so hovering the top `240×62` bubble slot stays locked just as
 * steadily as hovering the lower `240×198` stage.
 */
export function useBoopFaceGaze({
  bridge,
  avatarSize,
  dock,
  dnd,
  sleepy,
  pressActive,
}: UseBoopFaceGazeOptions): RefObject<boolean> {
  const { avatarRef, localPointerRef, lastUserActivityAtRef, isLocalInteractionActive } = bridge;

  const localHoverRef = useRef(false);
  const remoteGazeActiveRef = useRef(false);
  const gazeTargetRef = useRef<{ active: boolean; dx: number; dy: number }>({
    active: false,
    dx: 0,
    dy: 0,
  });

  const envRef = useRef({ avatarSize, dock, dnd, sleepy, pressActive });
  envRef.current = { avatarSize, dock, dnd, sleepy, pressActive };

  // Apply one remote gaze + posture snapshot imperatively without touching React state.
  const applyRemoteGazeRef = useRef<
    (
      gaze: AvatarGaze,
      posture: { dock: PetDockState; dnd: boolean; sleepy: boolean; pressActive: boolean },
    ) => void
  >(() => {});
  applyRemoteGazeRef.current = (gaze, posture) => {
    const el = avatarRef.current;
    if (!el) return;

    const { dock: nextDock, dnd: isDnd, sleepy: isSleepy, pressActive: isPressed } = posture;
    const dockTucked = nextDock.side !== 'none' && !nextDock.peeking;
    const hasRemoteGaze = dockTucked || Math.hypot(gaze.dx, gaze.dy) > 0.02 || gaze.isNear;

    if (isDnd || isSleepy) {
      gazeTargetRef.current = { active: false, dx: 0, dy: 0 };
      remoteGazeActiveRef.current = false;
      return;
    }

    if (!hasRemoteGaze) {
      gazeTargetRef.current = { active: false, dx: 0, dy: 0 };
      remoteGazeActiveRef.current = false;
      if (!localHoverRef.current) {
        el.setIdleGaze(true);
      }
      return;
    }

    lastUserActivityAtRef.current = performance.now();

    // Auto-clear stale `localHoverRef` if macOS WKWebView dropped `pointerleave` on a fast exit
    // from an unfocused transparent window (`> 170pt` away is strictly outside the 240×260 stage).
    if (localHoverRef.current && !gaze.isNear && Math.hypot(gaze.dx, gaze.dy) > 0.36) {
      localHoverRef.current = false;
    }

    let dx = dockTucked ? (nextDock.side === 'left' ? 0.65 : -0.65) : gaze.dx;
    let dy = dockTucked ? -0.1 : gaze.dy;
    const mag = Math.hypot(dx, dy);
    if (mag > 1) {
      dx /= mag;
      dy /= mag;
    }
    gazeTargetRef.current = { active: true, dx, dy };
    remoteGazeActiveRef.current = true;
    el.setIdleGaze(false);

    if (isPressed || localHoverRef.current || isLocalInteractionActive()) {
      return;
    }

    const rect = el.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    const scale = envRef.current.avatarSize / GAZE_SYNTHETIC_REF_SIZE;
    dispatchSyntheticPointerMove(
      rect.left + rect.width * 0.5 + dx * GAZE_SYNTHETIC_RADIUS_X_REF * scale,
      rect.top + rect.height * 0.5 + dy * GAZE_SYNTHETIC_RADIUS_Y_REF * scale,
    );
  };

  // Re-evaluate whenever low-frequency posture props (`dock`, `dnd`, `sleepy`, `pressActive`) change.
  useEffect(() => {
    applyRemoteGazeRef.current(useHomieStore.getState().avatar.gaze, {
      dock,
      dnd,
      sleepy,
      pressActive,
    });
  }, [dock, dnd, sleepy, pressActive]);

  // Subscribe imperatively to 20Hz Zustand `avatar.gaze` changes (0 React re-renders).
  useEffect(() => {
    let prevGaze = useHomieStore.getState().avatar.gaze;
    let prevDock = useHomieStore.getState().avatar.dock;
    const unsubscribe = useHomieStore.subscribe((state) => {
      const nextGaze = state.avatar.gaze;
      const nextDock = state.avatar.dock;
      if (nextGaze === prevGaze && nextDock === prevDock) return;
      prevGaze = nextGaze;
      prevDock = nextDock;
      applyRemoteGazeRef.current(nextGaze, { ...envRef.current, dock: nextDock });
    });
    return unsubscribe;
  }, []);

  // Track full-window (`240×260`) local hover including the top `62px` bubble slot + 380ms
  // keep-alive heartbeat covering BoopFace's 900ms `pointerFresh` timeout.
  useEffect(() => {
    const rootEl = document.documentElement;

    const onEnter = () => {
      localHoverRef.current = true;
      avatarRef.current?.setIdleGaze(false);
    };
    const onLeave = () => {
      localHoverRef.current = false;
      if (!gazeTargetRef.current.active) {
        avatarRef.current?.setIdleGaze(true);
      }
    };
    const onTrustedMove = (ev: PointerEvent) => {
      if (!ev.isTrusted) return;
      localHoverRef.current = true;
      avatarRef.current?.setIdleGaze(false);
    };

    rootEl.addEventListener('pointerenter', onEnter);
    rootEl.addEventListener('pointerleave', onLeave);
    window.addEventListener('pointermove', onTrustedMove, true);

    const timer = window.setInterval(() => {
      const el = avatarRef.current;
      const { dnd: isDnd, sleepy: isSleepy, pressActive: isPressed } = envRef.current;
      if (!el || isDnd || isSleepy) return;
      if (isPressed || isLocalInteractionActive()) return;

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
      const scale = envRef.current.avatarSize / GAZE_SYNTHETIC_REF_SIZE;
      dispatchSyntheticPointerMove(
        rect.left + rect.width * 0.5 + target.dx * GAZE_SYNTHETIC_RADIUS_X_REF * scale,
        rect.top + rect.height * 0.5 + target.dy * GAZE_SYNTHETIC_RADIUS_Y_REF * scale,
      );
    }, GAZE_KEEPALIVE_MS);

    return () => {
      rootEl.removeEventListener('pointerenter', onEnter);
      rootEl.removeEventListener('pointerleave', onLeave);
      window.removeEventListener('pointermove', onTrustedMove, true);
      window.clearInterval(timer);
    };
  }, [avatarRef, isLocalInteractionActive, localPointerRef]);

  return remoteGazeActiveRef;
}
