// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

const { mkdirSync, writeFileSync } = require('node:fs');
const { join } = require('node:path');
const plist = require('@expo/plist').default;
const usage = require('./usage.json');

const core = '../modules/roamie-core-bridge/ios';
const systemText = `${core}/System/SystemStrings.swift`;

// Explicit source membership prevents an extension ever linking the app,
// React Native, the network runtime, the vault or the speech engine by accident.
const extensions = [
  {
    name: 'RoamieShare',
    suffix: 'share',
    sources: [
      '../targets/ios/share-extension/ShareViewController.swift',
      `${core}/Sharing/ImportedFile.swift`,
      `${core}/Sharing/ItemImport.swift`,
      `${core}/Sharing/ShareInbox.swift`,
      systemText,
    ],
    extension: {
      NSExtensionPointIdentifier: 'com.apple.share-services',
      NSExtensionPrincipalClass: '$(PRODUCT_MODULE_NAME).ShareViewController',
      NSExtensionAttributes: {
        NSExtensionActivationRule: {
          NSExtensionActivationSupportsText: true,
          NSExtensionActivationSupportsWebURLWithMaxCount: 1,
          NSExtensionActivationSupportsImageWithMaxCount: 8,
          NSExtensionActivationSupportsMovieWithMaxCount: 8,
          NSExtensionActivationSupportsFileWithMaxCount: 8,
        },
      },
    },
  },
  {
    name: 'RoamieWidget',
    suffix: 'widget',
    sources: [
      '../targets/ios/live-activity-widget/RoamieWidgetBundle.swift',
      '../targets/ios/live-activity-widget/RoamieLiveActivity.swift',
      `${core}/System/ConversationProgress.swift`,
      systemText,
    ],
    extension: { NSExtensionPointIdentifier: 'com.apple.widgetkit-extension' },
  },
  {
    name: 'RoamieNotification',
    suffix: 'notification',
    sources: [
      '../targets/ios/notification-service/NotificationService.swift',
      `${core}/System/NotificationHint.swift`,
      systemText,
    ],
    extension: {
      NSExtensionPointIdentifier: 'com.apple.usernotifications.service',
      NSExtensionPrincipalClass: '$(PRODUCT_MODULE_NAME).NotificationService',
    },
  },
];

function privacyManifest(name) {
  const app = name === 'Roamie';
  const reasons = [
    {
      NSPrivacyAccessedAPIType: 'NSPrivacyAccessedAPICategoryUserDefaults',
      NSPrivacyAccessedAPITypeReasons: app ? ['CA92.1', '1C8F.1'] : ['1C8F.1'],
    },
  ];
  if (app || name === 'RoamieShare')
    reasons.push({
      NSPrivacyAccessedAPIType: 'NSPrivacyAccessedAPICategoryFileTimestamp',
      NSPrivacyAccessedAPITypeReasons: ['C617.1', '3B52.1'],
    });
  if (app)
    reasons.push({
      NSPrivacyAccessedAPIType: 'NSPrivacyAccessedAPICategorySystemBootTime',
      NSPrivacyAccessedAPITypeReasons: ['35F9.1'],
    });
  const collected = app
    ? [
        {
          NSPrivacyCollectedDataType: 'NSPrivacyCollectedDataTypePreciseLocation',
          NSPrivacyCollectedDataTypeLinked: false,
          NSPrivacyCollectedDataTypeTracking: false,
          NSPrivacyCollectedDataTypePurposes: ['NSPrivacyCollectedDataTypePurposeAppFunctionality'],
        },
        {
          NSPrivacyCollectedDataType: 'NSPrivacyCollectedDataTypeCoarseLocation',
          NSPrivacyCollectedDataTypeLinked: false,
          NSPrivacyCollectedDataTypeTracking: false,
          NSPrivacyCollectedDataTypePurposes: ['NSPrivacyCollectedDataTypePurposeAppFunctionality'],
        },
      ]
    : [];
  return {
    NSPrivacyTracking: false,
    NSPrivacyTrackingDomains: [],
    NSPrivacyCollectedDataTypes: collected,
    NSPrivacyAccessedAPITypes: reasons,
  };
}

function writeResources(root, config) {
  const groups = config.ios.entitlements['com.apple.security.application-groups'];
  if (groups?.length !== 1 || groups[0] !== 'group.dev.omachine.roamie') {
    throw new Error('The Roamie application and extension app group must match');
  }
  for (const [language, values] of Object.entries(usage)) {
    const localized = join(root, 'Roamie', `${language}.lproj`);
    mkdirSync(localized, { recursive: true });
    const strings = Object.entries(values).map(
      ([key, text]) => `${JSON.stringify(key)} = ${JSON.stringify(text)};`,
    );
    writeFileSync(join(localized, 'InfoPlist.strings'), `${strings.join('\n')}\n`);
  }
  for (const { name, extension } of [{ name: 'Roamie' }, ...extensions]) {
    const directory = join(root, name);
    mkdirSync(directory, { recursive: true });
    writeFileSync(join(directory, 'PrivacyInfo.xcprivacy'), plist.build(privacyManifest(name)));
    if (!extension) continue;
    writeFileSync(
      join(directory, `${name}.entitlements`),
      plist.build({ 'com.apple.security.application-groups': groups }),
    );
    writeFileSync(
      join(directory, 'Info.plist'),
      plist.build({
        CFBundleDevelopmentRegion: 'en',
        CFBundleDisplayName: 'Roamie',
        CFBundleIdentifier: '$(PRODUCT_BUNDLE_IDENTIFIER)',
        CFBundleInfoDictionaryVersion: '6.0',
        CFBundleName: '$(PRODUCT_NAME)',
        CFBundleExecutable: '$(EXECUTABLE_NAME)',
        CFBundlePackageType: 'XPC!',
        CFBundleShortVersionString: '$(MARKETING_VERSION)',
        CFBundleVersion: '$(CURRENT_PROJECT_VERSION)',
        CFBundleLocalizations: Object.keys(usage),
        NSExtension: extension,
      }),
    );
  }
}

module.exports = { extensions, usage, writeResources };
