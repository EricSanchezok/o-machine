// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';

const require = createRequire(import.meta.url);

test('the bundled Expo template matches the React and React Native packages', () => {
  const directory = dirname(require.resolve('expo/package.json'));
  const manifest = execFileSync(
    'tar',
    ['-xOf', join(directory, 'template.tgz'), 'package/package.json'],
    { encoding: 'utf8' },
  );
  const template = JSON.parse(manifest);
  const catalog = require(join(directory, 'bundledNativeModules.json'));
  const app = require('../../package.json');
  for (const name of ['react', 'react-native']) {
    const installed = require(name + '/package.json').version;
    assert.equal(app.dependencies[name], installed);
    assert.equal(catalog[name], installed);
    assert.equal(template.dependencies[name], installed);
  }
});

test('native fingerprint tracks source changes but skips generated output', async (t) => {
  const expo = createRequire(require.resolve('expo'));
  const { createProjectHashAsync } = expo('@expo/fingerprint');
  const root = await mkdtemp(join(tmpdir(), 'roamie-native-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  await writeFile(join(root, 'package.json'), '{"name":"sample","version":"1.0.0"}');
  const directory = join(root, 'sample');
  await mkdir(directory);
  const source = join(directory, 'Entry.kt');
  await writeFile(source, 'first');
  const fingerprint = () =>
    createProjectHashAsync(root, {
      // This throwaway project has no native packages or React Native CLI.
      useRNCoreAutolinkingFromExpo: true,
      platforms: [],
      silent: true,
      ignorePaths: ['sample/**/*.generated.kt'],
      extraSources: [{ type: 'dir', filePath: 'sample', reasons: ['nativeSources'] }],
    });
  const initial = await fingerprint();
  await writeFile(join(directory, 'Entry.generated.kt'), 'ignored');
  assert.equal(await fingerprint(), initial);
  await writeFile(source, 'modified');
  assert.notEqual(await fingerprint(), initial);
});

test('the SVG dependency can still match nested selectors', () => {
  const svg = createRequire(require.resolve('react-native-svg'));
  const { selectAll } = svg('css-select');
  const group = { type: 'tag', name: 'g', attribs: { class: 'status' }, children: [] };
  const icon = {
    type: 'tag',
    name: 'path',
    attribs: { id: 'active' },
    parent: group,
    children: [],
  };
  group.children.push(icon);
  assert.deepEqual(selectAll('g.status > path[id=active]', [group]), [icon]);
  assert.deepEqual(selectAll('g.status > path#inactive', [group]), []);
});
