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
  barSegment,
  chartGeometry,
  diagramGeometry,
  elementKey,
  fieldValue,
  groupPaths,
  nearestPoint,
  needsFullRow,
  pointDescription,
  previewBars,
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

test('a transport retry keeps a settled answer and directs later edits to the new connection', async () => {
  const original: AnswerRequest[] = [];
  const resumed: AnswerRequest[] = [];
  const controller = new AnswerController(occurrence, async (request) => {
    original.push(request);
    return result('0');
  });
  const unsubscribe = controller.subscribe(() => {});
  controller.open();
  await settled();
  const before = controller.getSnapshot();
  controller.reconnect(async (request) => {
    resumed.push(request);
    return result('1');
  });
  controller.open();
  assert.equal(controller.getSnapshot(), before);
  const interaction = { type: 'change', id: 'count', value: 8 } as const;
  controller.update(interaction);
  await settled();
  assert.deepEqual(original, [occurrence]);
  assert.deepEqual(resumed, [{ ...occurrence, interaction, revision: '0' }]);
  assert.equal(controller.getSnapshot().view?.revision, '1');
  assert.deepEqual(controller.getSnapshot().view?.images, { cover: 'preview' });
  unsubscribe();
});

test('a transport retry reconciles an uncertain edit without replaying or accepting late replies', async () => {
  for (const outcome of ['saved', 'lost']) {
    let finish!: () => void;
    const controller = new AnswerController(occurrence, async (request) => {
      if (!request.interaction) return result('0');
      return new Promise<AnswerView>((resolve, reject) => {
        finish = () => (outcome === 'saved' ? resolve(result('1')) : reject(new Error('lost')));
      });
    });
    const unsubscribe = controller.subscribe(() => {});
    controller.open();
    await settled();
    controller.update({ type: 'press', id: 'add' });
    controller.update({ type: 'press', id: 'add' });
    const resumed: AnswerRequest[] = [];
    controller.reconnect(async (request) => {
      resumed.push(request);
      return result('2');
    });
    await settled();
    finish();
    await settled();
    assert.deepEqual(resumed, [occurrence]);
    assert.equal(controller.getSnapshot().view?.revision, '2');
    assert.equal(controller.getSnapshot().failed, false);
    unsubscribe();
  }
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
  const { baseline, marks } = chartGeometry({
    type: 'Chart',
    style: 'bar',
    points: [
      { label: 'A', value: -2 },
      { label: 'B', value: 2 },
    ],
  });
  assert.ok(marks[0].readings[0].y > baseline && marks[1].readings[0].y < baseline);
  assert.deepEqual(barSegment(marks[0].readings[0].y, baseline), { left: '0%', width: '50%' });
  assert.deepEqual(barSegment(marks[1].readings[0].y, baseline), { left: '50%', width: '50%' });
  assert.ok(
    Number.isFinite(
      chartGeometry({ type: 'Chart', style: 'bar', points: [{ label: 'C', value: 0 }] }).marks[0]
        .readings[0].y,
    ),
  );
});

test('paired trends use one scale and scrubbing the full width reaches every sample', () => {
  const chart: AnswerElement = {
    type: 'Chart',
    style: 'line',
    points: [
      { label: 'Mon', value: 96 },
      { label: 'Tue', value: 97 },
      { label: 'Wed', value: 98 },
    ],
    comparison: { primary: null, others: [{ name: 'Plan', values: [94, 96, 98] }] },
  };
  const { low, high, marks } = chartGeometry(chart);
  assert.deepEqual([low, high], [94, 98]);
  assert.deepEqual(
    marks.map((mark) => [mark.x, ...mark.readings.map((reading) => reading.y)]),
    [
      [0, 50, 100],
      [50, 25, 50],
      [100, 0, 0],
    ],
  );
  assert.equal(pointDescription(chart, 1, 'Actual'), 'Tue, Actual 97, Plan 96');
  assert.deepEqual(
    [-1, 0, 0.51, 0.77, 2].map((f) => nearestPoint(f, marks)),
    [0, 0, 1, 2, 2],
  );
  const full = chartGeometry({
    type: 'Chart',
    style: 'line',
    points: Array.from({ length: 64 }, (_, i) => ({ label: String(i), value: i })),
  });
  for (let i = 0; i < 64; i++) assert.equal(nearestPoint(i / 63, full.marks), i);
  assert.equal(nearestPoint(0.9, [{ x: 50 }]), 0);
  const uneven = chartGeometry({ ...chart, positions: [2, 3, 12] });
  assert.deepEqual(
    uneven.marks.map((mark) => mark.x),
    [0, 10, 100],
  );
  assert.equal(nearestPoint(0.09, uneven.marks), 1);
  assert.equal(nearestPoint(0.62, uneven.marks), 2);
  assert.equal(needsFullRow({ type: 'Section', label: 'Yields', children: [chart] }), true);
  assert.equal(needsFullRow({ type: 'Metric', label: 'Hits', value: '20' }), false);
});

