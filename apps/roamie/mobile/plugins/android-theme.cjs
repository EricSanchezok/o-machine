// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

const { AndroidConfig, withAndroidColorsNight, withAndroidStyles } = require('expo/config-plugins');
const identity = require('../src/design/identity.json');

module.exports = function withRoamieTheme(config) {
  // Expo supplies the default adaptive icon color. The launcher resolves the
  // night resource independently of the appearance selected inside Roamie.
  config = withAndroidColorsNight(config, (mod) => {
    mod.modResults = AndroidConfig.Colors.assignColorValue(mod.modResults, {
      name: 'iconBackground',
      value: identity.dark.iconBackground,
    });
    return mod;
  });
  return withAndroidStyles(config, (mod) => {
    const { Styles } = AndroidConfig;
    const splash = { name: 'Theme.App.SplashScreen', parent: 'Theme.SplashScreen' };
    const launch = Styles.getStylesGroupAsObject(mod.modResults, splash);
    if (
      launch?.postSplashScreenTheme !== '@style/AppTheme' ||
      !launch.windowSplashScreenAnimatedIcon
    ) {
      throw new Error('Apply the Roamie theme after generating the Expo splash screen.');
    }
    // Window covers can appear between the system splash and the first focused frame.
    mod.modResults = Styles.assignStylesValue(mod.modResults, {
      parent: Styles.getAppThemeGroup(),
      name: 'roamieBrandMark',
      value: launch.windowSplashScreenAnimatedIcon,
      add: true,
    });
    // Indicate focus on the visible control rather than its rectangular hit area.
    mod.modResults = Styles.assignStylesValue(mod.modResults, {
      parent: Styles.getAppThemeGroup(),
      name: 'android:defaultFocusHighlightEnabled',
      value: 'false',
      add: true,
    });
    // Before Android 12 the OS guesses the color before our process starts.
    // Use the launcher's transition straight to the themed first frame there.
    mod.modResults = Styles.assignStylesValue(mod.modResults, {
      parent: splash,
      name: 'android:windowDisablePreview',
      value: '@bool/roamie_skip_legacy_preview',
      add: true,
    });
    return mod;
  });
};
