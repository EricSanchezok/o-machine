// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { Message, Pending, Session, Turn, VoiceStage } from '../../src/bridge/types';
import { recentCallCaptions, voiceCallStatus } from '../../src/bridge/voiceCall';
import { connectionSummary, conversationStatus } from '../../src/features/chat/connection';
import { arrivingRows, conversationTimeline } from '../../src/features/chat/timeline/conversation';
import { conversationClock, translator } from '../../src/i18n/locale';

const noon = new Date(2026, 4, 20, 12).getTime();
const minute = 60_000;
function message(eventId: string, fields: Partial<Message> = {}): Message {
  return {
    event_id: eventId,
    role: 'user',
    local_message_id: null,
    reply_to: null,
    created_at_ms: noon,
    interrupted: false,
    parts: [{ kind: 'text', text: 'Note' }],
    ...fields,
  };
}
function queued(id: string): Pending {
  return {
    message: { local_message_id: id, content: { text: 'Note', attachments: [] }, reply_to: null },
    delivery: { state: 'queued' },
    staged_files: {},
  };
}
function timeline(messages: Message[], pending: Pending[] = [], turns: Turn[] = []) {
  return conversationTimeline({ messages, pending, turns, cancellable_turn_ids: [] }, []).rows;
}

test('the voice screen and chat strip distinguish a live call from other audio', () => {
  function status(mode: Session['voice']['mode'], avatar: VoiceStage, muted = false) {
    const voice: Session['voice'] = {
      mode,
      capture:
        avatar === 'listening' ? { state: 'listening', speech_detected: false } : { state: 'idle' },
      playback: { state: avatar === 'speaking' ? 'playing' : 'idle' },
    };
    return voiceCallStatus(
      { voice, avatar, generation: 'session' },
      {
        muted,
        callGeneration: mode === 'hands_free' || muted ? 'session' : undefined,
        playing: avatar === 'speaking',
        elapsedMs: 0,
      },
    );
  }
  assert.equal(status(null, 'idle'), null);
  assert.equal(status(null, 'waiting'), null);
  assert.equal(status(null, 'speaking'), null);
  assert.equal(status('push_to_talk', 'listening'), null);
  assert.equal(status('hands_free', 'idle'), 'inCall');
  assert.equal(status('hands_free', 'listening', true), 'muted');
  assert.equal(status(null, 'idle', true), 'muted');
  for (const stage of ['listening', 'transcribing', 'waiting', 'speaking'] as const) {
    assert.equal(status('hands_free', stage), stage);
  }
});

test('call captions skip pre-call history and keep the latest two readable messages', () => {
  const history = [
    message('9007199254740992'),
    message('9007199254740993', { parts: [{ kind: 'text', text: ' hello ' }] }),
    message('9007199254740994', { parts: [{ kind: 'unsupported' }] }),
    message('9007199254740995', { role: 'assistant', parts: [{ kind: 'text', text: '你好' }] }),
    message('9007199254740996', { parts: [{ kind: 'text', text: ' ' }] }),
  ];
  const captions = [
    { id: '9007199254740993', role: 'user', text: 'hello' },
    { id: '9007199254740995', role: 'assistant', text: '你好' },
  ];
  assert.deepEqual(recentCallCaptions(history), captions);
  assert.deepEqual(recentCallCaptions(history, '9007199254740992', 0), []);
  assert.deepEqual(recentCallCaptions(history, '9007199254740992', 1), captions.slice(-1));
  assert.deepEqual(recentCallCaptions(history, '9007199254740992'), captions);
  assert.deepEqual(recentCallCaptions(history, '9007199254740993'), captions.slice(1));
  assert.deepEqual(recentCallCaptions(history, '9007199254740995'), []);

  // A call started before history sync uses its start timestamp to hide older synced rows.
  const synced = [
    message('1', { created_at_ms: noon - minute, parts: [{ kind: 'text', text: 'earlier' }] }),
    message('2', { created_at_ms: noon, parts: [{ kind: 'text', text: 'during call' }] }),
    message('3', {
      role: 'assistant',
      created_at_ms: noon + 1000,
      parts: [{ kind: 'text', text: 'reply' }],
    }),
  ];
  assert.deepEqual(recentCallCaptions(synced, undefined, 2, noon), [
    { id: '2', role: 'user', text: 'during call' },
    { id: '3', role: 'assistant', text: 'reply' },
  ]);
});

test('a local send keeps one cell and one entrance across the overlapping receipt', () => {
  const previous = timeline([message('1')]);
  const pending = queued('7');
  const delivered = message('2', { local_message_id: '7' });
  const sending = timeline([message('1')], [pending]);
  const overlap = timeline([message('1'), delivered], [pending]);
  const final = timeline([message('1'), delivered]);
  assert.equal(sending[1].kind, 'pending');
  assert.equal(overlap[1].kind, 'message');
  assert.equal(sending[1].key, overlap[1].key);
  assert.deepEqual(overlap, final);
  assert.deepEqual([...arrivingRows(previous, sending)], [sending[1].key]);
  assert.equal(arrivingRows(sending, overlap).size, 0);
  assert.equal(arrivingRows(overlap, final).size, 0);
});

