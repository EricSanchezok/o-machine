import { type KeyboardEvent, useCallback, useEffect, useRef, useState } from 'react';
import { cn } from '@/design/cn';
import { bindPrimaryPointerSession } from '@/design/pointer';

export interface SliderProps {
  value: number;
  min?: number;
  max?: number;
  step?: number;
  label: string;
  disabled?: boolean;
  onValueChange: (value: number) => void;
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
 * Delegates standard and chorded-button (`buttons & 1`) drag tracking to
 * `bindPrimaryPointerSession`.
 */
export function Slider({
  value,
  min = 0,
  max = 100,
  step = 1,
  label,
  disabled = false,
  onValueChange,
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
    onValueChange,
    onCommit,
  });
  latestRef.current = { value, min, max, step, disabled, onValueChange, onCommit };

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
    let lastDraggedValue = latestRef.current.value;

    const session = bindPrimaryPointerSession({
      cancelOnBlur: true,
      shouldStart: (ev) => {
        const hitEl = hitRef.current;
        if (!hitEl || latestRef.current.disabled) return false;
        const rect = hitEl.getBoundingClientRect();
        if (
          ev.clientX < rect.left ||
          ev.clientX > rect.right ||
          ev.clientY < rect.top ||
          ev.clientY > rect.bottom
        ) {
          return false;
        }
        const topEl = document.elementFromPoint(ev.clientX, ev.clientY);
        return topEl === null || hitEl.contains(topEl);
      },
      onStart: (ev) => {
        if (ev.cancelable) ev.preventDefault();
        setDragging(true);
        lastDraggedValue = computeFromClientX(ev.clientX);
        latestRef.current.onValueChange(lastDraggedValue);
      },
      onMove: (ev) => {
        const next = computeFromClientX(ev.clientX);
        if (next !== lastDraggedValue) {
          lastDraggedValue = next;
          latestRef.current.onValueChange(next);
        }
      },
      onEnd: () => {
        setDragging(false);
        latestRef.current.onCommit?.(lastDraggedValue);
      },
    });

    return () => session.dispose();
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
    onValueChange(next);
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
        <div
          className="homie-tactile-accent h-full rounded-pill"
          style={{ width: `${percent}%` }}
        />
        <span
          aria-hidden="true"
          className={cn(
            'homie-knob pointer-events-none absolute top-1/2 block h-4 w-4 -translate-x-1/2 -translate-y-1/2 rounded-pill transition-transform duration-150',
            dragging && 'scale-110',
          )}
          style={{ left: `${percent}%` }}
        />
      </div>
    </div>
  );
}
