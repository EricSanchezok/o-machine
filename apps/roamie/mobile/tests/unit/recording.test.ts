// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  activeRecordingTime,
  persistedAudioState,
  recordingTime,
  shouldCancelRecording,
} from '../../src/bridge/recording';
import type { Session } from '../../src/bridge/types';
import { callInputLevel, voiceCallStatus } from '../../src/bridge/voiceCall';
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

  const persisted = persistedAudioState({
    level: 0,
    muted: false,
    route: 'auto',
    routes: [],
    error: 'audio_interrupted',
    interruptedRecording: 'gen/2',
  });
  assert.equal('error' in persisted, false);
  assert.equal('interruptedRecording' in persisted, false);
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
  const status = (
    session: Pick<Session, 'voice' | 'avatar'>,
    audio: Parameters<typeof voiceCallStatus>[1],
  ) =>
    voiceCallStatus({ generation: 'active', ...session }, { callGeneration: 'active', ...audio });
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

test('start and unmute stay active until both sources settle, regardless of event order', () => {
  for (const frameFirst of [true, false]) {
    const session: Pick<Session, 'voice' | 'generation' | 'avatar'> = {
      generation: 'current',
      avatar: 'idle',
      voice: { mode: null, capture: { state: 'idle' }, playback: { state: 'idle' } },
    };
    let audio: Parameters<typeof voiceCallStatus>[1] = { muted: false };
    assert.equal(voiceCallStatus(session, audio), null);

    // Native publishes callGeneration immediately on start/unmute before StartCapture.
    audio = { muted: false, callGeneration: session.generation };
    assert.equal(voiceCallStatus(session, audio), 'preparingMic');

    const events = frameFirst ? ['frame', 'snapshot'] : ['snapshot', 'frame'];
    let ready = false;
    for (const event of events) {
      if (event === 'frame') {
        audio = { ...audio, elapsedMs: 0, inputLevel: 0 };
        ready = true;
      }
      if (event === 'snapshot') {
        session.voice.mode = 'hands_free';
        session.voice.capture = { state: 'listening', speech_detected: false };
        session.avatar = 'listening';
      }
      assert.equal(voiceCallStatus(session, audio), ready ? 'listening' : 'preparingMic');
      assert.equal(callInputLevel(session.generation, audio), ready ? 0 : undefined);
    }

    // Mute -> unmute preserves continuous callGeneration with zero idle flash.
    session.voice.mode = null;
    session.voice.capture = { state: 'idle' };
    session.avatar = 'idle';
    audio = { muted: true, callGeneration: session.generation };
    assert.equal(voiceCallStatus(session, audio), 'muted');
    audio = { muted: false, callGeneration: session.generation };
    assert.equal(voiceCallStatus(session, audio), 'preparingMic');
    audio = { muted: false, callGeneration: session.generation, elapsedMs: 0, inputLevel: 0 };
    assert.equal(voiceCallStatus(session, audio), 'listening');
  }
});

test('an old frame, a muted call and the speaker cannot light the microphone meter', () => {
  const voice: Session['voice'] = {
    mode: 'hands_free',
    capture: { state: 'listening', speech_detected: false },
    playback: { state: 'idle' },
  };
  const audio = {
    muted: false,
    elapsedMs: 0,
    inputLevel: 0.08,
    level: 1,
    playing: true,
    callGeneration: 'live',
  };
  for (const avatar of ['waiting', 'transcribing', 'speaking'] as const) {
    const session = { generation: 'live', voice, avatar };
    assert.equal(voiceCallStatus(session, audio), avatar);
    assert.equal(callInputLevel('live', audio), 0.08);
    assert.equal(voiceCallStatus({ ...session, generation: 'other' }, audio), 'preparingMic');
    assert.equal(callInputLevel('other', audio), undefined);
    assert.equal(callInputLevel('live', { ...audio, muted: true }), undefined);
    assert.equal(callInputLevel('live', { ...audio, inputLevel: undefined }), undefined);
  }
});
