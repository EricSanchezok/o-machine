// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { URL } from 'node:url';
import config from '../../app.config';
import { palettes, size, typography } from '../../src/design/tokens';
import { callLayout } from '../../src/features/voice/callLayout';
import { formatBytes, selectLanguage, translator } from '../../src/i18n/locale';
import { fileKind, fileTypeLabel } from '../../src/media/fileType';

test('split calls prioritize the countdown and the latest reply, even with larger text', () => {
  const full = callLayout(412, 668, 1);
  assert.equal(full.captionCount, 2);
  assert.equal(full.captionLines, 5);
  for (const fontScale of [1, 1.35]) {
    const pane = callLayout(412, 260, fontScale);
    assert.equal(pane.captionCount, 1);
    assert.ok(pane.captionLines >= 2);
    assert.equal(pane.avatarSize, pane.idleAvatarSize);
  }
  const tiny = callLayout(360, 90, 1.5);
  assert.equal(tiny.captionCount, 0);
  assert.equal(tiny.avatarSize, 0);
});

test('the call layout never reserves a caption it cannot fit below the status', () => {
  for (const width of [300, 411, 720]) {
    for (const fontScale of [1, 1.35, 2]) {
      const line = Math.ceil(typography.body.lineHeight * fontScale);
      for (let height = 0; height <= 900; height += 4) {
        const { avatarSize, idleAvatarSize, captionCount, captionLines, gap, inset } = callLayout(
          width,
          height,
          fontScale,
        );
        assert.ok(avatarSize >= 0 && idleAvatarSize >= 0 && idleAvatarSize <= height);
        assert.ok(avatarSize === 0 || avatarSize >= size.buttonFace);
        assert.ok(idleAvatarSize === 0 || idleAvatarSize >= size.buttonFace);
        if (!captionCount) continue;
        assert.ok(captionLines >= 1);
        const face = avatarSize ? avatarSize + gap : 0;
        const captions = captionCount * (gap + captionLines * line);
        assert.ok(inset * 2 + face + 2 * line + captions <= height);
      }
    }
  }
});

test('chooses the same supported language as the system extensions', () => {
  const cases = readFileSync(new URL('../shared/languages.tsv', import.meta.url), 'utf8')
    .trim()
    .split('\n')
    .slice(1);
  assert.ok(cases.length > 0);
  for (const row of cases) {
    const [preference, tags, expected] = row.split('\t');
    assert.ok(preference === 'system' || preference === 'en' || preference === 'zh-Hans');
    assert.equal(selectLanguage(preference, tags.split(',')), expected, row);
  }
});

test('interpolates translated text and formats byte counts', () => {
  assert.equal(translator('en')('ask', { name: '{A}' }), 'Message {A}');
  assert.match(translator('zh-Hans')('ask', { name: '$&' }), /\$&/);
  assert.equal(formatBytes(1536, 'en'), '1.5 KB');
  assert.equal(formatBytes(1_000, 'en'), '1 KB');
  assert.equal(formatBytes(2_703_360, 'zh-Hans'), '2.7 MB');
  assert.equal(formatBytes(0, 'en'), '0 B');
});