test('three prices share one scale, a sample location and distinct non-color cues', () => {
  const chart: AnswerElement = {
    type: 'Chart',
    style: 'line',
    points: [
      { label: '3', value: 420 },
      { label: '6', value: 420 },
      { label: '12', value: 420 },
    ],
    comparison: {
      primary: 'A',
      others: [
        { name: 'B', values: [225, 450, 900] },
        { name: 'C', values: [448, 556, 772] },
      ],
    },
    positions: [3, 6, 12],
    selected_index: 1,
  };
  const { low, high, marks, series } = chartGeometry(chart);
  assert.deepEqual([low, high], [225, 900]);
  assert.equal(new Set(series.map((s) => s.dash)).size, 3);
  assert.equal(new Set(marks[1].readings.map((r) => r.marker)).size, 3);
  assert.deepEqual(
    marks[1].readings.map((r) => r.value),
    [420, 450, 556],
  );
  for (const line of series) assert.equal(line.samples[1].x, marks[1].x);
  assert.equal(pointDescription(chart, 1, 'Price'), '6, A 420, B 450, C 556');
});

test('flat lines stay centered and paired bars keep their zero even for losses', () => {
  const points = [
    { label: 'A', value: -12 },
    { label: 'B', value: -12 },
  ];
  const flat = chartGeometry({ type: 'Chart', style: 'line', points });
  assert.deepEqual(
    flat.marks.map((p) => p.readings[0].y),
    [50, 50],
  );
  const bars = chartGeometry({
    type: 'Chart',
    style: 'bar',
    points,
    comparison: { primary: 'Now', others: [{ name: 'Prior', values: [4, -4] }] },
  });
  assert.equal(bars.baseline, 25);
  assert.deepEqual(barSegment(bars.marks[0].readings[0].y, bars.baseline), {
    left: '0%',
    width: '75%',
  });
  assert.deepEqual(barSegment(bars.marks[0].readings[1].y, bars.baseline), {
    left: '75%',
    width: '25%',
  });
  assert.equal(chartGeometry({ type: 'Chart', style: 'line', points: [] }).marks.length, 0);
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

test('paths in one figure keep a common plane, captions and local highlighting', () => {
  const beam: AnswerElement = {
    type: 'Path',
    label: 'Beam',
    points: [
      [8, 60],
      [92, 40],
    ],
  };
  const pivot: AnswerElement = {
    type: 'Path',
    label: 'Pivot',
    points: [
      [50, 50],
      [42, 90],
      [58, 90],
      [50, 50],
    ],
  };
  const label: AnswerElement = { type: 'Text', text: 'A second view' };
  const layout = groupPaths([beam, pivot, label, beam], false);
  assert.equal(layout.length, 3);
  const figure = layout[0];
  assert.ok(figure.type === 'Diagram');
  assert.equal(needsFullRow(figure), true);
  const joined = diagramGeometry(figure.paths);
  assert.equal(joined.caption, 'Beam · Pivot');
  assert.equal(joined.compact, false);
  const ground: AnswerElement = {
    type: 'Path',
    label: 'Ground',
    points: [
      [5, 90],
      [95, 90],
    ],
  };
  const compact = diagramGeometry([ground, pivot]);
  assert.equal(compact.viewBox, '-2 48 104 54');
  assert.equal(diagramGeometry([ground, beam]).compact, false);
  assert.deepEqual(
    joined.lines.map((line) => line.closed),
    [false, true],
  );
  const focused = diagramGeometry(figure.paths, joined.lines[1].key);
  assert.equal(focused.viewBox, joined.viewBox);
  assert.equal(focused.lines[1].points, joined.lines[1].points);
  assert.equal(focused.lines[1].selected, true);
  assert.equal(focused.lines[1].prominent, true);
  assert.ok(focused.lines[0].opacity < 1 && focused.lines[0].opacity > 0);
  assert.deepEqual(diagramGeometry(figure.paths, 'unavailable'), joined);
  assert.equal(groupPaths([beam, pivot], true).length, 2);
  assert.deepEqual(groupPaths([beam, pivot], false), [figure]);
});

test('a compact bar chart keeps the selected observation visible and ordered', () => {
  const indices = Array.from({ length: 15 }, (_, i) => i);
  assert.deepEqual(previewBars(indices, undefined, false), [0, 1, 2, 3, 4, 5]);
  assert.deepEqual(previewBars(indices, 8, false), [5, 6, 7, 8, 9, 10]);
  assert.deepEqual(previewBars(indices, 14, false), [9, 10, 11, 12, 13, 14]);
  assert.deepEqual(previewBars(indices, 14, true), indices);
});
