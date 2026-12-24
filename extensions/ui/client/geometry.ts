// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AnswerChart, AnswerField, Slider } from './contract';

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

// Link each line to its exact reading using both color and stroke.
// Rust projects at most three series, aligned on the primary observations.
const patterns = [
  { stroke: 'solid', color: 'teal', dash: undefined },
  { stroke: 'dashed', color: 'orange', dash: '6 4' },
  { stroke: 'dotted', color: 'violet', dash: '1 5' },
] as const;

export type ChartGeometry = ReturnType<typeof chartGeometry>;
export type ChartMark = ChartGeometry['marks'][number];

// Every series shares one domain. Bars encode length from zero. A line shows
// variation across the observed range, with both limits printed on the axis.
export function chartGeometry({ style, points, comparison, positions }: AnswerChart) {
  const sources = [
    { name: comparison?.primary ?? null, values: points.map((point) => point.value) },
    ...(comparison?.others ?? []),
  ];
  const values = sources.flatMap((source) => source.values);
  if (style === 'bar' || points.length < 2) values.push(0);
  const low = Math.min(...values);
  const high = Math.max(...values);
  const y = (value: number) => (high === low ? 50 : 100 * ((high - value) / (high - low)));
  const start = positions?.[0] ?? 0;
  const end = positions?.at(-1) ?? points.length - 1;
  const x = (i: number) =>
    points.length < 2 ? 50 : 100 * (((positions?.[i] ?? i) - start) / (end - start));
  const series = sources.map(({ name, values }, index) => ({
    ...(patterns[index] ?? patterns[0]),
    name,
    samples: values.map((value, i) => ({
      value,
      x: x(i),
      y: y(value),
    })),
  }));
  const marks = points.map(({ label }, index) => ({
    index,
    label,
    x: x(index),
    readings: series.flatMap(({ stroke, dash, color, name, samples }) => {
      const sample = samples[index];
      return sample ? [{ stroke, dash, color, name, value: sample.value, y: sample.y }] : [];
    }),
  }));
  return { series, marks, low, high, baseline: y(Math.min(high, Math.max(0, low))) };
}

// Rotate the vertical scale into a left-to-right track, keeping signs intact.
export function barSegment(y: number, baseline: number) {
  return {
    left: `${100 - Math.max(y, baseline)}%`,
    width: `${Math.abs(y - baseline)}%`,
  } as const;
}

export function nearestPoint(fraction: number, marks: readonly { x: number }[]) {
  const x = 100 * Math.max(0, Math.min(1, fraction));
  let closest = 0;
  let distance = Infinity;
  for (const [index, mark] of marks.entries()) {
    const gap = Math.abs(x - mark.x);
    if (gap < distance) {
      closest = index;
      distance = gap;
    }
  }
  return closest;
}

export function pointDescription(chart: AnswerChart, index: number, defaultName: string) {
  const point = chart.points[index];
  if (!point) return '';
  const comparison = chart.comparison;
  if (!comparison) return `${point.label}, ${point.value}`;
  return [
    point.label,
    `${comparison.primary ?? defaultName} ${point.value}`,
    ...comparison.others.map(({ name, values }) => `${name} ${values[index]}`),
  ].join(', ');
}