test('file labels stay readable and never expose raw MIME parameters', () => {
  assert.equal(translator('zh-Hans')(fileTypeLabel('Text/Plain; charset=utf-8')), '文本文档');
  assert.equal(translator('en')(fileTypeLabel('application/pdf')), 'PDF document');
  assert.equal(translator('en')(fileTypeLabel('application/octet-stream; name=x')), 'File');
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
      [palette.live, palette.onPrimary],
      [palette.viewerFocus, palette.viewerInk],
      [palette.outgoing, palette.outgoingText],
      [palette.outgoingFocus, palette.outgoingText],
      [palette.viewer, palette.viewerInk],
      [palette.sphere, palette.eyes],
      [palette.canvas, palette.sphere],
      [palette.liveSurface, palette.live],
      [palette.dangerSurface, palette.danger],
    ];
    for (const background of [
      palette.canvas,
      palette.panel,
      palette.incoming,
      palette.messageFocus,
      palette.surface,
      palette.raised,
      palette.pressed,
      palette.focus,
    ]) {
      for (const text of [palette.ink, palette.secondary, palette.danger, palette.live])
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

test('launchers and both splash themes use the shared brand artwork', () => {
  const ios = config.ios?.icon;
  assert.ok(ios && typeof ios === 'object');
  assert.equal(config.icon, ios.light);
  const android = config.android?.adaptiveIcon;
  assert.equal(android?.backgroundColor, palettes.light.iconBackground);
  assert.equal(config.primaryColor, palettes.light.live);
  const splash = config.plugins?.find(
    (plugin) => Array.isArray(plugin) && plugin[0] === 'expo-splash-screen',
  );
  assert.ok(Array.isArray(splash) && splash[1]);
  const options = splash[1];
  assert.equal(options.image, './assets/capybara.png');
  assert.equal(options.dark.image, options.image);
  assert.equal(options.backgroundColor, palettes.light.canvas);
  assert.equal(options.dark.backgroundColor, palettes.dark.canvas);
  assert.equal(options.imageWidth, size.welcomeMark);
  assert.ok(options.imageWidth > 0 && options.imageWidth <= 192);
  const images = new Map([
    [ios.light, [1024, 2]],
    [ios.dark, [1024, 6]],
    [ios.tinted, [1024, 2]],
    [android?.foregroundImage, [1024, 6]],
    [android?.monochromeImage, [1024, 6]],
    [options.image, [512, 6]],
  ]);
  assert.equal(images.size, 6);
  const notifications = 'modules/roamie-native-notifications/android/src/main/res';
  for (const [density, width] of Object.entries({
    mdpi: 24,
    hdpi: 36,
    xhdpi: 48,
    xxhdpi: 72,
    xxxhdpi: 96,
  })) {
    images.set(`${notifications}/drawable-${density}/roamie_notification.png`, [width, 6]);
  }
  for (const [path, [width, colorType]] of images) {
    assert.ok(path);
    const png = readFileSync(new URL(`../../${path}`, import.meta.url));
    assert.equal(png.subarray(0, 8).toString('hex'), '89504e470d0a1a0a');
    assert.equal(png.readUInt32BE(16), width, path);
    assert.equal(png.readUInt32BE(20), width, path);
    assert.equal(png[25], colorType, path);
  }
});

test('the privacy cover and conversation widget share the interface palette', () => {
  const colors = readFileSync(
    new URL(
      '../../modules/roamie-core-bridge/android/src/main/res/values/surface_colors.xml',
      import.meta.url,
    ),
    'utf8',
  );
  assert.ok(colors.includes(`name="roamie_focus_light">${palettes.light.focus}</color>`));
  for (const theme of ['light', 'dark'] as const) {
    for (const role of ['canvas', 'surface', 'ink', 'secondary'] as const) {
      assert.ok(colors.includes(`name="roamie_${role}_${theme}">${palettes[theme][role]}</color>`));
    }
  }
});

test('MIME parameters, case and wildcards agree with library photo membership', () => {
  for (const mime of [' IMAGE/PNG ; charset=utf-8', 'image/svg+xml', ' image/heic', 'IMAGE/gif']) {
    assert.equal(fileKind(mime), 'image');
    assert.equal(fileTypeLabel(mime), 'fileImage');
  }
  for (const mime of ['image', 'image/', 'image/*;q=0.8', 'text/plain;name=image/jpeg']) {
    assert.notEqual(fileKind(mime), 'image');
  }
});

test('document types come from the MIME essence in both languages', () => {
  const en = translator('en');
  const zh = translator('zh-Hans');
  for (const mime of [
    ' Text/CSV ; charset=utf-8',
    'text/tab-separated-values',
    'application/vnd.ms-excel',
    'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
    'application/vnd.oasis.opendocument.spreadsheet',
    'application/vnd.apple.numbers',
  ]) {
    assert.equal(fileKind(mime), 'spreadsheet');
    assert.equal(en(fileTypeLabel(mime)), 'Spreadsheet');
    assert.equal(zh(fileTypeLabel(mime)), '电子表格');
  }
  assert.equal(en(fileTypeLabel('text/plain; name=sheet.csv')), 'Text document');
  assert.equal(zh(fileTypeLabel('application/pdf; name=sheet.csv')), 'PDF 文档');
  assert.equal(
    en(fileTypeLabel('application/vnd.openxmlformats-officedocument.wordprocessingml.document')),
    'Document',
  );
  assert.equal(zh(fileTypeLabel('application/vnd.ms-powerpoint')), '演示文稿');
  assert.equal(en(fileTypeLabel('application/zip')), 'Archive');
});
