import type { PointerEvent as ReactPointerEvent } from 'react';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { WindowDragOutcome } from '@/bridge/generated';

const INTERACTIVE_SELECTOR =
  'button, a, input, textarea, select, label, [role="button"], [role="switch"], [data-no-drag="true"]';

const DRAG_ACTIVATION_PX = 5;
const SHAKE_MIN_VX = 10;
const SHAKE_WINDOW_MS = 750;
const SHAKE_FLIPS_TO_DIZZY = 3;

export interface WindowDragOptions {
  /**
   * Suppress default pointerdown selection/gesture behavior (enabled for pure drag chrome like
   * `PanelHeader`; disabled on `PetSurface` so BoopFace's native `press-squeeze` and `dblclick`
   * continue to work naturally).
   */
  preventDefault?: boolean;
}

/**
 * Initiates native 120Hz OS-cursor window dragging (and Pet click-vs-hold-vs-drag arbitration)
 * via Rust (`homie_window_track_drag`).
 *
 * By tracking desktop cursor positions and hardware button release state directly in Rust,
 * dragging completely sidesteps both `tao 0.38.0`'s macOS `drag_window()` teleport bug and
 * WebKit `WKWebView` `setPointerCapture` / `PointerEvent.screenX` quirks across both `panel`
 * and `pet` windows.
 *
 * Returns `null` if the pointer event was ignored (non-primary button or interactive child);
 * otherwise resolves with the completed `WindowDragOutcome` on mouse button release.
 */
export function beginWindowDrag(
  ev: ReactPointerEvent<HTMLElement>,
  options?: WindowDragOptions,
): Promise<WindowDragOutcome> | null {
  if (ev.button !== 0) return null;

  // Match `Element` (not just `HTMLElement`) so clicking an `<svg>` or `<path>` inside a `<button>`
  // is always recognized as an interactive control and never starts a window drag.
  const target = ev.target;
  if (target instanceof Element && target.closest(INTERACTIVE_SELECTOR)) {
    return null;
  }

  if (options?.preventDefault) {
    ev.preventDefault();
  }

  if (!isTauriRuntime()) {
    return trackBrowserPreviewDrag(ev);
  }

  let finished = false;
  const stop = () => {
    if (finished) return;
    finished = true;
    detach();
    void homieBridge.stopWindowDrag();
  };
  const onPointerMove = (moveEv: PointerEvent) => {
    if ((moveEv.buttons & 1) === 0) stop();
  };
  const onMouseMove = (moveEv: MouseEvent) => {
    if ((moveEv.buttons & 1) === 0) stop();
  };
  const onKeyDown = (keyEv: KeyboardEvent) => {
    if (keyEv.key === 'Escape') stop();
  };

  const detach = () => {
    window.removeEventListener('pointerup', stop, true);
    window.removeEventListener('mouseup', stop, true);
    window.removeEventListener('pointercancel', stop, true);
    window.removeEventListener('pointermove', onPointerMove, true);
    window.removeEventListener('mousemove', onMouseMove, true);
    window.removeEventListener('blur', stop);
    window.removeEventListener('keydown', onKeyDown, true);
  };

  // Capture-phase window listeners act as a cross-platform belt-and-suspenders release signal
  // alongside Rust's native macOS `NSEvent::pressedMouseButtons()` hardware polling.
  window.addEventListener('pointerup', stop, true);
  window.addEventListener('mouseup', stop, true);
  window.addEventListener('pointercancel', stop, true);
  window.addEventListener('pointermove', onPointerMove, true);
  window.addEventListener('mousemove', onMouseMove, true);
  window.addEventListener('blur', stop);
  window.addEventListener('keydown', onKeyDown, true);

  return homieBridge.trackWindowDrag().finally(() => {
    finished = true;
    detach();
  });
}

function trackBrowserPreviewDrag(ev: ReactPointerEvent<HTMLElement>): Promise<WindowDragOutcome> {
  const originX = ev.clientX;
  const originY = ev.clientY;
  const downAt = performance.now();

  return new Promise<WindowDragOutcome>((resolve) => {
    let prevX = originX;
    let prevY = originY;
    let movedDist = 0;
    let moved = false;
    let lastDir = 0;
    let flips = 0;
    let windowStart = downAt;
    let shook = false;

    const onMove = (moveEv: PointerEvent) => {
      const vx = moveEv.clientX - prevX;
      const vy = moveEv.clientY - prevY;
      prevX = moveEv.clientX;
      prevY = moveEv.clientY;
      movedDist += Math.hypot(vx, vy);
      if (
        !moved &&
        Math.hypot(moveEv.clientX - originX, moveEv.clientY - originY) >= DRAG_ACTIVATION_PX
      ) {
        moved = true;
      }
      if (moved && !shook && Math.abs(vx) >= SHAKE_MIN_VX) {
        const now = performance.now();
        const dir = vx > 0 ? 1 : -1;
        if (now - windowStart > SHAKE_WINDOW_MS) {
          windowStart = now;
          flips = 0;
          lastDir = dir;
        } else if (lastDir !== 0 && dir !== lastDir) {
          flips += 1;
          if (flips >= SHAKE_FLIPS_TO_DIZZY) shook = true;
          lastDir = dir;
        } else {
          lastDir = dir;
        }
      }
    };

    const finish = () => {
      window.removeEventListener('pointermove', onMove, true);
      window.removeEventListener('pointerup', finish, true);
      window.removeEventListener('mouseup', finish, true);
      window.removeEventListener('pointercancel', finish, true);
      resolve({
        moved,
        movedDist,
        holdMs: Math.round(performance.now() - downAt),
        shook,
      });
    };

    window.addEventListener('pointermove', onMove, true);
    window.addEventListener('pointerup', finish, true);
    window.addEventListener('mouseup', finish, true);
    window.addEventListener('pointercancel', finish, true);
  });
}
