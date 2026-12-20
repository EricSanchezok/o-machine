// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Message, Part } from '../../bridge/types';

export function messageText(parts: readonly Part[]) {
  return parts
    .map((part) =>
      part.kind === 'text' ? part.text : part.kind === 'blob' ? part.blob.name : null,
    )
    .filter(Boolean)
    .join('\n');
}

const previewLimit = 160;

// A quote can only refer to a message in this one channel's loaded history.
export function quoteLookup(messages: readonly Message[], missing: string) {
  const partsByEvent = new Map(messages.map((message) => [message.event_id, message.parts]));
  return (eventId: string | null) => {
    if (eventId === null) return undefined;
    const parts = partsByEvent.get(eventId);
    if (!parts) return missing;
    const text = messageText(parts);
    const splitPair = (text.codePointAt(previewLimit - 1) ?? 0) > 0xffff;
    return text.slice(0, splitPair ? previewLimit - 1 : previewLimit) || missing;
  };
}
