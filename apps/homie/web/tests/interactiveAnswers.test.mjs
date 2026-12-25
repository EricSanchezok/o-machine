// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import path from 'node:path';
import { after, test } from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createServer } from 'vite';

// Load only the tested TSX/TS modules with minimal alias + JSX config (skipping @tailwindcss/vite).
const webRoot = path.resolve(import.meta.dirname, '..');
const server = await createServer({
  configFile: false,
  root: webRoot,
  resolve: {
    alias: {
      '@': path.resolve(webRoot, 'src'),
    },
  },
  oxc: {
    jsx: { runtime: 'automatic' },
  },
  envDir: false,
  server: {
    middlewareMode: true,
    hmr: false,
    watch: null,
    fs: {
      allow: [webRoot, path.resolve(webRoot, '../../../extensions/ui/client')],
    },
  },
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

test('AnswerInput validates numeric bounds, exposes input constraints, and renders range errors', async (t) => {
  const { AnswerInput } = await loadAnswer('AnswerInput.tsx');
  const original = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  t.after(() => {
    if (original) Object.defineProperty(globalThis, 'navigator', original);
    else Reflect.deleteProperty(globalThis, 'navigator');
  });
  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    value: { languages: ['en-US'] },
  });

  const validNum = renderToStaticMarkup(
    createElement(AnswerInput, {
      field: { type: 'NumberInput', id: 'rate', label: 'Rate', value: 5, min: 0, max: 10 },
      disabled: false,
      update: assert.fail,
    }),
  );
  assert.match(validNum, /aria-invalid="false"/);
  assert.match(validNum, /inputMode="decimal"/);
  assert.match(validNum, /maxLength="28"/);
  assert.doesNotMatch(validNum, /Enter a value within the range/);

  const outOfRange = renderToStaticMarkup(
    createElement(AnswerInput, {
      field: { type: 'NumberInput', id: 'rate', label: 'Rate', value: 15, min: 0, max: 10 },
      disabled: false,
      update: assert.fail,
    }),
  );
  assert.match(outOfRange, /aria-invalid="true"/);
  assert.match(outOfRange, /Enter a value within the range/);

  const textField = renderToStaticMarkup(
    createElement(AnswerInput, {
      field: { type: 'TextInput', id: 'title', label: 'Note', value: 'hello' },
      disabled: true,
      update: assert.fail,
    }),
  );
  assert.match(textField, /inputMode="text"/);
  assert.match(textField, /maxLength="512"/);
  assert.match(textField, /aria-invalid="false"/);
  assert.match(textField, /<input [^>]*disabled/);
});
