// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { BotHistoryCursor } from '../../src/bridge/botReading';
import type { BotRow, Part, Phase, Step } from '../../src/bridge/types';
import {
  type BotProcess,
  botDisplayParts,
  botItems,
  botMessageStyle,
  groupSteps,
  processSummary,
  stepLabel,
} from '../../src/features/chat/timeline/botConversation';
import { translator } from '../../src/i18n/locale';

const en = translator('en');
const zh = translator('zh-Hans');
const thought: Step = { kind: 'thinking', event_id: '17' };
function action(name: string | null, phase: Phase | null = 'succeeded'): Step {
  return {
    kind: 'capability',
    name,
    phase,
    call_event_id: null,
    result_event_id: null,
    elapsed_ms: null,
  };
}
function process(...steps: Step[]): BotProcess {
  return { kind: 'process', first_event_id: null, interrupted: false, steps };
}

test('the Bot speaks on the left and all outside input uses a light right bubble', () => {
  for (const origin of ['foreground', 'extension', 'other_source', 'other_bot'] as const) {
    const style = botMessageStyle(origin);
    assert.equal(style.incoming, false);
    assert.ok(style.label);
    assert.ok(zh(style.label).length <= 8);
  }
  assert.deepEqual(botMessageStyle('this_device'), { incoming: false, label: undefined });
  assert.deepEqual(botMessageStyle('assistant'), { incoming: true, label: undefined });
});

test('a matching delegated picture replaces only its redundant inline annotation', () => {
  const id = `sha256:${'b'.repeat(64)}`;
  const original = `看图（blob ID: ${id}）用中文回答`;
  const message: BotRow = {
    kind: 'message',
    origin: 'foreground',
    event_id: '73',
    created_at_ms: 1,
    interrupted: false,
    parts: [
      { kind: 'text', text: original },
      { kind: 'blob', blob: { blob_id: id, name: 'colors.png', mime: 'image/png' } },
    ],
  };
  assert.deepEqual(botDisplayParts(message, zh, false)[0], {
    kind: 'text',
    text: '看图用中文回答',
  });
  assert.deepEqual(message.parts[0], { kind: 'text', text: original });
  for (const origin of ['assistant', 'this_device', 'other_source', 'extension'] as const) {
    assert.equal(botDisplayParts({ ...message, origin }, zh, false), message.parts);
  }
  assert.equal(botDisplayParts(message, zh, true), message.parts);
  for (const text of [
    `Use ${id}`,
    `（blob ID: ${id})`,
    `(blob ${id}0)`,
    `(blob ${id} or others)`,
  ]) {
    const parts: Part[] = [{ kind: 'text', text }, message.parts[1]];
    assert.deepEqual(botDisplayParts({ ...message, parts }, zh, false), parts);
  }
});

test('a caption made only of matched picture references remains expandable without showing hashes', () => {
  const ids = ['a', 'b'].map((digit) => `sha256:${digit.repeat(64)}`);
  const photos = ids.map(
    (blob_id): Part => ({
      kind: 'blob',
      blob: { blob_id, name: 'reference.jpg', mime: 'image/jpeg' },
    }),
  );
  for (const text of [`(blob ${ids[0]})`, ` （blob ID：${ids[0]}）\n(blob ${ids[1]}) `]) {
    const message: BotRow = {
      kind: 'message',
      origin: 'other_bot',
      event_id: '76',
      created_at_ms: 1,
      interrupted: false,
      parts: [{ kind: 'text', text }, ...photos],
    };
    for (const translate of [en, zh]) {
      assert.deepEqual(botDisplayParts(message, translate, false), [
        { kind: 'text', text: translate('attachmentReference') },
        ...photos,
      ]);
      assert.equal(botDisplayParts(message, translate, true), message.parts);
      assert.deepEqual(message.parts[0], { kind: 'text', text });
    }
  }
});

