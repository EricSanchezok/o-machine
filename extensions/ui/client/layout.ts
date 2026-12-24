// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AnswerElement } from './contract';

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

export function elementKey(node: AnswerElement, position: number) {
  if ('id' in node) return node.id;
  // Never reuse an open confirmation for a different target.
  if (node.type === 'CompleteTodo')
    return JSON.stringify([node.bot, node.item, node.revision, position]);
  return `${node.type}/${position}`;
}
