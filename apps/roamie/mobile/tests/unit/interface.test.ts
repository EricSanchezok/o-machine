// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { palettes, size, typography } from '../../src/design/tokens';
import { formatBytes, selectLanguage, translator } from '../../src/i18n/locale';

test('honors explicit language, matches simplified Chinese and falls back to English', () => {
  assert.equal(selectLanguage('en', ['zh-CN']), 'en');
  assert.equal(selectLanguage('system', ['de', 'zh_Hans_CN']), 'zh-Hans');
  assert.equal(selectLanguage('system', ['zh-SG']), 'zh-Hans');
  assert.equal(selectLanguage('system', ['zh-Hant-HK', 'fr']), 'en');
  assert.equal(selectLanguage('system', ['en-GB', 'zh-CN']), 'en');
  assert.equal(translator('en')('ask', { name: '{A}' }), 'Message {A}');
  assert.match(translator('zh-Hans')('ask', { name: '$&' }), /\$&/);
  assert.equal(formatBytes(1536, 'en'), '1.5 KB');
});

function luminance(hex: string) {
  return [0.2126, 0.7152, 0.0722].reduce((value, weight, channel) => {
    const start = 1 + 2 * channel;
    const color = Number.parseInt(hex.slice(start, start + 2), 16) / 255;
    const linear = color <= 0.04045 ? color / 12.92 : ((color + 0.055) / 1.055) ** 2.4;
    return value + weight * linear;
  }, 0);
}
test('the same readable color pairs and touch sizes apply in both themes', () => {
  assert.ok(size.action >= 48 && size.bar >= size.action && size.field >= size.action);
  assert.ok(typography.body.fontSize >= 16);
  for (const palette of Object.values(palettes)) {
    const pairs = [
      [palette.primary, palette.onPrimary],
      [palette.liveSurface, palette.live],
      [palette.dangerSurface, palette.danger],
    ];
    for (const background of [palette.canvas, palette.surface, palette.raised]) {
      for (const text of [palette.ink, palette.secondary, palette.danger])
        pairs.push([background, text]);
    }
    for (const [background, text] of pairs) {
      const a = luminance(background),
        b = luminance(text);
      assert.ok(
        (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05) >= 4.5,
        [background, text].join(' / '),
      );
    }
  }
});