test('out-of-order receipts never replay a pending send and cannot hide an unrelated event', () => {
  const before = timeline([], [queued('a'), queued('b')]);
  const second = message('9007199254740992', { local_message_id: 'b' });
  const first = message('9007199254740993', { local_message_id: 'a' });
  const answer = message('9007199254740994', { role: 'assistant', local_message_id: 'a' });
  const reordered = timeline([second, first, answer], [queued('a')]);
  assert.equal(reordered.length, 3);
  assert.equal(new Set(reordered.map((row) => row.key)).size, 3);
  assert.deepEqual([...arrivingRows(before, reordered)], [reordered[2].key]);
});

test('only the live tail enters, never a cold start, older page, or replaced history window', () => {
  const first = timeline([message('10')]);
  const page = timeline([message('8'), message('9'), message('10')]);
  const replaced = timeline([message('30')]);
  assert.equal(arrivingRows(undefined, first).size, 0);
  assert.equal(arrivingRows(first, page).size, 0);
  assert.equal(arrivingRows(page, replaced).size, 0);
  assert.equal(arrivingRows(replaced, replaced).size, 0);
  assert.equal(arrivingRows([], replaced).size, 1);
  const burst = timeline(['10', '11', '12', '13', '14'].map((id) => message(id)));
  assert.deepEqual(
    [...arrivingRows(first, burst)],
    burst.slice(-3).map((row) => row.key),
  );
});

test('only a neighboring assistant reply can share the preceding quote preview', () => {
  const target = '9007199254740993';
  const question = message('2', { reply_to: target });
  const response = message('3', { reply_to: target, role: 'assistant' });
  const afterGap = message('4', {
    role: 'assistant',
    reply_to: target,
    created_at_ms: noon + 6 * minute,
  });
  const rows = timeline([message('1', { reply_to: target }), question, response, afterGap]);
  assert.deepEqual(
    rows.map((row) => row.kind === 'message' && row.quoteId),
    [target, target, null, target],
  );
  assert.equal(response.reply_to, target);
  const [single] = timeline([response]);
  assert.equal(single.kind === 'message' && single.quoteId, target);
});

test('date breaks cover the exact gap, a clock reversal and a local midnight', () => {
  const midnight = new Date(2026, 4, 21).getTime();
  const dates = [noon, noon + 5 * minute - 1, noon + 10 * minute - 1, noon, midnight - 1, midnight];
  const rows = timeline(
    dates.map((date, index) => message(String(index), { created_at_ms: date })),
  );
  assert.deepEqual(
    rows.map((row) => row.kind === 'message' && row.showDate),
    [true, false, true, true, true, true],
  );
});

test('local date labels use the previous calendar day across a change of year', () => {
  const now = new Date(2026, 0, 1, 0, 1).getTime();
  for (const language of ['en', 'zh-Hans'] as const) {
    const clock = conversationClock(language);
    const t = translator(language);
    const previous = now - 2 * minute;
    assert.equal(clock.group(previous, now), t('yesterdayAt', { time: clock.time(previous) }));
    assert.equal(clock.group(now, now), t('todayAt', { time: clock.time(now) }));
    assert.match(clock.group(now - 3 * 24 * 60 * minute, now), /2025/);
  }
});

test('working replies stay outside the delivery rows through split messages and pending sends', () => {
  const live: Turn = {
    turn_id: '12',
    trigger_event_ids: ['1', '2'],
    failed: false,
    steps: [],
    steps_truncated: false,
    has_other_triggers: false,
  };
  const failed = { ...live, turn_id: '11', failed: true };
  const hidden = { ...live, turn_id: '13', trigger_event_ids: ['0'] };
  const messages = [message('1'), message('2')];
  const project = (turns: Turn[], pending: Pending[] = []) =>
    conversationTimeline({ messages, pending, turns, cancellable_turn_ids: [] }, []);
  const first = project([failed, live]);
  assert.equal(first.preparingReply, true);
  assert.deepEqual(first.rows, project([live, failed]).rows);
  assert.deepEqual(first.rows, project([]).rows);
  messages.push(message('3', { role: 'assistant' }));
  const split = project([live, { ...live, turn_id: '14', trigger_event_ids: ['1'] }]);
  assert.equal(split.preparingReply, true);
  assert.deepEqual([...arrivingRows(first.rows, split.rows)], ['event/3']);
  messages.push(message('4', { role: 'assistant' }));
  const pending = project([live], [queued('5')]);
  assert.equal(pending.preparingReply, true);
  assert.equal(pending.rows.at(-1)?.key, 'local/5');
  assert.equal(project([]).preparingReply, false);
  const stopped = project([failed, hidden]);
  assert.equal(stopped.preparingReply, false);
  assert.deepEqual(
    stopped.rows.filter((row) => row.kind === 'message' && row.replyFailed).map((row) => row.key),
    ['event/2'],
  );
  assert.equal(project([hidden]).preparingReply, false);
});

test('connection details report delayed activity without disabling a live conversation', () => {
  const snapshot: Parameters<typeof connectionSummary>[0] = {
    environment: {
      network: 'online',
      data: 'connected',
      signal: 'reconnecting',
      planes: { control: true, data: true },
    },
    history: { synchronization: 'current' },
  };
  assert.equal(conversationStatus(snapshot), 'connected');
  assert.equal(connectionSummary(snapshot), 'activityDelayed');
  snapshot.environment.planes.control = false;
  assert.equal(connectionSummary(snapshot), 'connected');
  snapshot.history.synchronization = 'pending';
  assert.equal(connectionSummary(snapshot), 'awaitingSync');
  snapshot.environment.network = 'offline';
  assert.equal(connectionSummary(snapshot), 'offline');
});
