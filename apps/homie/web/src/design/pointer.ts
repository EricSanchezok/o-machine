export type PrimaryPointerStartSource = 'pointerdown' | 'mousedown' | 'chord';

export type PrimaryPointerEndReason =
  | 'pointerup'
  | 'mouseup'
  | 'pointercancel'
  | 'chord'
  | 'blur'
  | 'escape'
  | 'manual';

export interface PrimaryPointerSessionOptions {
  /** Predicate deciding whether a primary press at `ev` should start a tracked session. */
  shouldStart: (ev: MouseEvent) => boolean;
  /** Fired once when a primary press session begins. */
  onStart: (ev: MouseEvent, source: PrimaryPointerStartSource) => void;
  /** Fired continuously on trusted `pointermove`/`mousemove` while a session is active. */
  onMove?: (ev: MouseEvent) => void;
  /** Fired once when the active session finishes or is cancelled. */
  onEnd?: (reason: PrimaryPointerEndReason, ev: Event | null) => void;
  /** Optional observer invoked on every trusted `pointermove` regardless of active state. */
  onTrustedPointerMove?: (ev: PointerEvent) => void;
  /** Cancel an active session on window blur (e.g. slider drag). */
  cancelOnBlur?: boolean;
  /** Cancel an active session when the user presses Escape (e.g. window drag). */
  cancelOnEscape?: boolean;
}

export interface PrimaryPointerSessionHandle {
  /** Returns `true` while a started session is currently active. */
  isActive: () => boolean;
  /** Resets latched button state; optionally emits `onEnd('manual', null)` if active. */
  reset: (notifyEnd?: boolean) => void;
  /** Detaches all global listeners and cleans up any active session. */
  dispose: () => void;
}

/**
 * Single authoritative primary-button pointer tracker shared across `windowDrag`, `Slider`,
 * and `BoopFace` gesture bridging.
 *
 * Per W3C Pointer Events Level 3 §10.1.3 (Chorded Buttons), when a secondary/virtual mouse
 * button bit stays asserted on macOS (e.g. `buttons = 16`), WKWebView suppresses `pointerdown`
 * and `pointerup` and instead reports left-button edges as `pointermove` transitions
 * (`buttons: 16 -> 17 -> 16`). Tracking bit 0 (`buttons & 1`) alongside standard pointer/mouse
 * events keeps every drag and gesture smooth on both normal and chorded pointers.
 */
export function bindPrimaryPointerSession(
  options: PrimaryPointerSessionOptions,
): PrimaryPointerSessionHandle {
  let leftDown = false;
  let active = false;

  const endSession = (reason: PrimaryPointerEndReason, ev: Event | null) => {
    leftDown = false;
    if (!active) return;
    active = false;
    options.onEnd?.(reason, ev);
  };

  const tryStart = (ev: MouseEvent, source: PrimaryPointerStartSource) => {
    if (active) return;
    if (!options.shouldStart(ev)) return;
    active = true;
    options.onStart(ev, source);
  };

  const onPointerDown = (ev: PointerEvent) => {
    if (!ev.isTrusted || ev.button !== 0) return;
    if (leftDown) return;
    leftDown = true;
    tryStart(ev, 'pointerdown');
  };

  const onMouseDown = (ev: MouseEvent) => {
    if (!ev.isTrusted || ev.button !== 0) return;
    if (leftDown) return;
    leftDown = true;
    tryStart(ev, 'mousedown');
  };

  const onPointerMove = (ev: PointerEvent) => {
    if (!ev.isTrusted) return;
    options.onTrustedPointerMove?.(ev);
    const leftNow = (ev.buttons & 1) !== 0;
    if (!leftDown && leftNow) {
      leftDown = true;
      tryStart(ev, 'chord');
    } else if (active) {
      if (!leftNow) {
        endSession('chord', ev);
      } else {
        options.onMove?.(ev);
      }
    } else if (leftDown && !leftNow) {
      leftDown = false;
    }
  };

  const onMouseMove = (ev: MouseEvent) => {
    if (!ev.isTrusted || !active) return;
    if ((ev.buttons & 1) === 0) {
      endSession('chord', ev);
      return;
    }
    options.onMove?.(ev);
  };

  const onRelease = (ev: Event) => {
    if (!ev.isTrusted) return;
    if (ev instanceof MouseEvent && ev.type !== 'pointercancel' && (ev.buttons & 1) !== 0) {
      return;
    }
    const reason: PrimaryPointerEndReason =
      ev.type === 'pointercancel'
        ? 'pointercancel'
        : ev.type === 'mouseup'
          ? 'mouseup'
          : 'pointerup';
    endSession(reason, ev);
  };

  const onPointerLeave = (ev: PointerEvent) => {
    if (!ev.isTrusted) return;
    if ((ev.buttons & 1) === 0) {
      endSession('chord', ev);
    }
  };

  const onBlur = () => {
    if (options.cancelOnBlur) {
      endSession('blur', null);
    } else {
      leftDown = false;
    }
  };

  const onKeyDown = (ev: KeyboardEvent) => {
    if (options.cancelOnEscape && ev.key === 'Escape' && (leftDown || active)) {
      endSession('escape', ev);
    }
  };

  window.addEventListener('pointerdown', onPointerDown, true);
  window.addEventListener('mousedown', onMouseDown, true);
  window.addEventListener('pointermove', onPointerMove, true);
  window.addEventListener('mousemove', onMouseMove, true);
  window.addEventListener('pointerup', onRelease, true);
  window.addEventListener('mouseup', onRelease, true);
  window.addEventListener('pointercancel', onRelease, true);
  document.documentElement.addEventListener('pointerleave', onPointerLeave, true);
  window.addEventListener('blur', onBlur);
  if (options.cancelOnEscape) {
    window.addEventListener('keydown', onKeyDown, true);
  }

  return {
    isActive: () => active,
    reset: (notifyEnd = false) => {
      leftDown = false;
      if (!active) return;
      active = false;
      if (notifyEnd) {
        options.onEnd?.('manual', null);
      }
    },
    dispose: () => {
      endSession('manual', null);
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('mousedown', onMouseDown, true);
      window.removeEventListener('pointermove', onPointerMove, true);
      window.removeEventListener('mousemove', onMouseMove, true);
      window.removeEventListener('pointerup', onRelease, true);
      window.removeEventListener('mouseup', onRelease, true);
      window.removeEventListener('pointercancel', onRelease, true);
      document.documentElement.removeEventListener('pointerleave', onPointerLeave, true);
      window.removeEventListener('blur', onBlur);
      if (options.cancelOnEscape) {
        window.removeEventListener('keydown', onKeyDown, true);
      }
    },
  };
}
