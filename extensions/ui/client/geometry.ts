// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AnswerField, ChartPoint, Slider } from './contract';

// A unit interval maps to a whole step, including both endpoints.
export function sliderValue(slider: Slider, fraction: number): number {
  const { min, max, step } = slider;
  const steps = Math.round((max - min) / step);
  const index = Math.round(Math.max(0, Math.min(1, fraction)) * steps);
  if (index === 0) return min;
  if (index === steps) return max;
  return Number((min + index * step).toPrecision(14));
}

// Keep an unfinished sign or decimal in the editor instead of submitting zero.
export function fieldValue(field: AnswerField, text: string): string | number | undefined {
  if (field.type === 'TextInput') return text;
  const input = text.trim().replace(',', '.');
  if (!/^[+-]?(?:\d+\.?\d*|\.\d+)$/.test(input)) return undefined;
  const value = Number(input);
  return Number.isFinite(value) && value >= (field.min ?? -1e12) && value <= (field.max ?? 1e12)
    ? value
    : undefined;
}

// Both renderers draw the same axes and support negative or constant series.
// Horizontal positions are bin centers, so the first and last bars stay visible.
export function chartGeometry(points: ChartPoint[]) {
  const values = points.map((point) => point.value);
  const low = Math.min(0, ...values);
  const high = Math.max(0, ...values);
  const y = (value: number) => 96 - (92 * (value - low)) / (high - low || 1);
  const baseline = y(0);
  const stride = 100 / Math.max(points.length, 1);
  const marks = points.map((point, index) => ({
    ...point,
    x: (index + 0.5) * stride,
    y: y(point.value),
  }));
  return { marks, baseline, stride };
}
