// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  AnswerController,
  type AnswerElement,
  type AnswerRequest,
  type AnswerView,
  answerLayout,
  chartGeometry,
  elementKey,
  fieldValue,
  sliderValue,
} from '@o-machine/interactive-answers';

const occurrence = { document_id: 'file', thread: 'main', event_id: 'event' };
const settled = () => new Promise((resolve) => setImmediate(resolve));

function result(revision: string): AnswerView {
  return {
    revision,
    elements: [],
    reset: revision === '0' ? 'initial' : 'modified',
    images: revision === '0' ? { cover: 'preview' } : {},
  };
}

test('rapid gestures coalesce within a field and preserve every discrete press', async () => {
  const sent: AnswerRequest[] = [];
  let finish!: (view: AnswerView) => void;
  const controller = new AnswerController(occurrence, (request) => {
    sent.push(request);
    return new Promise((resolve) => {
      finish = resolve;
    });
  });
  const unsubscribe = controller.subscribe(() => {});
  controller.open();
  controller.open();
  assert.equal(sent.length, 1);
  finish(result('0'));
  await settled();
  for (const value of [1, 2, 3]) controller.update({ type: 'change', id: 'qty', value });
  controller.update({ type: 'press', id: 'add' });
  controller.update({ type: 'press', id: 'add' });
  controller.update({ type: 'change', id: 'qty', value: 4 });
  for (let revision = 1; revision <= 5; revision++) {
    assert.equal(sent.length, revision + 1);
    finish(result(String(revision)));
    await settled();
  }
  assert.deepEqual(
    sent.slice(1).map((r) => r.revision),
    ['0', '1', '2', '3', '4'],
  );
  assert.deepEqual(
    sent.slice(1).map((r) => r.interaction),
    [
      { type: 'change', id: 'qty', value: 1 },
      { type: 'change', id: 'qty', value: 3 },
      { type: 'press', id: 'add' },
      { type: 'press', id: 'add' },
      { type: 'change', id: 'qty', value: 4 },
    ],
  );
  assert.deepEqual(controller.getSnapshot().view?.images, { cover: 'preview' });
  assert.equal(controller.getSnapshot().busy, false);
  unsubscribe();
  controller.update({ type: 'reset' });
  assert.equal(sent.length, 6);
});

test('a lost reply requires a fresh read and cannot duplicate an action', async () => {
  const sent: AnswerRequest[] = [];
  const controller = new AnswerController(occurrence, async (request) => {
    sent.push(request);
    if (request.interaction) throw new Error('Lost reply');
    return result(sent.length === 1 ? '0' : '1');
  });
  const unsubscribe = controller.subscribe(() => {});
  controller.open();
  await settled();
  controller.update({ type: 'press', id: 'count' });
  controller.update({ type: 'press', id: 'count' });
  await settled();
  assert.equal(controller.getSnapshot().failed, true);
  controller.open();
  await settled();
  assert.equal(controller.getSnapshot().view?.revision, '1');
  assert.equal(sent.length, 3);
  assert.deepEqual(sent.at(-1), occurrence);
  unsubscribe();
});

test('invalid edits stay in the field and slider endpoints never drift', () => {
  const field = {
    type: 'NumberInput',
    id: 'qty',
    label: 'Count',
    value: 1,
    min: -2,
    max: 2,
  } as const;
  for (const text of ['-', '', '  ', '1.2.0', '1e7', '2.5'])
    assert.equal(fieldValue(field, text), undefined);
  assert.equal(fieldValue(field, '-0,4'), -0.4);
  const slider = {
    type: 'Slider',
    id: 'price',
    label: 'Price',
    value: 0,
    min: -1,
    max: 1,
    step: 0.1,
  } as const;
  assert.deepEqual(
    [-1, 0.15, 0.5, 0.65, 1.4].map((ratio) => sliderValue(slider, ratio)),
    [-1, -0.7, 0, 0.3, 1],
  );
  const { baseline, marks } = chartGeometry([
    { label: 'A', value: -2 },
    { label: 'B', value: 2 },
  ]);
  assert.ok(marks[0].y > baseline && marks[1].y < baseline);
  assert.ok(Number.isFinite(chartGeometry([{ label: 'C', value: 0 }]).marks[0].y));
});

test('only a trailing draft becomes a footer and task identity includes the revision', () => {
  const reply: AnswerElement = { type: 'Continue', message: 'Review' };
  const task: AnswerElement = { type: 'CompleteTodo', bot: 'a', item: 1, revision: '1' };
  const section: AnswerElement = { type: 'Section', label: 'Choose', children: [reply] };
  const summary: AnswerElement = { type: 'Text', text: 'A plan' };
  assert.deepEqual(answerLayout([summary, section, task, reply], false), {
    body: [summary],
    reply: undefined,
  });
  assert.deepEqual(answerLayout([{ type: 'Stack', children: [section, reply] }], true), {
    body: [section],
    reply,
  });
  assert.notEqual(elementKey(task, 0), elementKey({ ...task, revision: '2' }, 0));
});
