import { LogicalPosition } from '@tauri-apps/api/dpi';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import type { PointerEvent as ReactPointerEvent } from 'react';
import { isMacOsDesktop, isTauriRuntime } from '@/bridge/client';

const INTERACTIVE_SELECTOR =
  'button, a, input, textarea, select, label, [role="button"], [role="switch"], [data-no-drag="true"]';

/**
 * Initiates smooth, zero-jump window dragging for both `panel` and `pet` surfaces.
 *
 * On macOS, `tao 0.38.0`'s `drag_window()` (`data-tauri-drag-region` / `startDragging()`)
 * constructs a synthetic `LeftMouseDown` event with global `NSEvent::mouseLocation()` when
 * `currentEvent()` is `0x15`, teleporting the window left on drag start. Tracking global
 * `screenX`/`screenY` deltas via pointer capture and applying `LogicalPosition` sidesteps
 * that upstream bug completely with zero coordinate drift across Retina/mixed-DPI displays.
 */
export function beginWindowDrag(ev: ReactPointerEvent<HTMLElement>): void {
  if (ev.button !== 0 || !isTauriRuntime()) return;

  const target = ev.target;
  if (target instanceof HTMLElement && target.closest(INTERACTIVE_SELECTOR)) {
    return;
  }

  ev.preventDefault();

  const win = getCurrentWebviewWindow();
  if (!isMacOsDesktop()) {
    void win.startDragging();
    return;
  }

  const host = ev.currentTarget;
  const pointerId = ev.pointerId;
  const originScreenX = ev.screenX;
  const originScreenY = ev.screenY;

  let active = true;
  let ready = false;
  let originWinX = 0;
  let originWinY = 0;
  let latestScreenX = originScreenX;
  let latestScreenY = originScreenY;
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
    if (!active || !ready || inFlight) return;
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
    latestScreenX = moveEv.screenX;
    latestScreenY = moveEv.screenY;
    dirty = true;
    flush();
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
