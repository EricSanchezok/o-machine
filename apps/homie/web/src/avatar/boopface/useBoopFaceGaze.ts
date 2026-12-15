import { useEffect, useRef } from 'react';
import type { BoopFaceBridgeHandle } from '@/avatar/boopface/useBoopFaceBridge';
import { HOMIE_EVENTS, homieBridge } from '@/bridge/client';
import type { AvatarGaze, PetDockState } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';

// Reference synthetic pointer radii calibrated at `160px` (`near = 408px` in `boopface-core.js`)
// and scaled linearly by `avatarSize / 160` so 3D eye-turn reach stays ~97% across `72..160px`.
const GAZE_SYNTHETIC_REF_SIZE = 160;
const GAZE_SYNTHETIC_RADIUS_X_REF = 148;
const GAZE_SYNTHETIC_RADIUS_Y_REF = 114;
// Refresh synthetic gaze inside BoopFace's 900ms `pointerFresh` window strictly while active.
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
 * Subscribes directly to the dedicated `homie://avatar/gaze` channel (routed strictly to `pet`)
 * and runs its `380ms` synthetic keepalive timer strictly on-demand while the cursor is actively
 * hovered or tracking — dropping to **0 timers** when stationary or edge-tucked.
 */
export function useBoopFaceGaze({
  bridge,
  avatarSize,
  dock,
  dnd,
  sleepy,
  pressActive,
}: UseBoopFaceGazeOptions): void {
  const { avatarRef, localPointerRef, isLocalInteractionActive, wakeMotion } = bridge;

  const localHoverRef = useRef(false);
  const lastGazeRef = useRef<AvatarGaze>(useHomieStore.getState().avatar.gaze);
  const gazeTargetRef = useRef<{ active: boolean; dx: number; dy: number }>({
    active: false,
    dx: 0,
    dy: 0,
  });
  const keepaliveTimerRef = useRef<number | null>(null);

  const envRef = useRef({ avatarSize, dock, dnd, sleepy, pressActive });
  envRef.current = { avatarSize, dock, dnd, sleepy, pressActive };

  const stopKeepalive = () => {
    if (keepaliveTimerRef.current !== null) {
      window.clearInterval(keepaliveTimerRef.current);
      keepaliveTimerRef.current = null;
    }
  };

  const syncKeepaliveRef = useRef<() => void>(() => {});
  syncKeepaliveRef.current = () => {
    const { dnd: isDnd, sleepy: isSleepy } = envRef.current;
    const needed = !isDnd && !isSleepy && (localHoverRef.current || gazeTargetRef.current.active);
    if (!needed) {
      stopKeepalive();
      return;
    }
    if (keepaliveTimerRef.current !== null) return;

    keepaliveTimerRef.current = window.setInterval(() => {
      const el = avatarRef.current;
      const { dnd: curDnd, sleepy: curSleepy, pressActive: isPressed } = envRef.current;
      if (!el || curDnd || curSleepy) {
        stopKeepalive();
        return;
      }
      if (isPressed || isLocalInteractionActive()) return;

      if (localHoverRef.current) {
        const lp = localPointerRef.current;
        if (lp.movedAt > 0 && performance.now() - lp.movedAt < LOCAL_HOVER_IDLE_RELAX_MS) {
          el.setIdleGaze(false);
          dispatchSyntheticPointerMove(lp.x, lp.y);
          return;
        }
        localHoverRef.current = false;
        el.setIdleGaze(true);
        if (!gazeTargetRef.current.active) {
          stopKeepalive();
        }
        return;
      }

      const target = gazeTargetRef.current;
      if (!target.active) {
        stopKeepalive();
        return;
      }
      const rect = el.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;
      const scale = envRef.current.avatarSize / GAZE_SYNTHETIC_REF_SIZE;
      dispatchSyntheticPointerMove(
        rect.left + rect.width * 0.5 + target.dx * GAZE_SYNTHETIC_RADIUS_X_REF * scale,
        rect.top + rect.height * 0.5 + target.dy * GAZE_SYNTHETIC_RADIUS_Y_REF * scale,
      );
    }, GAZE_KEEPALIVE_MS);
  };

  // Apply one remote gaze + posture snapshot imperatively without touching React state.
  const applyRemoteGazeRef = useRef<
    (
      gaze: AvatarGaze,
      posture: { dock: PetDockState; dnd: boolean; sleepy: boolean; pressActive: boolean },
      emitTuckedGlance: boolean,
    ) => void
  >(() => {});
  applyRemoteGazeRef.current = (gaze, posture, emitTuckedGlance) => {
    const el = avatarRef.current;
    if (!el) return;

    const { dock: nextDock, dnd: isDnd, sleepy: isSleepy, pressActive: isPressed } = posture;
    const dockTucked = nextDock.side !== 'none' && !nextDock.peeking;
    const hasCursorGaze = Math.hypot(gaze.dx, gaze.dy) > 0.02 || gaze.isNear;

    if (isDnd || isSleepy) {
      gazeTargetRef.current = { active: false, dx: 0, dy: 0 };
      syncKeepaliveRef.current();
      return;
    }

    // While edge-docked and tucked, send at most a one-shot edge glance on tuck entry and release
    // the keepalive timer so BoopFace can enter 0fps static idle power-save cleanly.
    if (dockTucked) {
      gazeTargetRef.current = { active: false, dx: 0, dy: 0 };
      syncKeepaliveRef.current();
      if (emitTuckedGlance && !isPressed && !localHoverRef.current && !isLocalInteractionActive()) {
        wakeMotion();
        const rect = el.getBoundingClientRect();
        if (rect.width > 0 && rect.height > 0) {
          const scale = envRef.current.avatarSize / GAZE_SYNTHETIC_REF_SIZE;
          const dx = nextDock.side === 'left' ? 0.65 : -0.65;
          dispatchSyntheticPointerMove(
            rect.left + rect.width * 0.5 + dx * GAZE_SYNTHETIC_RADIUS_X_REF * scale,
            rect.top + rect.height * 0.5 - 0.1 * GAZE_SYNTHETIC_RADIUS_Y_REF * scale,
          );
        }
      }
      return;
    }

    if (!hasCursorGaze) {
      gazeTargetRef.current = { active: false, dx: 0, dy: 0 };
      if (!localHoverRef.current) {
        el.setIdleGaze(true);
      }
      syncKeepaliveRef.current();
      return;
    }

    wakeMotion();

    // Auto-clear stale `localHoverRef` if macOS WKWebView dropped `pointerleave` on a fast exit
    // from an unfocused transparent window (`> 170pt` away is strictly outside the tight stage).
    if (localHoverRef.current && !gaze.isNear && Math.hypot(gaze.dx, gaze.dy) > 0.36) {
      localHoverRef.current = false;
    }

    let dx = gaze.dx;
    let dy = gaze.dy;
    const mag = Math.hypot(dx, dy);
    if (mag > 1) {
      dx /= mag;
      dy /= mag;
    }
    gazeTargetRef.current = { active: true, dx, dy };
    el.setIdleGaze(false);
    syncKeepaliveRef.current();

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
  const prevTuckedRef = useRef(dock.side !== 'none' && !dock.peeking);
  useEffect(() => {
    const isTucked = dock.side !== 'none' && !dock.peeking;
    const justTucked = isTucked && !prevTuckedRef.current;
    prevTuckedRef.current = isTucked;
    applyRemoteGazeRef.current(lastGazeRef.current, { dock, dnd, sleepy, pressActive }, justTucked);
  }, [dock, dnd, sleepy, pressActive]);

  // Subscribe directly to dedicated `homie://avatar/gaze` events (0 Zustand churn, 0 React re-renders).
  useEffect(() => {
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void homieBridge
      .onEvent<AvatarGaze>(HOMIE_EVENTS.AVATAR_GAZE_CHANGED, (nextGaze) => {
        lastGazeRef.current = nextGaze;
        applyRemoteGazeRef.current(nextGaze, envRef.current, false);
      })
      .then((unlisten) => {
        if (disposed) {
          unlisten();
          return;
        }
        cleanup = unlisten;
      });
    return () => {
      disposed = true;
      cleanup?.();
    };
  }, []);

  // Track local hover over the tight `pet` stage with on-demand keepalive (0 timers at rest).
  useEffect(() => {
    const rootEl = document.documentElement;

    const onEnter = () => {
      localHoverRef.current = true;
      wakeMotion();
      avatarRef.current?.setIdleGaze(false);
      syncKeepaliveRef.current();
    };
    const onLeave = () => {
      localHoverRef.current = false;
      if (!gazeTargetRef.current.active) {
        avatarRef.current?.setIdleGaze(true);
      }
      syncKeepaliveRef.current();
    };
    const onTrustedMove = (ev: PointerEvent) => {
      if (!ev.isTrusted) return;
      localHoverRef.current = true;
      wakeMotion();
      avatarRef.current?.setIdleGaze(false);
      syncKeepaliveRef.current();
    };

    rootEl.addEventListener('pointerenter', onEnter);
    rootEl.addEventListener('pointerleave', onLeave);
    window.addEventListener('pointermove', onTrustedMove, true);

    return () => {
      rootEl.removeEventListener('pointerenter', onEnter);
      rootEl.removeEventListener('pointerleave', onLeave);
      window.removeEventListener('pointermove', onTrustedMove, true);
      if (keepaliveTimerRef.current !== null) {
        window.clearInterval(keepaliveTimerRef.current);
        keepaliveTimerRef.current = null;
      }
    };
  }, [avatarRef, wakeMotion]);
}
