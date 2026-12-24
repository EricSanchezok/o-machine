// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AnswerElement, AnswerPath } from './contract';

// Keep a long series or table from filling several conversation screens.
export const previewRows = 6;

// Retain the original order around the current value, even in a long series.
export function previewBars<T>(marks: T[], selected: number | undefined, expanded: boolean) {
  if (expanded || marks.length <= previewRows) return marks;
  const centered = (selected ?? 0) - Math.floor(previewRows / 2);
  const start = Math.max(0, Math.min(centered, marks.length - previewRows));
  return marks.slice(start, start + previewRows);
}

export type LayoutElement =
  Exclude<AnswerElement, AnswerPath> | { type: 'Diagram'; paths: AnswerPath[] };

// Adjacent strokes share coordinates in a vertical stack. Explicit columns,
// headings and section boundaries separate figures. Keep each path intact
// so the reader can inspect individual drawings without running the program.
export function groupPaths(nodes: AnswerElement[], columns: boolean): LayoutElement[] {
  const layout: LayoutElement[] = [];
  for (const node of nodes) {
    if (node.type !== 'Path') {
      layout.push(node);
      continue;
    }
    const previous = layout.at(-1);
    if (!columns && previous?.type === 'Diagram') previous.paths.push(node);
    else layout.push({ type: 'Diagram', paths: [node] });
  }
  return layout;
}

export function needsFullRow(node: AnswerElement | LayoutElement): boolean {
  if ('children' in node) return node.children.some(needsFullRow);
  return (
    node.type === 'Chart' ||
    node.type === 'Table' ||
    node.type === 'Path' ||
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

// A trailing draft action shares the footer with Reset. Keep inline actions
// inside the section, row or grid where the author placed them.
export function answerLayout(elements: AnswerElement[], canReply: boolean) {
  let body = visibleElements(elements, canReply);
  while (body.length === 1 && body[0]?.type === 'Stack') body = body[0].children;
  const last = body.at(-1);
  return last?.type === 'Continue'
    ? { body: body.slice(0, -1), reply: last }
    : { body, reply: undefined };
}

export function elementKey(node: AnswerElement | LayoutElement, position: number) {
  if ('id' in node) return node.id;
  // Never reuse an open confirmation for a different target.
  if (node.type === 'CompleteTodo')
    return JSON.stringify([node.bot, node.item, node.revision, position]);
  return `${node.type}/${position}`;
}
