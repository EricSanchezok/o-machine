// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useSyncExternalStore } from 'react';
import { recordingTime } from './recording';
import type { AudioState, Session } from './types';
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

export function publishAudio(next: AudioState) {
  latest = next;
  for (const changed of observers) changed();
}

export function useAudio() {
  return useSyncExternalStore(observe, () => latest);
}

export function usePreviewOwner() {
  return useSyncExternalStore(observe, () => latest.previewOwner);
}

export function useRecordingCountdown(enabled = true) {
  return useSyncExternalStore(observe, () => {
    if (!enabled) return null;
    const time = recordingTime(latest);
    return time?.countdown ? time.seconds : null;
  });
}

export function usePlaying() {
  return useSyncExternalStore(observe, () => latest.playing === true);
}

// Keep per-frame level updates out of the conversation list.
export function useCallStatus(session: Session) {
  return useSyncExternalStore(observe, () => voiceCallStatus(session, latest));
}
