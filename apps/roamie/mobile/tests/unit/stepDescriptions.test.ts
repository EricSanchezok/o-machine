// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { stepDescription } from '../../src/features/chat/timeline/stepDescriptions';
import { translator } from '../../src/i18n/locale';

test('only exact names receive local tool descriptions', () => {
  const label = stepDescription('ext_todo_todo__update');
  assert.ok(label);
  assert.equal(translator('en')(label), 'Update tasks');
  assert.equal(translator('zh-Hans')(label), '更新待办事项');
  for (const name of [
    null,
    '',
    'ext_custom_todo__update',
    'ext_memory_memory__recall_more',
    'talkTo',
    'constructor',
    '__proto__',
  ]) {
    assert.equal(stepDescription(name), undefined);
  }
});

test('built-in actions are translated without matching similarly named third-party tools', () => {
  const en = translator('en');
  const zh = translator('zh-Hans');
  for (const [tool, description] of [
    ['read_skill', '查看技能说明'],
    ['query_bots', '查找 Bot'],
    ['read_blob', '读取附件'],
  ] as const) {
    const key = stepDescription(tool);
    assert.ok(key);
    assert.equal(zh(key), description);
    assert.notEqual(en(key), tool);
    assert.equal(stepDescription(`ext_demo__${tool}`), undefined);
  }
});
