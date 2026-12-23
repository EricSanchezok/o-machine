// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  activeRecordingTime,
  recordingTime,
  shouldCancelRecording,
} from '../../src/bridge/recording';
import type { Session } from '../../src/bridge/types';
import { voiceCallStatus } from '../../src/bridge/voiceCall';
import { HoldGesture } from '../../src/features/chat/composer/recordingGesture';

test('recorded time, warnings and stopped clips follow the device sample count', () => {
  assert.equal(recordingTime({}), null);
  const time = (elapsedMs: number) => recordingTime({ elapsedMs, limitMs: 30_000 });
  assert.equal(time(0)?.duration, '0:00');
  assert.equal(time(19_980)?.countdown, false);
  assert.equal(time(20_000)?.seconds, 10);
  assert.equal(time(29_980)?.seconds, 1);
  assert.deepEqual(time(30_000), {
    countdown: false,
    finished: true,
    seconds: 30,
    duration: '0:30',
  });
  assert.equal(recordingTime({ elapsedMs: 60_000, limitMs: 75_000 })?.duration, '1:00');
  assert.equal(recordingTime({ elapsedMs: 65_040, limitMs: 75_000 })?.seconds, 10);
});

test('recording meter and cancellation ignore stale audio snapshots and prior recording errors', () => {
  const stale = { recordingId: 'gen/1', elapsedMs: 30_000, limitMs: 30_000 };
  assert.equal(activeRecordingTime(stale, null), null);
  assert.equal(activeRecordingTime(stale, 'gen/2'), null);
  assert.equal(activeRecordingTime(stale, 'gen/1')?.finished, true);

  assert.equal(shouldCancelRecording({ error: 'audio_empty' }, 'gen/2'), false);
  assert.equal(
    shouldCancelRecording({ error: 'audio_empty', interruptedRecording: 'gen/1' }, 'gen/2'),
    false,
  );
  assert.equal(
    shouldCancelRecording({ error: 'audio_interrupted', interruptedRecording: 'gen/2' }, 'gen/2'),
    true,
  );
  assert.equal(
    shouldCancelRecording({ error: 'audio_failure', recordingId: 'gen/2' }, 'gen/2'),
    true,
  );
});

test('hold gesture filters multi-touch, deduplicates threshold crossings and admits non-touch press', () => {
  const gesture = new HoldGesture(48);
  // Accessibility / keyboard activation fires onPress without onPressIn.
  assert.equal(gesture.isOutside({ pageX: 360, pageY: 780 }), false);
  assert.equal(gesture.isOutside({}), false);

  gesture.pressIn({ pageX: 300, pageY: 700, identifier: '0' });
  gesture.beginHold();
  assert.equal(gesture.matchesTouch({ identifier: '1' }), false);
  assert.equal(gesture.isOutside({ pageX: 100, pageY: 100, identifier: '1' }), false);
  assert.equal(gesture.move({ pageX: 100, pageY: 100, identifier: '1' }), null);

  // Crossing threshold emits once even across repeated move frames before re-render.
  assert.equal(gesture.move({ pageX: 300, pageY: 640, identifier: '0' }), 'holdCancel');
  assert.equal(gesture.move({ pageX: 300, pageY: 620, identifier: '0' }), null);
  assert.equal(gesture.isOutside({ pageX: 300, pageY: 620, identifier: '0' }), true);
  assert.equal(gesture.move({ pageX: 300, pageY: 680, identifier: '0' }), 'hold');
  assert.equal(gesture.move({ pageX: 300, pageY: 690, identifier: '0' }), null);

  gesture.reset();
  assert.equal(gesture.isOutside({ pageX: 300, pageY: 620, identifier: '0' }), false);
});

test('preparing speech and a skipped turn stay distinct from actual playback and hangup', () => {
  const voice: Session['voice'] = {
    mode: 'hands_free',
    capture: { state: 'listening', speech_detected: false },
    playback: { state: 'idle' },
  };
  const status = voiceCallStatus;
  const listening = { voice, avatar: 'listening' } as const;
  assert.equal(status(listening, { muted: false }), 'preparingMic');
  assert.equal(status(listening, { muted: false, elapsedMs: 0 }), 'listening');
  assert.equal(
    status(listening, { muted: false, elapsedMs: 0, notice: 'recognition' }),
    'trySpeakingAgain',
  );
  assert.equal(
    status(listening, { muted: false, elapsedMs: 0, notice: 'playback' }),
    'readAloudMissed',
  );
  assert.equal(status(listening, { muted: true, notice: 'recognition' }), 'muted');
  voice.capture = { state: 'listening', speech_detected: true };
  assert.equal(
    status(listening, { muted: false, elapsedMs: 16, notice: 'recognition' }),
    'listening',
  );
  voice.capture = { state: 'idle' };
  voice.playback = { state: 'playing' };
  assert.equal(status({ voice, avatar: 'speaking' }, { muted: false }), 'preparingVoice');
  assert.equal(status({ voice, avatar: 'speaking' }, { muted: false, playing: true }), 'speaking');
});
