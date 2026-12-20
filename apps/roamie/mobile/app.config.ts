// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { ExpoConfig } from 'expo/config';

const applicationId = 'dev.omachine.roamie';
const config: ExpoConfig = {
  name: 'Roamie',
  slug: 'roamie',
  version: '0.1.1',
  userInterfaceStyle: 'automatic',
  orientation: 'default',
  ios: {
    bundleIdentifier: applicationId,
    supportsTablet: true,
    entitlements: {
      'com.apple.security.application-groups': ['group.dev.omachine.roamie'],
      'keychain-access-groups': ['$(AppIdentifierPrefix)dev.omachine.roamie.shared'],
    },
    infoPlist: {
      NSCameraUsageDescription: 'Scan a pairing code or take a photo to send.',
      NSMicrophoneUsageDescription: 'Record a message or talk hands-free.',
      NSLocalNetworkUsageDescription: 'Connect to your O-Machine on this network.',
      CFBundleURLTypes: [{ CFBundleURLSchemes: ['om', 'roamie'] }],
      NSSupportsLiveActivities: true,
      UIBackgroundModes: ['remote-notification'],
    },
  },
  android: {
    package: applicationId,
    allowBackup: false,
    permissions: [
      'android.permission.CAMERA',
      'android.permission.RECORD_AUDIO',
      'android.permission.ACCESS_NETWORK_STATE',
      'android.permission.MODIFY_AUDIO_SETTINGS',
      'android.permission.POST_NOTIFICATIONS',
    ],
    blockedPermissions: [
      'android.permission.READ_EXTERNAL_STORAGE',
      'android.permission.WRITE_EXTERNAL_STORAGE',
    ],
  },
  plugins: [
    './plugins/notifications/index.cjs',
    ['expo-navigation-bar', { enforceContrast: false }],
    ['expo-localization', { supportedLocales: ['en', 'zh-Hans'] }],
    [
      'expo-build-properties',
      {
        android: {
          minSdkVersion: 26,
          extraMavenRepos: [
            'https://raw.githubusercontent.com/rustls/rustls-platform-verifier/maven-archive/android-release-support/maven',
          ],
        },
      },
    ],
  ],
};
export default config;
