// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import { after, test } from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createServer } from 'vite';

// Load the production TSX and the shared answer package through Homie's aliases.
const server = await createServer({
  envDir: false,
  server: { middlewareMode: true, hmr: false, watch: null },
  optimizeDeps: { noDiscovery: true },
  appType: 'custom',
  ssr: { noExternal: ['@o-machine/interactive-answers'] },
});
after(() => server.close());
const loadAnswer = (name) => server.ssrLoadModule(`/src/features/answers/${name}`);

test('an unsupported language falls back to English and Simplified Chinese follows preference order', async (t) => {
  const { label, showCount } = await loadAnswer('labels.ts');
  const original = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  t.after(() => {
    if (original) Object.defineProperty(globalThis, 'navigator', original);
    else Reflect.deleteProperty(globalThis, 'navigator');
  });
  const languages = ['fr-FR', 'ja-JP'];
  Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { languages } });
  assert.equal(label('retry'), 'Try again');
  languages.push('zh-Hans-CN');
  assert.equal(showCount(8), '查看 8 条');
  languages.unshift('en-GB');
  assert.equal(showCount(8), 'Show 8 rows');
});

test('figure accents have a concrete fallback even on older WebKit', async () => {
  const { figureColor } = await loadAnswer('figureColors.ts');
  for (const tone of ['orange', 'teal', 'violet']) {
    assert.match(figureColor(tone), new RegExp(`^var\\(--figure-${tone}, #[a-fA-F0-9]{6}\\)$`));
  }
  assert.equal(figureColor('none'), 'none');
});

test('an unavailable input is read-only and renders the current author value literally', async () => {
  const { AnswerInput } = await loadAnswer('AnswerInput.tsx');
  const field = { type: 'TextInput', id: 'title', label: 'Note', value: 'A & B' };
  const html = renderToStaticMarkup(
    createElement(AnswerInput, { field, disabled: true, update: assert.fail }),
  );
  assert.match(html, /<input [^>]*disabled/);
  assert.match(html, /value="A &amp; B"/);
});
