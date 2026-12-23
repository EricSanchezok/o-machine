// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import { artworkLicenses } from '../../src/design/artworkLicenses';
import { openSourceLicenses } from '../../src/features/settings/openSourceLicenses';

test('artwork notices match the licenses shipped by both installed packages', async () => {
  assert.deepEqual(
    artworkLicenses.map((entry) => entry.packageName),
    ['@luce-ui/bot-avatar', 'lucide-react-native'],
  );
  for (const entry of artworkLicenses) {
    const source = new URL(`../../node_modules/${entry.packageName}/LICENSE`, import.meta.url);
    const upstream = await readFile(source, 'utf8');
    assert.equal(entry.license, upstream.trim());
  }
});

test('open-source notices include the artwork notices and the bundled Earshot VAD license', async () => {
  const coreManifest = await readFile(new URL('../../../core/Cargo.toml', import.meta.url), 'utf8');
  assert.match(coreManifest, /\bearshot\b/);
  assert.deepEqual(
    openSourceLicenses.map((entry) => entry.name),
    [...artworkLicenses.map((entry) => entry.name), 'Earshot'],
  );
  const earshot = openSourceLicenses.find((entry) => entry.name === 'Earshot');
  assert.ok(earshot);
  assert.match(earshot.license, /MIT License/);
  assert.match(earshot.license, /pyke\.io/);
});
