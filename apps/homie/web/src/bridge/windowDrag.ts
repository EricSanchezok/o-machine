import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { WindowDragOutcome } from '@/bridge/generated';

const INTERACTIVE_SELECTOR =
  'button, a, input, textarea, select, label, [role="button"], [role="switch"], [role="slider"], [data-no-drag="true"]';

const DRAG_ACTIVATION_PX = 5;
const SHAKE_MIN_VX = 10;
const SHAKE_WINDOW_MS = 750;
const SHAKE_FLIPS_TO_DIZZY = 3;

export interface WindowDragSurfaceOptions {
  /**
   * Suppress default selection behavior on initial press (true for `PanelHeader`, false for
   * `PetSurface` so BoopFace native `press-squeeze` and `dblclick` keep working naturally).
   */
  preventDefault?: boolean;
  /** Optional predicate to skip drag initiation (e.g. antenna hit or double-click 2nd tap). */
  shouldIgnore?: (clientX: number, clientY: number, detail: number) => boolean;
  /** Invoked when a primary press/drag session starts. */
  onStart?: () => void;
  /** Invoked when the primary press/drag session completes on button release. */
  onEnd?: (outcome: WindowDragOutcome) => void;
}

function isInsideRect(rect: DOMRect, x: number, y: number): boolean {
  return x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
}

function isInteractiveAtPoint(
  target: EventTarget | null,
  clientX: number,
  clientY: number,
): boolean {
  const hit =
    document.elementFromPoint(clientX, clientY) ?? (target instanceof Element ? target : null);
  return Boolean(hit?.closest(INTERACTIVE_SELECTOR));
}

/**
 * Binds native 120Hz OS-cursor window dragging (and Pet click-vs-hold-vs-drag arbitration) to
 * `hostEl`, returning a cleanup function.
 *
 * Uses rising-edge / falling-edge detection on bit 0 (`buttons & 1`) across trusted `pointerdown`,
 * chorded `pointermove`, and `mousedown` events. Per W3C Pointer Events Level 3 §10.1.3, when a
 * secondary/virtual mouse button bit is held (e.g. `buttons = 16` on macOS HID/mouse utilities),
 * subsequent left-button presses/releases fire `pointermove` (`16 -> 17 -> 16`) instead of
 * `pointerdown`/`pointerup`. Tracking the exact bit-0 edge guarantees dragging and clicking work
 * reliably forever on both normal and chorded pointers.
 */
export function bindWindowDragSurface(
  hostEl: HTMLElement,
  options?: WindowDragSurfaceOptions,
): () => void {
  let leftDown = false;
  let dragInFlight = false;
  let finishBrowserDrag: (() => void) | null = null;

  const stopActiveDrag = () => {
    leftDown = false;
    if (finishBrowserDrag) {
      const done = finishBrowserDrag;
      finishBrowserDrag = null;
      done();
      return;
    }
    if (dragInFlight) {
      void homieBridge.stopWindowDrag();
    }
  };

  const startDrag = (ev: MouseEvent) => {
    if (dragInFlight) return;
    const rect = hostEl.getBoundingClientRect();
    if (!isInsideRect(rect, ev.clientX, ev.clientY)) return;
    if (isInteractiveAtPoint(ev.target, ev.clientX, ev.clientY)) return;
    if (options?.shouldIgnore?.(ev.clientX, ev.clientY, ev.detail)) return;

    if (options?.preventDefault && ev.cancelable) {
      ev.preventDefault();
    }

    dragInFlight = true;
    options?.onStart?.();

    if (!isTauriRuntime()) {
      const { promise, finish } = startBrowserPreviewDrag(ev.clientX, ev.clientY);
      finishBrowserDrag = finish;
      void promise.then((outcome) => {
        dragInFlight = false;
        leftDown = false;
        finishBrowserDrag = null;
        options?.onEnd?.(outcome);
      });
      return;
    }

    void homieBridge
      .trackWindowDrag()
      .then((outcome) => {
        dragInFlight = false;
        leftDown = false;
        options?.onEnd?.(outcome);
      })
      .catch(() => {
        dragInFlight = false;
        leftDown = false;
      });
  };

  const onPointerDown = (ev: PointerEvent) => {
    if (!ev.isTrusted || ev.button !== 0) return;
    if (leftDown) return;
    leftDown = true;
    startDrag(ev);
  };

  const onMouseDown = (ev: MouseEvent) => {
    if (!ev.isTrusted || ev.button !== 0) return;
    if (leftDown) return;
    leftDown = true;
    startDrag(ev);
  };

  const onPointerMove = (ev: PointerEvent) => {
    if (!ev.isTrusted) return;
    const leftNow = (ev.buttons & 1) !== 0;
    if (!leftDown && leftNow) {
      // Chorded left-button press (`buttons: 16 -> 17` while another button bit is held).
      leftDown = true;
      startDrag(ev);
    } else if (leftDown && !leftNow) {
      // Chorded left-button release (`buttons: 17 -> 16` while another button bit is held).
      stopActiveDrag();
    }
  };

  const onRelease = (ev: Event) => {
    if (!ev.isTrusted) return;
    if (ev instanceof MouseEvent && ev.type !== 'pointercancel' && (ev.buttons & 1) !== 0) {
      return;
    }
    if (leftDown || dragInFlight) {
      stopActiveDrag();
    }
  };

  const onKeyDown = (ev: KeyboardEvent) => {
    if (ev.key === 'Escape' && (leftDown || dragInFlight)) {
      stopActiveDrag();
    }
  };

  window.addEventListener('pointerdown', onPointerDown, true);
  window.addEventListener('mousedown', onMouseDown, true);
  window.addEventListener('pointermove', onPointerMove, true);
  window.addEventListener('pointerup', onRelease, true);
  window.addEventListener('mouseup', onRelease, true);
  window.addEventListener('pointercancel', onRelease, true);
  window.addEventListener('keydown', onKeyDown, true);

  return () => {
    stopActiveDrag();
    window.removeEventListener('pointerdown', onPointerDown, true);
    window.removeEventListener('mousedown', onMouseDown, true);
    window.removeEventListener('pointermove', onPointerMove, true);
    window.removeEventListener('pointerup', onRelease, true);
    window.removeEventListener('mouseup', onRelease, true);
    window.removeEventListener('pointercancel', onRelease, true);
    window.removeEventListener('keydown', onKeyDown, true);
  };
}

function startBrowserPreviewDrag(
  originX: number,
  originY: number,
): { promise: Promise<WindowDragOutcome>; finish: () => void } {
  const downAt = performance.now();
  let finishRef: () => void = () => {};

  const promise = new Promise<WindowDragOutcome>((resolve) => {
    let active = true;
    let prevX = originX;
    let prevY = originY;
    let movedDist = 0;
    let moved = false;
    let lastDir = 0;
    let flips = 0;
    let windowStart = downAt;
    let shook = false;

    const onMove = (moveEv: PointerEvent) => {
      if (!active || !moveEv.isTrusted) return;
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
      if (!active) return;
      active = false;
      window.removeEventListener('pointermove', onMove, true);
      resolve({
        moved,
        movedDist,
        holdMs: Math.round(performance.now() - downAt),
        shook,
      });
    };

    finishRef = finish;
    window.addEventListener('pointermove', onMove, true);
  });

  return { promise, finish: finishRef };
}
