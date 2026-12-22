// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import withRoamieTheme from '../../plugins/android-theme.cjs';
import identity from '../../src/design/identity.json' with { type: 'json' };

const item = (name, value) => ({ $: { name }, _: value });
const launch = { name: 'Theme.App.SplashScreen', parent: 'Theme.SplashScreen' };

function androidMods() {
  return withRoamieTheme({ name: 'Roamie', slug: 'roamie' }).mods.android;
}

test('repeated Android prebuild keeps the Expo mark, app focus policy and night icon in sync', async () => {
  const { styles, colorsNight } = androidMods();
  const icon = '@drawable/fixture_mark';
  const app = { $: { name: 'AppTheme' }, item: [item('preserved', 'yes')] };
  const splash = {
    $: launch,
    item: [
      item('postSplashScreenTheme', '@style/AppTheme'),
      item('windowSplashScreenAnimatedIcon', icon),
    ],
  };
  let theme = { resources: { style: [app, splash] } };
  let night = {
    resources: { color: [item('preserved', '#123456'), item('iconBackground', '#FFFFFF')] },
  };
  for (let n = 0; n < 2; n++) {
    theme = (await styles({ modResults: theme, modRequest: {} })).modResults;
    night = (await colorsNight({ modResults: night, modRequest: {} })).modResults;
  }
  const group = (name) => theme.resources.style.find((style) => style.$.name === name).item;
  assert.deepEqual(group('AppTheme'), [
    item('preserved', 'yes'),
    item('roamieBrandMark', icon),
    item('android:defaultFocusHighlightEnabled', 'false'),
  ]);
  assert.deepEqual(
    group(launch.name).filter((entry) => entry.$.name === 'android:windowDisablePreview'),
    [item('android:windowDisablePreview', '@bool/roamie_skip_legacy_preview')],
  );
  assert.deepEqual(night.resources.color, [
    item('preserved', '#123456'),
    item('iconBackground', identity.dark.iconBackground),
  ]);
});

test('a missing or misdirected Expo splash fails at prebuild', async () => {
  const { styles } = androidMods();
  for (const attributes of [
    [item('postSplashScreenTheme', '@style/AppTheme')],
    [
      item('postSplashScreenTheme', '@style/Unrelated'),
      item('windowSplashScreenAnimatedIcon', '@drawable/mark'),
    ],
  ]) {
    const modResults = { resources: { style: [{ $: launch, item: attributes }] } };
    await assert.rejects(styles({ modResults, modRequest: {} }), /Expo splash screen/);
  }
});
