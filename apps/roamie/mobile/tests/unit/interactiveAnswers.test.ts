// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  type AnswerChart,
  AnswerController,
  type AnswerElement,
  type AnswerRequest,
  type AnswerView,
  answerLayout,
  barSegment,
  chartGeometry,
  elementKey,
  fieldValue,
  figureGeometry,
  fitsThreeColumns,
  groupElements,
  isShortValue,
  nearestPoint,
  needsFullRow,
  partAt,
  partOpacity,
  pointDescription,
  previewBars,
  sliderValue,
  usesBarColumns,
  usesSegments,
  usesStackedReadings,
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

test('a late failure after the same connection recovered gets one read and no repeated edit', async () => {
  for (const readSucceeds of [true, false]) {
    const requests: AnswerRequest[] = [];
    let fail!: () => void;
    const send = async (request: AnswerRequest) => {
      requests.push(request);
      if (requests.length === 1) return result('0');
      if (requests.length === 2)
        return new Promise<AnswerView>((_, reject) => {
          fail = () => reject(new Error('connection interrupted'));
        });
      if (!readSucceeds && requests.length === 3) throw new Error('read failed');
      return result('1');
    };
    const controller = new AnswerController(occurrence, send);
    const unsubscribe = controller.subscribe(() => {});
    controller.open();
    await settled();
    const interaction = { type: 'press', id: 'add' } as const;
    controller.update(interaction);
    controller.update(interaction);
    controller.observe(send, true, false);
    controller.observe(send, true, true);
    fail();
    await settled();
    assert.deepEqual(requests, [
      occurrence,
      { ...occurrence, interaction, revision: '0' },
      occurrence,
    ]);
    assert.equal(controller.getSnapshot().failed, !readSucceeds);
    assert.equal(controller.getSnapshot().busy, false);
    unsubscribe();
  }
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

test('a failed card retries on a new connection only when visible', async () => {
  const controller = new AnswerController(occurrence, async () => {
    throw new Error('offline');
  });
  const unsubscribe = controller.subscribe(() => {});
  controller.open();
  await settled();
  assert.equal(controller.getSnapshot().failed, true);
  const reads: AnswerRequest[] = [];
  controller.reconnect(async (request) => {
    reads.push(request);
    return result('0');
  }, false);
  await settled();
  assert.equal(reads.length, 0);
  controller.reconnect(async (request) => {
    reads.push(request);
    return result('0');
  });
  await settled();
  assert.deepEqual(reads, [occurrence]);
  assert.equal(controller.getSnapshot().failed, false);
  unsubscribe();
});

test('leaving the viewport cancels deferred reads and a visible retry uses the current link', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const reads: AnswerRequest[] = [];
  const send = async (input: AnswerRequest) => {
    reads.push(input);
    if (reads.length === 1) throw new Error('offline');
    return result('0');
  };
  const controller = new AnswerController(occurrence, send);
  const unsubscribe = controller.subscribe(() => {});
  for (let i = 0; i < 20; i++) controller.observe(send, true, true)?.();
  controller.observe(send, false, true);
  t.mock.timers.tick(200);
  await settled();
  assert.equal(reads.length, 0);
  controller.open();
  await settled();
  assert.equal(controller.getSnapshot().failed, true);
  assert.equal(controller.observe(send, true, false), undefined);
  controller.observe(send, true, true);
  t.mock.timers.tick(200);
  await settled();
  assert.deepEqual(reads, [occurrence, occurrence]);
  assert.equal(controller.getSnapshot().failed, false);
  unsubscribe();
});

test('only a settled change can reset and invalidate pending field text once', async () => {
  const requests: AnswerRequest[] = [];
  const controller = new AnswerController(occurrence, async (request) => {
    requests.push(request);
    return result(request.interaction?.type === 'change' ? '1' : '0');
  });
  const unsubscribe = controller.subscribe(() => {});
  controller.open();
  await settled();
  controller.update({ type: 'reset' });
  controller.update({ type: 'change', id: 'qty', value: 2 });
  controller.update({ type: 'reset' });
  await settled();
  assert.equal(controller.getSnapshot().inputEpoch, 0);
  controller.update({ type: 'reset' });
  controller.update({ type: 'reset' });
  await settled();
  assert.equal(controller.getSnapshot().inputEpoch, 1);
  assert.deepEqual(
    requests.map((r) => r.interaction?.type),
    [undefined, 'change', 'reset'],
  );
  unsubscribe();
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
  assert.equal(new Set(marks[1].readings.map((r) => r.color)).size, 3);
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
    expandedBody: [summary],
    reply: undefined,
    lead: undefined,
    inset: false,
    expandable: false,
    zoomable: false,
  });
  assert.deepEqual(answerLayout([{ type: 'Stack', children: [section, reply] }], true), {
    body: [section],
    expandedBody: [section],
    reply,
    lead: undefined,
    inset: false,
    expandable: false,
    zoomable: false,
  });
  assert.notEqual(elementKey(task, 0), elementKey({ ...task, revision: '2' }, 0));
});

