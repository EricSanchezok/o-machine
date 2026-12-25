// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Message, Part } from '../../../bridge/types';
import { markdownPreview } from '../../../design/markdown/content';
import type { translator } from '../../../i18n/locale';
import { fileKind } from '../../../media/fileType';

function partText(part: Part) {
  if (part.kind === 'text') return part.text;
  if (part.kind === 'blob') return part.blob.name;
  return null;
}

export function messageText(parts: readonly Part[]) {
  return parts.map(partText).filter(Boolean).join('\n');
}

const previewLimit = 160;

export type QuotePreview = { text: string; photoId?: string };

function quotePreview(message: Message, t: ReturnType<typeof translator>): QuotePreview {
  let photoId: string | undefined;
  let count = 0;
  let excerpt = '';
  for (const part of message.parts) {
    if (part.kind === 'blob' && fileKind(part.blob.mime) === 'image') {
      count++;
      photoId ??= part.blob.blob_id;
      continue;
    }
    if (excerpt.length >= previewLimit) continue;
    const text =
      message.role === 'assistant' && part.kind === 'text'
        ? markdownPreview(part.text)
        : partText(part);
    if (!text) continue;
    if (excerpt) excerpt += '\n';
    excerpt += text.slice(0, previewLimit + 1);
  }
  const pictures = count === 0 ? '' : count === 1 ? t('fileImage') : t('pictureCount', { count });
  const preview = [pictures, excerpt].filter(Boolean).join(' · ') || t('missingQuote');
  const splitPair = (preview.codePointAt(previewLimit - 1) ?? 0) > 0xffff;
  return { text: preview.slice(0, splitPair ? previewLimit - 1 : previewLimit), photoId };
}

// Resolve only requested IDs within the current channel. A picture represents
// the whole event, including the caption and any other attachments.
export function quoteLookup(messages: readonly Message[], t: ReturnType<typeof translator>) {
  const byEvent = new Map(messages.map((message) => [message.event_id, message]));
  const previews = new Map<string, QuotePreview>();
  return (eventId: string | null): QuotePreview | undefined => {
    if (eventId === null) return undefined;
    const cached = previews.get(eventId);
    if (cached) return cached;
    const message = byEvent.get(eventId);
    const preview = message ? quotePreview(message, t) : { text: t('missingQuote') };
    previews.set(eventId, preview);
    return preview;
  };
}
