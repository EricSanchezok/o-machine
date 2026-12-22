// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { recordingTime } from '../../src/bridge/recording';
import type { Session } from '../../src/bridge/types';
import { voiceCallStatus } from '../../src/bridge/voiceCall';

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
