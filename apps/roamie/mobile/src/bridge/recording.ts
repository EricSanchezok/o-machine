// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AudioEvent, AudioState } from './types';

const warningMs = 10_000;
type CaptureProgress = Pick<AudioState, 'elapsedMs' | 'limitMs'>;
type RecordingProgress = Pick<AudioState, 'recordingId' | 'elapsedMs' | 'limitMs'>;
type RecordingEvent = Pick<AudioEvent, 'recordingId' | 'interruptedRecording' | 'error'>;

// Both devices count accepted samples. A permission dialog, cold provider or
// suspended JS thread cannot spend time from the recording allowance.
export function recordingTime({ elapsedMs, limitMs }: CaptureProgress) {
  if (elapsedMs === undefined || !limitMs || elapsedMs < 0) return null;
  const remaining = Math.max(0, limitMs - elapsedMs);
  const finished = remaining === 0;
  const countdown = remaining <= warningMs && !finished;
  const seconds = countdown
    ? Math.ceil(remaining / 1000)
    : Math.floor(Math.min(elapsedMs, limitMs) / 1000);
  const duration = `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
  return { countdown, finished, seconds, duration };
}

// Ignore snapshots still belonging to an earlier recording or hands-free call.
export function activeRecordingTime(audio: RecordingProgress, recordingId: string | null) {
  if (!recordingId || audio.recordingId !== recordingId) return null;
  return recordingTime(audio);
}

// Cancel only when the interruption or error belongs to the active recording.
export function shouldCancelRecording(event: RecordingEvent, recordingId: string) {
  if (event.interruptedRecording) return event.interruptedRecording === recordingId;
  return !!event.error && event.recordingId === recordingId;
}

// Keep one-shot error and interruption fields out of persisted audio state.
export function persistedAudioState(event: AudioEvent): AudioState {
  const { error: _error, interruptedRecording: _interrupted, ...state } = event;
  return state;
}