test('short metrics stay together without moving controls or changing explicit rows', () => {
  const winner: AnswerElement = { type: 'Metric', label: '更划算', value: 'A' };
  const total: AnswerElement = { type: 'Metric', label: '合计', value: '96 元' };
  const gap: AnswerElement = { type: 'Metric', label: '差额', value: '36 元' };
  const summary = [winner, total, gap];
  assert.equal(isShortValue('¥2,341'), true);
  assert.equal(isShortValue('B: 1/8 turn = 45° counterclockwise'), false);
  assert.equal(isShortValue('多个结果需要放在一起说明'), false);
  assert.equal(fitsThreeColumns(summary), true);
  assert.equal(fitsThreeColumns([winner, total, { ...gap, value: 'Already included' }]), false);
  const chart: AnswerElement = { type: 'Chart', style: 'line', points: [] };
  const { body, lead } = answerLayout([...summary, chart], true);
  assert.equal(lead, undefined);
  assert.deepEqual(groupElements(body, false), [{ type: 'Grid', children: summary }, chart]);
  assert.deepEqual(groupElements(summary, true), summary);
  assert.equal(answerLayout([winner, chart], true).lead, winner);
  assert.deepEqual(groupElements([winner, chart, gap], false), [winner, chart, gap]);
});

test('expanded drawings retain exploration but never duplicate business actions', () => {
  const toggle: AnswerElement = { type: 'Toggle', id: 'show', label: 'Compare', value: false };
  const action: AnswerElement = { type: 'CompleteTodo', bot: 'a', item: 1, revision: '1' };
  const draft: AnswerElement = { type: 'Continue', message: 'Please check' };
  const image: AnswerElement = { type: 'Image', label: 'Track', source: 'track' };
  const section: AnswerElement = { type: 'Details', label: 'Review', children: [action, draft] };
  const { body, expandedBody } = answerLayout([section, toggle, image], true);
  assert.deepEqual(body, [section, toggle, image]);
  assert.deepEqual(expandedBody, [toggle, image]);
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
  const layout = groupElements([beam, pivot, label, beam], false);
  assert.equal(layout.length, 3);
  const figure = layout[0];
  assert.ok(figure.type === 'Diagram');
  assert.equal(needsFullRow(figure), true);
  const joined = figureGeometry(figure);
  assert.equal(joined.description, 'Beam · Pivot');
  assert.equal(joined.height, 104);
  const ground: AnswerElement = {
    type: 'Path',
    label: 'Ground',
    points: [
      [5, 90],
      [95, 90],
    ],
  };
  const compact = figureGeometry({ type: 'Diagram', paths: [ground, pivot] });
  assert.equal(compact.height, 54);
  assert.equal(figureGeometry({ type: 'Diagram', paths: [ground, beam] }).height, 104);
  assert.deepEqual(
    joined.regions.map((region) => region.filled),
    [false, true],
  );
  const selected = partAt(joined, 52, 82, 104, 104, 2);
  assert.equal(selected, joined.parts[1].id);
  assert.equal(partOpacity(joined.marks[1], selected), 1);
  assert.ok(
    partOpacity(joined.marks[0], selected) < 1 && partOpacity(joined.marks[0], selected) > 0,
  );
  assert.equal(groupElements([beam, pivot], true).length, 2);
  assert.deepEqual(groupElements([beam, pivot], false), [figure]);
});

