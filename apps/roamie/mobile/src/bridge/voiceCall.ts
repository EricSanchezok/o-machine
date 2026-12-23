// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AudioState, Message, Session, VoiceStage } from './types';

export type CallStatus =
  | 'muted'
  | 'inCall'
  | 'preparingMic'
  | 'preparingVoice'
  | 'trySpeakingAgain'
  | 'readAloudMissed'
  | Exclude<VoiceStage, 'idle'>;

export function voiceCallStatus(
  { voice, avatar }: Pick<Session, 'voice' | 'avatar'>,
  {
    muted,
    playing,
    notice,
    elapsedMs,
  }: Pick<AudioState, 'muted' | 'playing' | 'notice' | 'elapsedMs'>,
): CallStatus | null {
  // Muting releases the capture session. The call can still be resumed.
  if (muted) return 'muted';
  if (voice.mode !== 'hands_free') return null;
  if (avatar === 'speaking' && !playing) return 'preparingVoice';
  // A silent first frame has elapsedMs = 0. Before it arrives the microphone
  // may still be waiting on audio focus or a device switch.
  if (avatar === 'listening' && elapsedMs === undefined) return 'preparingMic';
  if (
    avatar === 'listening' &&
    voice.capture.state === 'listening' &&
    !voice.capture.speech_detected &&
    notice
  )
    return notice === 'recognition' ? 'trySpeakingAgain' : 'readAloudMissed';
  return avatar === 'idle' ? 'inCall' : avatar;
}

export function recentCallCaptions(
  messages: readonly Message[],
  afterEventId?: string,
  limit: 0 | 1 | 2 = 2,
  afterCreatedAtMs?: number,
) {
  const captions: { id: string; role: Message['role']; text: string }[] = [];
  const boundary = afterEventId === undefined ? undefined : BigInt(afterEventId);
  for (let index = messages.length - 1; index >= 0 && captions.length < limit; index--) {
    const message = messages[index];
    if (boundary !== undefined && BigInt(message.event_id) <= boundary) break;
    if (
      boundary === undefined &&
      afterCreatedAtMs !== undefined &&
      message.created_at_ms < afterCreatedAtMs
    )
      continue;
    const text = message.parts
      .filter((part) => part.kind === 'text')
      .map((part) => part.text)
      .join(' ')
      .trim();
    if (text) captions.unshift({ id: message.event_id, role: message.role, text });
  }
  return captions;
}
