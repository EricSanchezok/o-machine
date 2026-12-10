import { LogicalPosition } from '@tauri-apps/api/dpi';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import type { PointerEvent as ReactPointerEvent } from 'react';
import { isMacOsDesktop, isTauriRuntime } from '@/bridge/client';

const INTERACTIVE_SELECTOR =
  'button, a, input, textarea, select, label, [role="button"], [role="switch"], [data-no-drag="true"]';

const DRAG_ACTIVATION_PX = 4;

export interface WindowDragCallbacks {
  onDragStart?: () => void;
  onDragMove?: (vx: number, vy: number, movedDist: number) => void;
  onDragEnd?: (movedDist: number) => void;
}

/**
 * Initiates smooth, zero-jump window dragging for both `panel` and `pet` surfaces.
 *
 * On macOS, `tao 0.38.0`'s `drag_window()` (`data-tauri-drag-region` / `startDragging()`)
 * constructs a synthetic `LeftMouseDown` event with global `NSEvent::mouseLocation()` when
 * `currentEvent()` is `0x15`, teleporting the window left on drag start. Tracking global
 * `screenX`/`screenY` deltas via pointer capture and applying `LogicalPosition` sidesteps
 * that upstream bug completely with zero coordinate drift across Retina/mixed-DPI displays,
 * while also streaming live `(vx, vy)` velocity into the Capybara scarf physics.
 */
export function beginWindowDrag(
  ev: ReactPointerEvent<HTMLElement>,
  callbacks?: WindowDragCallbacks,
): void {
  if (ev.button !== 0) return;

  const target = ev.target;
  if (target instanceof HTMLElement && target.closest(INTERACTIVE_SELECTOR)) {
    return;
  }

  const host = ev.currentTarget;
  const pointerId = ev.pointerId;
  const originScreenX = ev.screenX;
  const originScreenY = ev.screenY;

  if (!isTauriRuntime()) {
    // Allow lightweight drag-velocity & click-vs-drag testing in browser preview.
    if (!callbacks) return;
    let active = true;
    let prevX = originScreenX;
    let prevY = originScreenY;
    let movedDist = 0;

    const onMove = (moveEv: PointerEvent) => {
      if (!active || moveEv.pointerId !== pointerId) return;
      const vx = moveEv.screenX - prevX;
      const vy = moveEv.screenY - prevY;
      movedDist += Math.hypot(vx, vy);
      prevX = moveEv.screenX;
      prevY = moveEv.screenY;
      callbacks.onDragMove?.(vx, vy, movedDist);
    };

    const finish = () => {
      if (!active) return;
      active = false;
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', finish);
      window.removeEventListener('pointercancel', finish);
      callbacks.onDragEnd?.(movedDist);
    };

    callbacks.onDragStart?.();
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', finish);
    window.addEventListener('pointercancel', finish);
    return;
  }

  ev.preventDefault();

  const win = getCurrentWebviewWindow();
  if (!isMacOsDesktop()) {
    if (!callbacks) {
      void win.startDragging();
      return;
    }
    let active = true;
    let movedDist = 0;
    let nativeStarted = false;

    const onMove = (moveEv: PointerEvent) => {
      if (!active || moveEv.pointerId !== pointerId) return;
      movedDist = Math.hypot(moveEv.screenX - originScreenX, moveEv.screenY - originScreenY);
      if (!nativeStarted && movedDist >= DRAG_ACTIVATION_PX) {
        nativeStarted = true;
        callbacks.onDragStart?.();
        void win.startDragging();
      }
    };

    const finish = () => {
      if (!active) return;
      active = false;
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', finish);
      window.removeEventListener('pointercancel', finish);
      callbacks.onDragEnd?.(movedDist);
    };

    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', finish);
    window.addEventListener('pointercancel', finish);
    return;
  }

  let active = true;
  let ready = false;
  let started = false;
  let originWinX = 0;
  let originWinY = 0;
  let prevScreenX = originScreenX;
  let prevScreenY = originScreenY;
  let latestScreenX = originScreenX;
  let latestScreenY = originScreenY;
  let movedDist = 0;
  let lastSentX = Number.NaN;
  let lastSentY = Number.NaN;
  let inFlight = false;
  let dirty = false;

  try {
    host.setPointerCapture(pointerId);
  } catch {
    // Non-fatal if pointer capture is rejected by the element.
  }

  const flush = () => {
    if (!active || !ready || !started || inFlight) return;
    const nextX = Math.round(originWinX + (latestScreenX - originScreenX));
    const nextY = Math.round(originWinY + (latestScreenY - originScreenY));
    if (nextX === lastSentX && nextY === lastSentY) return;
    inFlight = true;
    dirty = false;
    lastSentX = nextX;
    lastSentY = nextY;
    void win.setPosition(new LogicalPosition(nextX, nextY)).finally(() => {
      inFlight = false;
      if (dirty && active) flush();
    });
  };

  const onMove = (moveEv: PointerEvent) => {
    if (!active || moveEv.pointerId !== pointerId) return;
    const vx = moveEv.screenX - prevScreenX;
    const vy = moveEv.screenY - prevScreenY;
    prevScreenX = moveEv.screenX;
    prevScreenY = moveEv.screenY;
    latestScreenX = moveEv.screenX;
    latestScreenY = moveEv.screenY;
    movedDist += Math.hypot(vx, vy);

    if (!started && movedDist >= DRAG_ACTIVATION_PX) {
      started = true;
      callbacks?.onDragStart?.();
    }
    if (started) {
      callbacks?.onDragMove?.(vx, vy, movedDist);
      dirty = true;
      flush();
    }
  };

  const cleanup = () => {
    if (!active) return;
    active = false;
    window.removeEventListener('pointermove', onMove);
    window.removeEventListener('pointerup', cleanup);
    window.removeEventListener('pointercancel', cleanup);
    host.removeEventListener('lostpointercapture', cleanup);
    try {
      if (host.hasPointerCapture(pointerId)) {
        host.releasePointerCapture(pointerId);
      }
    } catch {
      // Already released.
    }
    callbacks?.onDragEnd?.(movedDist);
  };

  window.addEventListener('pointermove', onMove);
  window.addEventListener('pointerup', cleanup);
  window.addEventListener('pointercancel', cleanup);
  host.addEventListener('lostpointercapture', cleanup);

  void Promise.all([win.outerPosition(), win.scaleFactor()])
    .then(([pos, scale]) => {
      if (!active) return;
      const safeScale = scale > 0 ? scale : 1;
      originWinX = pos.x / safeScale;
      originWinY = pos.y / safeScale;
      ready = true;
      if (dirty) flush();
    })
    .catch(() => {
      cleanup();
    });
}
