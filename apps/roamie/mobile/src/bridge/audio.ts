// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useSyncExternalStore } from 'react';
import { native } from './client';
import { useCommand } from './operations';
import { persistedAudioState, recordingTime } from './recording';
import type { AudioEvent, AudioState, Session } from './types';
import { voiceCallStatus } from './voiceCall';

// The navigation host owns the native listener. Screens can mount mid-call.
const observers = new Set<() => void>();
let latest: AudioState = { muted: false, level: 0, route: '', routes: [] };

function observe(changed: () => void) {
  observers.add(changed);
  return () => {
    observers.delete(changed);
  };
}

// Keep one-shot error and recording-interruption fields out of persisted audio state.
export function publishAudio(next: AudioEvent) {
  latest = persistedAudioState(next);
  for (const changed of observers) changed();
}

export function useAudio() {
  return useSyncExternalStore(observe, () => latest);
}

export function usePreviewOwner() {
  return useSyncExternalStore(observe, () => latest.previewOwner);
}

export function useCallCountdown(enabled = true) {
  return useSyncExternalStore(observe, () => {
    if (!enabled) return null;
    const time = recordingTime(latest);
    return time?.countdown ? time.seconds : null;
  });
}

// Confirm native capture is open for this recording without subscribing the
// composer controls to per-frame meter updates.
export function useRecordingReady(recordingId: string | null) {
  return useSyncExternalStore(
    observe,
    () =>
      recordingId !== null && latest.recordingId === recordingId && latest.elapsedMs !== undefined,
  );
}

export function usePlaying() {
  return useSyncExternalStore(observe, () => latest.playing === true);
}

// Keep per-frame level updates out of the conversation list.
export function useCallStatus(session: Session) {
  return useSyncExternalStore(observe, () => voiceCallStatus(session, latest));
}

// Share call commands across VoiceScreen and CallStrip so stop is never blocked
// by an in-flight start, mute, or audio-route command.
export function useCallControls(generation: string) {
  const { run, busy } = useCommand();
  const { run: runStop } = useCommand();
  return {
    busy,
    start: (onStart?: () => void) =>
      run(async () => {
        onStart?.();
        await native.voice(generation, 'hands_free', '');
      }),
    toggleMute: (muted: boolean) =>
      run(() => native.voice(generation, muted ? 'unmute' : 'mute', '')),
    selectRoute: (routeId: string) => run(() => native.voice(generation, 'route', routeId)),
    stop: (onEnded?: () => void) =>
      runStop(async () => {
        await native.voice(generation, 'stop', '');
        onEnded?.();
      }),
  };
}
