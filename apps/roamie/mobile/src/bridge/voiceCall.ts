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

type CallAudio = Pick<
  AudioState,
  'muted' | 'playing' | 'notice' | 'elapsedMs' | 'callGeneration' | 'inputLevel'
>;

export function callInputLevel(generation: string, audio: CallAudio) {
  if (audio.muted || audio.callGeneration !== generation || audio.elapsedMs === undefined)
    return undefined;
  return audio.inputLevel;
}

export function voiceCallStatus(
  { voice, avatar, generation }: Pick<Session, 'voice' | 'avatar' | 'generation'>,
  audio: CallAudio,
  starting = false,
): CallStatus | null {
  const current = audio.callGeneration === generation;
  // The microphone and snapshot arrive independently. Neither a command receipt
  // nor an old recording's meter proves that this call has received a frame.
  if (current && audio.muted) return 'muted';
  const ready = current && audio.elapsedMs !== undefined;
  if (voice.mode !== 'hands_free') {
    if (ready) return 'listening';
    return starting || current ? 'preparingMic' : null;
  }
  if (voice.capture.state === 'listening' && !ready) return 'preparingMic';
  if (avatar === 'speaking' && !(current && audio.playing)) return 'preparingVoice';
  const notice = current ? audio.notice : undefined;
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