test('aligned comparisons share a legend only when labels and numbers fit', () => {
  const comparison = { primary: 'East', others: [{ name: 'West', values: [91, 95] }] };
  const points = [
    { label: '第 1 周', value: 92 },
    { label: '第 2 周', value: 93 },
  ];
  const chart: AnswerElement = { type: 'Chart', style: 'bar', comparison, points };
  assert.equal(usesBarColumns(chartGeometry(chart).marks), true);
  assert.equal(usesBarColumns(chartGeometry({ ...chart, comparison: undefined }).marks), false);
  assert.equal(
    usesBarColumns(
      chartGeometry({ ...chart, points: [points[0], { label: '首次参与调查的比例', value: 96 }] })
        .marks,
    ),
    false,
  );
  assert.equal(
    usesBarColumns(
      chartGeometry({ ...chart, points: [points[0], { label: 'Q2', value: 3_000_000 }] }).marks,
    ),
    false,
  );
});

test('long legends keep a steady height as the inspected point gains a digit', () => {
  const points = [
    { label: '7', value: 84 },
    { label: '10', value: 120 },
  ];
  const chart: AnswerChart = {
    type: 'Chart',
    style: 'line',
    points,
    comparison: {
      primary: 'Option A: 12 per trip',
      others: [{ name: 'Option B: 48 + 4 per trip', values: [76, 88] }],
    },
  };
  for (const selected_index of [0, 1])
    assert.ok(usesStackedReadings(chartGeometry({ ...chart, selected_index })));
  const short = { primary: '按次', others: [{ name: '通票', values: [76, 88] }] };
  assert.equal(usesStackedReadings(chartGeometry({ ...chart, comparison: short })), false);
  const medium = { primary: 'Ordinary', others: [{ name: 'Pass', values: [76, 88] }] };
  const readings = chartGeometry({ ...chart, comparison: medium });
  assert.equal(usesStackedReadings(readings), false);
  assert.equal(usesStackedReadings(readings, true), true);
});

test('a compact bar chart keeps the selected observation visible and ordered', () => {
  const indices = Array.from({ length: 15 }, (_, i) => i);
  assert.deepEqual(previewBars(indices, undefined, false), [0, 1, 2, 3, 4, 5]);
  assert.deepEqual(previewBars(indices, 8, false), [5, 6, 7, 8, 9, 10]);
  assert.deepEqual(previewBars(indices, 14, false), [9, 10, 11, 12, 13, 14]);
  assert.deepEqual(previewBars(indices, 14, true), indices);
});

test('the native illustration and tap target share nested rotations, scale and letterboxing', () => {
  const geometry = figureGeometry({
    type: 'Drawing',
    label: 'Inspection',
    scene: {
      width: 320,
      height: 180,
      shapes: [
        {
          type: 'group',
          translate: [120, 80],
          rotate: 90,
          shapes: [
            {
              type: 'group',
              label: 'Valve',
              note: 'Quarter turn',
              translate: [5, 10],
              scale: 2,
              shapes: [
                { type: 'arrow', from: [0, 0], to: [20, 0] },
                { type: 'text', x: 12, y: 4, text: 'valve' },
              ],
            },
          ],
        },
        {
          type: 'rect',
          x: 220,
          y: 30,
          width: 60,
          height: 56,
          radius: 4,
          fill: 'blue',
          label: 'Tank',
        },
        { type: 'dimension', from: [160, 160], to: [270, 160], text: '1 m' },
      ],
    },
  });
  assert.deepEqual(
    geometry.parts.map(({ label }) => label),
    ['Valve', 'Tank'],
  );
  assert.deepEqual(geometry.regions[0].points, [
    [110, 85],
    [110, 125],
  ]);
  assert.equal(partAt(geometry, 110, 100, 320, 180), 'Valve');
  assert.equal(partAt(geometry, 220, 340, 640, 640), 'Valve');
  assert.equal(partAt(geometry, 500, 254, 640, 640), 'Tank');
  assert.equal(partAt(geometry, 110, 20, 320, 180), undefined);
  assert.equal(partAt(geometry, 0, 0, 0, 0), undefined);
  assert.equal(geometry.marks.filter((mark) => mark.kind === 'text').length, 2);
});

