// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Message, Part } from '../../bridge/types';
import { markdownPreview } from '../../design/markdown/content';

function partText(part: Part) {
  if (part.kind === 'text') return part.text;
  if (part.kind === 'blob') return part.blob.name;
  return null;
}

export function messageText(parts: readonly Part[]) {
  return parts.map(partText).filter(Boolean).join('\n');
}

const previewLimit = 160;

function quotePreview(message: Message) {
  let preview = '';
  for (const part of message.parts) {
    const text =
      message.role === 'assistant' && part.kind === 'text'
        ? markdownPreview(part.text)
        : partText(part);
    if (!text) continue;
    if (preview) preview += '\n';
    preview += text;
    if (preview.length >= previewLimit) break;
  }
  const splitPair = (preview.codePointAt(previewLimit - 1) ?? 0) > 0xffff;
  return preview.slice(0, splitPair ? previewLimit - 1 : previewLimit);
}

// Resolve and cache only requested messages in this channel's loaded history.
export function quoteLookup(messages: readonly Message[], missing: string) {
  const byEvent = new Map(messages.map((message) => [message.event_id, message]));
  const previews = new Map<string, string>();
  return (eventId: string | null) => {
    if (eventId === null) return undefined;
    const message = byEvent.get(eventId);
    if (!message) return missing;
    const cached = previews.get(eventId);
    if (cached !== undefined) return cached;
    const preview = quotePreview(message) || missing;
    previews.set(eventId, preview);
    return preview;
  };
}
