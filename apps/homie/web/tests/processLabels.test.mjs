import assert from 'node:assert/strict';
import test from 'node:test';
import { processDuration, toolLabel } from '../src/features/bots/processLabels.ts';

test('process labels only describe known tools and omit subsecond activity', () => {
  assert.equal(toolLabel('ext_memory_memory__recall'), '检索记忆');
  assert.equal(toolLabel('ext_other_memory__recall'), '使用工具');
  assert.equal(toolLabel('constructor'), '使用工具');
  assert.equal(processDuration(950), null);
  assert.equal(processDuration(1000), '1 秒');
  assert.equal(processDuration(61999), '1 分 1 秒');
  assert.equal(processDuration(3660000), '1 小时 1 分');
});