test('dimension labels and their hit targets stay inside a narrow drawing', () => {
  const figure = figureGeometry({
    type: 'Drawing',
    label: 'Ramp and platform',
    scene: {
      width: 340,
      height: 238,
      shapes: [
        { type: 'dimension', from: [318, 137], to: [318, 192], text: '1.2 m', label: 'Height' },
        { type: 'dimension', from: [204, 153], to: [29, 208], text: '4 m', label: 'Length' },
        { type: 'dimension', from: [10, 30], to: [10, 90], text: '60 cm' },
        { type: 'text', x: 337, y: 8, text: '出口', label: 'Exit' },
        { type: 'text', x: -80, y: 10, text: 'Offstage' },
      ],
    },
  });
  const [height, length, left, exit, hidden] = figure.marks.filter((mark) => mark.kind === 'text');
  assert.equal(height.anchor, 'end');
  assert.ok(height.x < 318);
  assert.equal(partAt(figure, 287, 165, 340, 238, 3), 'Height');
  assert.ok(length.y > 181 && length.rotation < 0 && length.rotation > -45);
  assert.equal(left.anchor, 'start');
  assert.ok(left.x > 10);
  assert.ok(exit.x < 327 && exit.y > 10);
  assert.equal(partAt(figure, 320, 9, 340, 238, 3), 'Exit');
  assert.equal(hidden.x, -80);
});

test('curves, arcs and fills keep their hit areas when a drawing is enlarged', () => {
  const geometry = figureGeometry({
    type: 'Drawing',
    label: 'Flow',
    scene: {
      width: 320,
      height: 160,
      shapes: [
        { type: 'ellipse', cx: 42, cy: 80, rx: 35, ry: 16, fill: 'green', label: 'A' },
        {
          type: 'curve',
          points: [
            [100, 100],
            [150, 0],
            [200, 100],
          ],
          label: 'B',
          arrow: true,
        },
        { type: 'arc', cx: 256, cy: 100, r: 40, start: -90, end: 0, arrow: true, label: 'C' },
        {
          type: 'polygon',
          points: [
            [0, 0],
            [80, 0],
            [80, 40],
          ],
          fill: 'blue',
          label: 'D',
        },
      ],
    },
  });
  for (const scale of [1, 2, 4]) {
    const at = (x: number, y: number) =>
      partAt(geometry, x * scale, y * scale, 320 * scale, 160 * scale, 3);
    assert.equal(at(40, 80), 'A');
    assert.equal(at(150, 50), 'B');
    assert.equal(at(296, 100), 'C');
    assert.equal(at(50, 8), 'D');
    assert.equal(at(200, 25), undefined);
  }
  for (const mark of geometry.marks)
    if (mark.kind === 'path') assert.doesNotMatch(mark.path, /NaN|Infinity|undefined/);
});

test('captions remain selectable across their baseline and hidden strokes cannot steal taps', () => {
  const figure = figureGeometry({
    type: 'Drawing',
    label: 'Motion',
    scene: {
      width: 320,
      height: 210,
      shapes: [
        { type: 'text', x: 190, y: 22, anchor: 'end', text: '轮轴位置', size: 14, label: 'Axle' },
        {
          type: 'group',
          rotate: 90,
          translate: [55, 40],
          shapes: [
            { type: 'text', x: 0, y: 0, text: 'Direction', anchor: 'start', label: 'Arrow' },
          ],
        },
        { type: 'line', from: [0, 17], to: [200, 17], label: 'Invisible', color: 'none' },
        { type: 'line', from: [0, 17], to: [200, 17], label: 'Transparent', opacity: 0 },
      ],
    },
  });
  assert.equal(partAt(figure, 140, 17, 320, 210, 2), 'Axle');
  assert.equal(partAt(figure, 59, 95, 320, 210, 2), 'Arrow');
  assert.equal(partAt(figure, 20, 17, 320, 210, 2), undefined);
});

test('short alternatives share a segment, long choices and larger text use a picker', () => {
  const short = {
    type: 'Tabs',
    id: 'period',
    label: 'Time',
    options: ['清晨', '白天', '夜晚'],
    value: '白天',
  } as const;
  const choice = { ...short, options: [...short.options] };
  assert.equal(usesSegments(choice), true);
  assert.equal(usesSegments(choice, true), false);
  assert.equal(usesSegments({ ...choice, type: 'Select', options: ['A', 'B'] }), true);
  assert.equal(usesSegments({ ...choice, options: ['Early morning', 'Late evening'] }), false);
  assert.equal(usesSegments({ ...choice, options: ['天', '周', '月', '年'] }), false);
  assert.equal(answerLayout([choice], true).inset, true);
  const heading: AnswerElement = { type: 'Heading', text: 'Seasons' };
  const view = answerLayout(
    [
      heading,
      choice,
      { type: 'Drawing', label: 'Tilt', scene: { width: 320, height: 160, shapes: [] } },
    ],
    true,
  );
  assert.equal(view.inset, false);
  assert.equal(view.zoomable, true);
  assert.equal(view.expandable, true);
  assert.equal(view.lead, heading);
});
