import assert from 'node:assert/strict';
import test from 'node:test';
import { recentUsageCharts } from '../src/features/overview/usage.ts';

test('the same clock hour on different days stays separate and labels never merge models', () => {
  const row = { vendor: 'A', model: 'very-long-model-with-a-common-prefix-1',
    inputTokens: 3, cachedReadTokens: 1, outputTokens: 2, reasoningTokens: 1,
    createdAt: new Date(2026, 0, 3, 12, 10).getTime() };
  const {trend, topModels} = recentUsageCharts({ window: 'day', recentUsage: [
    row, { ...row, vendor: 'B' }, { ...row, model: row.model+'b' },
    { ...row, createdAt: new Date(2026, 0, 2, 12, 55).getTime() },
  ] });
  assert.deepEqual(trend.map(t => [t.label, t.input]), [['1/2 12:00', 3], ['1/3 12:00', 9]]);
  assert.deepEqual(topModels.map(m => m.tokens), [14, 7, 7]);
  assert.deepEqual(recentUsageCharts(null), {trend:[], topModels:[]});
});
