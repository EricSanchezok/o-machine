// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { ExpoConfig } from 'expo/config';
import { version } from './package.json';
import { resolveAndroidArchitectures } from './plugins/android-architectures.cjs';
import androidBuild from './plugins/android-build.json';
import usage from './plugins/ios/usage.json';
import identity from './src/design/identity.json';

const applicationId = 'dev.omachine.roamie';
const capybara = './assets/capybara.png';
const config: ExpoConfig = {
  name: 'Roamie',
  slug: 'roamie',
  icon: './assets/icon.png',
  primaryColor: identity.light.live,
  version,
  userInterfaceStyle: 'automatic',
  orientation: 'default',
  ios: {
    bundleIdentifier: applicationId,
    icon: {
      light: './assets/icon.png',
      dark: './assets/icon-dark.png',
      tinted: './assets/icon-tinted.png',
    },
    supportsTablet: true,
    entitlements: {
      'com.apple.security.application-groups': ['group.dev.omachine.roamie'],
    },
    infoPlist: {
      ...usage.en,
      CFBundleURLTypes: [{ CFBundleURLSchemes: ['om', 'roamie'] }],
      NSSupportsLiveActivities: true,
    },
  },
  android: {
    package: applicationId,
    adaptiveIcon: {
      backgroundColor: identity.light.iconBackground,
      foregroundImage: './assets/foreground.png',
      monochromeImage: './assets/monochrome.png',
    },
    allowBackup: false,
    permissions: androidBuild.permissions,
    blockedPermissions: androidBuild.blockedPermissions,
  },
  plugins: [
    // Style mods execute in reverse order. Apply our overrides to the generated splash theme.
    './plugins/android-theme.cjs',
    [
      'expo-splash-screen',
      {
        image: capybara,
        backgroundColor: identity.light.canvas,
        imageWidth: identity.welcomeMarkSize,
        dark: { image: capybara, backgroundColor: identity.dark.canvas },
      },
    ],
    './plugins/notifications/index.cjs',
    './plugins/android-signing.cjs',
    './plugins/ios/index.cjs',
    ['expo-navigation-bar', { enforceContrast: false }],
    ['expo-localization', { supportedLocales: ['en', 'zh-Hans'] }],
    [
      'expo-build-properties',
      {
        android: {
          minSdkVersion: androidBuild.minSdkVersion,
          buildArchs: resolveAndroidArchitectures(),
          buildToolsVersion: androidBuild.buildToolsVersion,
          extraMavenRepos: [
            'https://raw.githubusercontent.com/rustls/rustls-platform-verifier/maven-archive/android-release-support/maven',
          ],
        },
      },
    ],
  ],
};
export default config;
