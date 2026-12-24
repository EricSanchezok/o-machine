// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AnswerElement, AnswerPath, Choice } from './contract';
import type { ChartGeometry, ChartMark } from './geometry';

// Keep a long series or table from filling several conversation screens.
export const previewRows = 6;

// Retain the original order around the current value, even in a long series.
export function previewBars<T>(marks: T[], selected: number | undefined, expanded: boolean) {
  if (expanded || marks.length <= previewRows) return marks;
  const centered = (selected ?? 0) - Math.floor(previewRows / 2);
  const start = Math.max(0, Math.min(centered, marks.length - previewRows));
  return marks.slice(start, start + previewRows);
}

// Explicitly opened details and a full canvas show all available rows.
// Only the canvas changes the space available for media or enables zoom.
export type ReadingSurface = 'message' | 'details' | 'canvas';
export type GroupOptions = {
  columns?: boolean;
  surface?: ReadingSurface;
  reserveTools?: boolean;
};

export type LayoutElement =
  | Exclude<AnswerElement, AnswerPath>
  | { type: 'Diagram'; paths: AnswerPath[] };

// Approximate glyph width in narrow character units for both renderers.
export function textWidth(text: string, limit = Infinity) {
  let width = 0;
  for (const char of text) {
    width += char.charCodeAt(0) >= 0x2e80 ? 2 : 1;
    if (width >= limit) return limit;
  }
  return width;
}

// Large numerals work for a concise amount. For a sentence or formula,
// use the host's smaller emphasis style so two columns remain legible.
export function isShortValue(value: string) {
  return textWidth(value) <= 18 && !value.includes('\n');
}

// With short labels, put each exact reading on the same line as its bar.
// Keep a single legend above the group. Longer labels need a full row.
export function usesBarColumns(marks: ChartMark[]) {
  return (
    marks.length > 1 &&
    marks.every(
      ({ label, readings }) =>
        textWidth(label) <= 12 &&
        readings.length > 1 &&
        readings.every(({ value }) => String(value).length <= 6),
    )
  );
}

// Use the whole series to choose a legend, not the point under the finger.
// Allow six narrow glyphs per line sample, its gaps and the series spacing.
export function usesStackedReadings({ marks, series }: ChartGeometry, compact = false) {
  if (series.length < 2) return false;
  const pointWidth = Math.max(0, ...marks.map(({ label }) => textWidth(label)));
  const legendWidth = series.reduce((width, { name, samples }) => {
    const digits = Math.max(0, ...samples.map(({ value }) => String(value).length));
    return width + 6 + (name ? textWidth(name) : 5) + digits;
  }, 0);
  return pointWidth + legendWidth > (compact ? 27 : 36);
}

// A summary can arrive as individual metrics. Group by stable labels so
// moving a slider does not remount the controls after a changing value.
function compactMetric(node?: AnswerElement) {
  return node?.type === 'Metric' && textWidth(node.label) <= 18;
}

export function fitsThreeColumns(nodes: AnswerElement[]) {
  return (
    nodes.length === 3 &&
    nodes.every(
      (node) => node.type === 'Metric' && textWidth(node.label) <= 11 && textWidth(node.value) <= 9,
    )
  );
}

// Adjacent strokes share coordinates in a stack. Adjacent short metrics
// share the native grid. Respect the author's explicit column boundaries.
export function groupElements(nodes: AnswerElement[], columns: boolean): LayoutElement[] {
  const layout: LayoutElement[] = [];
  for (let index = 0; index < nodes.length; index++) {
    const node = nodes[index];
    if (!node) continue;
    if (node.type === 'Path') {
      const previous = layout.at(-1);
      if (!columns && previous?.type === 'Diagram') previous.paths.push(node);
      else layout.push({ type: 'Diagram', paths: [node] });
    } else if (!columns && compactMetric(node) && compactMetric(nodes[index + 1])) {
      const start = index;
      while (compactMetric(nodes[index + 1])) index++;
      layout.push({ type: 'Grid', children: nodes.slice(start, index + 1) });
    } else {
      layout.push(node);
    }
  }
  return layout;
}

export function needsFullRow(node: AnswerElement | LayoutElement): boolean {
  if ('children' in node) return node.children.some(needsFullRow);
  return (
    node.type === 'Chart' ||
    node.type === 'Table' ||
    node.type === 'Path' ||
    node.type === 'Drawing' ||
    node.type === 'Diagram' ||
    node.type === 'Slider'
  );
}

// A read-only conversation still supports local exploration. Omit the whole
// section when its only content would lead to a draft or service mutation.
function visibleElements(elements: AnswerElement[], canReply: boolean) {
  const shown: AnswerElement[] = [];
  for (const element of elements) {
    if (element.type === 'Continue' && (!canReply || !element.message.trim())) continue;
    if (element.type === 'CompleteTodo' && !canReply) continue;
    if ('children' in element) {
      const children = visibleElements(element.children, canReply);
      if (children.length) shown.push({ ...element, children });
    } else {
      shown.push(element);
    }
  }
  return shown;
}

// Long names need a picker even when there are just two options. Allow
// roughly twice the width for CJK characters in a compact column.
export function usesSegments(choice: Choice, compact = false): boolean {
  const max = compact ? 2 : 3;
  const budget = compact ? 14 : 24;
  return (
    choice.options.length <= max &&
    choice.options.every((option) => textWidth(option) * choice.options.length <= budget)
  );
}

// A trailing draft stays by itself. Keep actions within the author's section
// when nested, and don't add a second panel around a figure in chat.
export function answerLayout(elements: AnswerElement[], canReply: boolean) {
  let body = visibleElements(elements, canReply);
  while (body.length === 1 && body[0]?.type === 'Stack') body = body[0].children;
  const last = body.at(-1);
  const reply = last?.type === 'Continue' ? last : undefined;
  if (reply) body = body.slice(0, -1);
  let calculator = false;
  let visual = false;
  let expandable = false;
  let zoomable = false;
  function visit(nodes: AnswerElement[]) {
    for (const node of nodes) {
      if ('children' in node) {
        visit(node.children);
        continue;
      }
      if ('id' in node) calculator = true;
      if (node.type === 'Drawing' || node.type === 'Path' || node.type === 'Image') {
        visual = true;
        expandable = true;
        zoomable = true;
      } else if (node.type === 'Table') {
        visual = true;
        expandable ||= node.columns.length > 3 || node.total > previewRows;
      } else if (node.type === 'Chart') {
        visual = true;
        expandable ||= !!node.comparison || node.points.length > previewRows;
      }
    }
  }
  visit(body);
  const first = body[0];
  const singleMetric =
    first?.type === 'Metric' && !(compactMetric(first) && compactMetric(body[1]));
  const lead = first?.type === 'Heading' || singleMetric ? first : undefined;
  const inset = calculator && !visual;
  if (lead) body = body.slice(1);
  // The expanded canvas is for exploring. Drafts and service confirmations
  // belong to the original message, including those in nested sections.
  const expandedBody = expandable && canReply ? visibleElements(body, false) : body;
  return { body, expandedBody, lead, reply, inset, expandable, zoomable };
}

export function elementKey(node: AnswerElement | LayoutElement, position: number) {
  if ('id' in node) return node.id;
  // Never reuse an open confirmation for a different target.
  if (node.type === 'CompleteTodo')
    return JSON.stringify([node.bot, node.item, node.revision, position]);
  return `${node.type}/${position}`;
}