test('a delegated reference without its picture stays discoverable and expands losslessly', () => {
  const id = `sha256:${'a'.repeat(64)}`;
  const text = `核对这张图（blob ${id}），保持原文。`;
  const message: BotRow = {
    kind: 'message',
    origin: 'foreground',
    event_id: '74',
    created_at_ms: 1,
    interrupted: false,
    parts: [{ kind: 'text', text }],
  };
  assert.deepEqual(botDisplayParts(message, zh, false), [
    { kind: 'text', text: '核对这张图（附件引用），保持原文。' },
  ]);
  assert.equal(botDisplayParts(message, zh, true), message.parts);
  assert.deepEqual(message.parts[0], { kind: 'text', text });
  const another: Part = {
    kind: 'blob',
    blob: { blob_id: `sha256:${'c'.repeat(64)}`, name: 'other.png', mime: 'image/png' },
  };
  const parts: Part[] = [{ kind: 'text', text: `Check (blob ID: ${id})` }, another];
  assert.deepEqual(botDisplayParts({ ...message, origin: 'other_bot', parts }, en, false), [
    { kind: 'text', text: 'Check (attachment reference)' },
    another,
  ]);
});

test('the open process follows its preceding event while a live tool call commits', () => {
  const input: BotRow = {
    kind: 'message',
    origin: 'this_device',
    event_id: '40',
    created_at_ms: 1,
    parts: [],
    interrupted: false,
  };
  const live = process(action('talk', 'running'));
  const saved = { ...live, first_event_id: '41' };
  const older = { ...input, event_id: '20' };
  const other = { ...input, event_id: '45' };
  const selected = botItems([input, live])[1].key;
  const paged = botItems([older, input, saved, other, live]);
  assert.equal(paged[2].key, selected);
  assert.notEqual(paged[4].key, selected);
  assert.equal(new Set(paged.map((item) => item.key)).size, paged.length);
});

test('do not turn an old thought into live activity or a promised disclosure', () => {
  assert.deepEqual(processSummary(process(thought), en), {
    label: 'Thoughts',
    active: false,
    expandable: false,
    failures: 0,
  });
  const activity = process({ ...thought, event_id: null });
  assert.equal(processSummary(activity, zh).active, true);
  assert.equal(processSummary({ ...activity, interrupted: true }, zh).active, false);
});

test('group only adjacent known calls without losing partial failure or result order', () => {
  const steps = [
    thought,
    action('talk'),
    action('talk', 'failed'),
    action('read_blob'),
    action('talk', null),
    action(null),
    action(null),
  ];
  const groups = groupSteps(steps);
  assert.deepEqual(
    groups.map((group) => group.steps.length),
    [1, 2, 1, 1, 1, 1],
  );
  assert.deepEqual(
    groups.flatMap((group) => group.steps),
    steps,
  );
  assert.deepEqual(processSummary(process(...steps), zh), {
    label: '6 项操作',
    expandable: true,
    active: false,
    failures: 1,
  });
  assert.equal(stepLabel(action('ext_custom__read_blob'), en), 'ext_custom__read_blob');
  assert.equal(
    processSummary(process(...steps, action('read_blob', 'running')), zh).label,
    zh('stepReadFile'),
  );
  assert.equal(processSummary(process(action('send', 'staged')), en).active, true);
});

test('jump wins during paging and runs before the next older request', async () => {
  const calls: string[] = [];
  let finish!: (value: string) => void;
  const cursor = new BotHistoryCursor(async (action) => {
    calls.push(action);
    return calls.length === 1
      ? new Promise<string>((resolve) => {
          finish = resolve;
        })
      : null;
  });
  const first = cursor.earlier();
  await Promise.resolve();
  const reset = cursor.latest();
  const second = cursor.earlier();
  finish('{"bot_id":"old"}');
  assert.equal(await first, undefined);
  await Promise.all([reset, second]);
  assert.deepEqual(calls, ['earlier', 'latest', 'earlier']);
});

test('a failed earlier page cannot swallow a jump or reset a subsequent opening', async () => {
  const calls: string[] = [];
  const cursor = new BotHistoryCursor(async (action) => {
    calls.push(action);
    if (action === 'earlier') throw new Error('connection');
    return null;
  });
  const loading = cursor.earlier();
  await Promise.resolve();
  await cursor.latest();
  assert.equal(await loading, undefined);
  const queued = cursor.earlier();
  cursor.close();
  await queued;
  assert.deepEqual(calls, ['earlier', 'latest']);
});
