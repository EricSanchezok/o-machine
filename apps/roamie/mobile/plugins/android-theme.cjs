// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

const { AndroidConfig, withAndroidStyles } = require('expo/config-plugins');

// Android's fallback highlight covers the whole rectangular touch target.
// Roamie's controls indicate focus on the visible surface inside it.
module.exports = function withRoamieTheme(config) {
  return withAndroidStyles(config, (mod) => {
    const { Styles } = AndroidConfig;
    const splash = { name: 'Theme.App.SplashScreen', parent: 'Theme.SplashScreen' };
    if (
      Styles.getStylesGroupAsObject(mod.modResults, splash)?.postSplashScreenTheme !==
      '@style/AppTheme'
    ) {
      throw new Error('Apply the Roamie theme after generating the Expo splash screen.');
    }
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
