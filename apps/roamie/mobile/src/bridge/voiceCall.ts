// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Message, Session, VoiceStage } from './types';

export type CallStatus = 'muted' | 'inCall' | Exclude<VoiceStage, 'idle'>;

export function voiceCallStatus(
  { voice, avatar }: Pick<Session, 'voice' | 'avatar'>,
  muted: boolean,
): CallStatus | null {
  // Muting releases the capture session. The call can still be resumed.
  if (muted) return 'muted';
  if (voice.mode !== 'hands_free') return null;
  return avatar === 'idle' ? 'inCall' : avatar;
}

export function recentCallCaptions(messages: readonly Message[], afterEventId?: string) {
  const captions: { id: string; role: Message['role']; text: string }[] = [];
  const boundary = afterEventId === undefined ? undefined : BigInt(afterEventId);
  for (let index = messages.length - 1; index >= 0 && captions.length < 2; index--) {
    const message = messages[index];
    if (boundary !== undefined && BigInt(message.event_id) <= boundary) break;
    const text = message.parts
      .filter((part) => part.kind === 'text')
      .map((part) => part.text)
      .join(' ')
      .trim();
    if (text) captions.unshift({ id: message.event_id, role: message.role, text });
  }
  return captions;
}
