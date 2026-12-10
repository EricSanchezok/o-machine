import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { PetDragFeedback, WindowDragOutcome } from '@/bridge/generated';
import { bindPrimaryPointerSession } from '@/design/pointer';

const INTERACTIVE_SELECTOR =
  'button, a, input, textarea, select, label, [role="button"], [role="switch"], [role="slider"], [data-no-drag="true"]';

const DRAG_ACTIVATION_PX = 4;
const SHAKE_MIN_VX = 10;
const SHAKE_WINDOW_MS = 750;
const SHAKE_FLIPS_TO_DIZZY = 3;
const MAX_TILT_DEG = 13;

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
  /** Invoked during browser-preview dragging to mirror native `EVENT_WINDOW_PET_DRAG` physics. */
  onBrowserDragFeedback?: (feedback: PetDragFeedback) => void;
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

interface BrowserDragTracker {
  recordMove: (clientX: number, clientY: number) => void;
  finish: () => WindowDragOutcome;
}

function createBrowserDragTracker(
  originX: number,
  originY: number,
  onFeedback?: (feedback: PetDragFeedback) => void,
): BrowserDragTracker {
  const downAt = performance.now();
  let prevX = originX;
  let prevY = originY;
  let movedDist = 0;
  let moved = false;
  let smoothedVx = 0;
  let lastDir = 0;
  let flips = 0;
  let windowStart = downAt;
  let shook = false;

  return {
    recordMove(clientX, clientY) {
      const vx = clientX - prevX;
      const vy = clientY - prevY;
      prevX = clientX;
      prevY = clientY;
      movedDist += Math.hypot(vx, vy);
      if (!moved && Math.hypot(clientX - originX, clientY - originY) >= DRAG_ACTIVATION_PX) {
        moved = true;
      }
      if (moved) {
        smoothedVx = smoothedVx * 0.72 + vx * 0.28;
        const tiltDeg = Math.max(-MAX_TILT_DEG, Math.min(MAX_TILT_DEG, smoothedVx * 0.85));
        onFeedback?.({ lifting: true, tiltDeg, nearEdge: 'none' });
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
    },
    finish() {
      if (moved) {
        onFeedback?.({ lifting: false, tiltDeg: 0, nearEdge: 'none' });
      }
      return {
        moved,
        movedDist,
        holdMs: Math.round(performance.now() - downAt),
        shook,
      };
    },
  };
}

/**
 * Binds native 120Hz OS-cursor window dragging (and Pet click-vs-hold-vs-drag arbitration) to
 * `hostEl`, returning a cleanup function. Delegates chorded-button edge detection to
 * `bindPrimaryPointerSession`.
 */
export function bindWindowDragSurface(
  hostEl: HTMLElement,
  options?: WindowDragSurfaceOptions,
): () => void {
  let dragInFlight = false;
  let browserTracker: BrowserDragTracker | null = null;

  const session = bindPrimaryPointerSession({
    cancelOnEscape: true,
    shouldStart: (ev) => {
      if (dragInFlight) return false;
      const rect = hostEl.getBoundingClientRect();
      if (!isInsideRect(rect, ev.clientX, ev.clientY)) return false;
      if (isInteractiveAtPoint(ev.target, ev.clientX, ev.clientY)) return false;
      return !options?.shouldIgnore?.(ev.clientX, ev.clientY, ev.detail);
    },
    onStart: (ev) => {
      if (options?.preventDefault && ev.cancelable) {
        ev.preventDefault();
      }
      dragInFlight = true;
      options?.onStart?.();

      if (!isTauriRuntime()) {
        browserTracker = createBrowserDragTracker(
          ev.clientX,
          ev.clientY,
          options?.onBrowserDragFeedback,
        );
        return;
      }

      void homieBridge
        .trackWindowDrag()
        .then((outcome) => {
          dragInFlight = false;
          session.reset(false);
          options?.onEnd?.(outcome);
        })
        .catch(() => {
          dragInFlight = false;
          session.reset(false);
        });
    },
    onMove: (ev) => {
      browserTracker?.recordMove(ev.clientX, ev.clientY);
    },
    onEnd: () => {
      if (browserTracker) {
        const outcome = browserTracker.finish();
        browserTracker = null;
        dragInFlight = false;
        options?.onEnd?.(outcome);
        return;
      }
      if (dragInFlight) {
        void homieBridge.stopWindowDrag();
      }
    },
  });

  return () => {
    session.dispose();
  };
}
