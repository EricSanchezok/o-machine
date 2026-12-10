import { type KeyboardEvent, useCallback, useEffect, useRef, useState } from 'react';
import { cn } from '@/design/cn';

export interface SliderProps {
  value: number;
  min?: number;
  max?: number;
  step?: number;
  label: string;
  disabled?: boolean;
  onChange: (value: number) => void;
  onCommit?: (value: number) => void;
  className?: string;
}

function clamp(v: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, v));
}

function snapValue(raw: number, min: number, max: number, step: number): number {
  const stepped = Math.round((raw - min) / step) * step + min;
  return clamp(stepped, min, max);
}

/**
 * Borderless tactile horizontal slider matching Homie's soft-solid `Switch` language.
 *
 * Uses rising/falling-edge detection on bit 0 (`buttons & 1`) across `pointerdown`, `mousedown`,
 * and chorded `pointermove` events so dragging works smoothly in WKWebView even when a macOS
 * secondary/virtual HID button bit (e.g. `buttons = 16`) is held.
 */
export function Slider({
  value,
  min = 0,
  max = 100,
  step = 1,
  label,
  disabled = false,
  onChange,
  onCommit,
  className,
}: SliderProps) {
  const hitRef = useRef<HTMLDivElement | null>(null);
  const trackRef = useRef<HTMLDivElement | null>(null);
  const [dragging, setDragging] = useState(false);

  const latestRef = useRef({
    value,
    min,
    max,
    step,
    disabled,
    onChange,
    onCommit,
  });
  latestRef.current = { value, min, max, step, disabled, onChange, onCommit };

  const computeFromClientX = useCallback((clientX: number): number => {
    const track = trackRef.current ?? hitRef.current;
    const { min: lo, max: hi, step: st, value: fallback } = latestRef.current;
    if (!track) return fallback;
    const rect = track.getBoundingClientRect();
    if (rect.width <= 0) return fallback;
    const ratio = clamp((clientX - rect.left) / rect.width, 0, 1);
    return snapValue(lo + ratio * (hi - lo), lo, hi, st);
  }, []);

  useEffect(() => {
    let leftDown = false;
    let activeDrag = false;
    let lastDraggedValue = latestRef.current.value;

    const isHitPoint = (clientX: number, clientY: number): boolean => {
      const hitEl = hitRef.current;
      if (!hitEl || latestRef.current.disabled) return false;
      const rect = hitEl.getBoundingClientRect();
      if (
        clientX < rect.left ||
        clientX > rect.right ||
        clientY < rect.top ||
        clientY > rect.bottom
      ) {
        return false;
      }
      const topEl = document.elementFromPoint(clientX, clientY);
      return topEl === null || hitEl.contains(topEl);
    };

    const emitValue = (clientX: number) => {
      const next = computeFromClientX(clientX);
      if (next !== lastDraggedValue) {
        lastDraggedValue = next;
        latestRef.current.onChange(next);
      }
    };

    const startDrag = (ev: MouseEvent) => {
      if (activeDrag || !isHitPoint(ev.clientX, ev.clientY)) return;
      if (ev.cancelable) ev.preventDefault();
      activeDrag = true;
      setDragging(true);
      lastDraggedValue = computeFromClientX(ev.clientX);
      latestRef.current.onChange(lastDraggedValue);
    };

    const endDrag = () => {
      if (!activeDrag) return;
      activeDrag = false;
      setDragging(false);
      latestRef.current.onCommit?.(lastDraggedValue);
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
        leftDown = true;
        startDrag(ev);
      } else if (activeDrag) {
        if (!leftNow) {
          leftDown = false;
          endDrag();
        } else {
          emitValue(ev.clientX);
        }
      } else if (leftDown && !leftNow) {
        leftDown = false;
      }
    };

    const onMouseMove = (ev: MouseEvent) => {
      if (!ev.isTrusted || !activeDrag) return;
      if ((ev.buttons & 1) === 0) {
        leftDown = false;
        endDrag();
        return;
      }
      emitValue(ev.clientX);
    };

    const onRelease = (ev: Event) => {
      if (!ev.isTrusted) return;
      if (ev instanceof MouseEvent && ev.type !== 'pointercancel' && (ev.buttons & 1) !== 0) {
        return;
      }
      leftDown = false;
      endDrag();
    };

    const onBlur = () => {
      leftDown = false;
      endDrag();
    };

    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('mousedown', onMouseDown, true);
    window.addEventListener('pointermove', onPointerMove, true);
    window.addEventListener('mousemove', onMouseMove, true);
    window.addEventListener('pointerup', onRelease, true);
    window.addEventListener('mouseup', onRelease, true);
    window.addEventListener('pointercancel', onRelease, true);
    window.addEventListener('blur', onBlur);

    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('mousedown', onMouseDown, true);
      window.removeEventListener('pointermove', onPointerMove, true);
      window.removeEventListener('mousemove', onMouseMove, true);
      window.removeEventListener('pointerup', onRelease, true);
      window.removeEventListener('mouseup', onRelease, true);
      window.removeEventListener('pointercancel', onRelease, true);
      window.removeEventListener('blur', onBlur);
    };
  }, [computeFromClientX]);

  function handleKeyDown(ev: KeyboardEvent<HTMLDivElement>) {
    if (disabled) return;
    let next: number | null = null;
    if (ev.key === 'ArrowLeft' || ev.key === 'ArrowDown') {
      next = snapValue(value - step, min, max, step);
    } else if (ev.key === 'ArrowRight' || ev.key === 'ArrowUp') {
      next = snapValue(value + step, min, max, step);
    } else if (ev.key === 'PageDown') {
      next = snapValue(value - step * 10, min, max, step);
    } else if (ev.key === 'PageUp') {
      next = snapValue(value + step * 10, min, max, step);
    } else if (ev.key === 'Home') {
      next = min;
    } else if (ev.key === 'End') {
      next = max;
    }
    if (next === null) return;
    ev.preventDefault();
    onChange(next);
    onCommit?.(next);
  }

  const clamped = clamp(value, min, max);
  const percent = max > min ? ((clamped - min) / (max - min)) * 100 : 0;

  return (
    <div
      ref={hitRef}
      role="slider"
      tabIndex={disabled ? -1 : 0}
      aria-label={label}
      aria-valuemin={min}
      aria-valuemax={max}
      aria-valuenow={clamped}
      aria-disabled={disabled || undefined}
      onKeyDown={handleKeyDown}
      className={cn(
        'relative flex h-6 flex-1 cursor-pointer items-center px-2 select-none touch-none outline-none focus:outline-none',
        disabled && 'cursor-not-allowed opacity-45',
        className,
      )}
    >
      <div ref={trackRef} className="relative h-1.5 w-full rounded-pill bg-wash">
        <div className="h-full rounded-pill bg-accent" style={{ width: `${percent}%` }} />
        <span
          aria-hidden="true"
          className={cn(
            'pointer-events-none absolute top-1/2 block h-4 w-4 -translate-x-1/2 -translate-y-1/2 rounded-pill bg-thumb shadow-float transition-transform duration-150',
            dragging && 'scale-110',
          )}
          style={{ left: `${percent}%` }}
        />
      </div>
    </div>
  );
}
