// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

const {
  AndroidConfig,
  withAndroidManifest,
  withAppBuildGradle,
  withDangerousMod,
  withEntitlementsPlist,
  withInfoPlist,
  withProjectBuildGradle,
} = require('expo/config-plugins');
const { readDistribution, writeCatalog } = require('./distribution.cjs');
const { configureManifest } = require('./manifest.cjs');

function configureRepositories(contents, channels) {
  const begin = '// Roamie notification repositories';
  const end = '// End Roamie notification repositories';
  const previous = new RegExp(`\n?${begin}[\\s\\S]*?${end}\n?`);
  const base = contents.replace(previous, '\n').trimEnd();
  const repositories = [];
  if (channels.huawei) repositories.push(['huawei', 'https://developer.huawei.com/repo/']);
  if (channels.honor) repositories.push(['hihonor', 'https://developer.honor.com/repo/']);
  if (!repositories.length) return `${base}\n`;
  const lines = repositories
    .map(
      ([group, url]) => `
    exclusiveContent {
      forRepository { maven { url = uri('${url}') } }
      filter { includeGroupByRegex('com[.]${group}[.].*') }
    }`,
    )
    .join('');
  return `${base}\n${begin}\nallprojects { repositories {${lines}\n} }\n${end}\n`;
}

function withNotifications(config) {
  config = withDangerousMod(config, [
    'android',
    (mod) => {
      const { projectRoot, platformProjectRoot } = mod.modRequest;
      writeCatalog(platformProjectRoot, readDistribution(projectRoot));
      return mod;
    },
  ]);
  // expo-localization appends the same resource filter on incremental prebuilds.
  config = withAppBuildGradle(config, (mod) => {
    mod.modResults.contents = mod.modResults.contents.replace(
      /(^[ \t]*resourceConfigurations \+= \["b\+en", "b\+zh\+Hans"\]\r?\n)\1+/gm,
      '$1',
    );
    return mod;
  });
  config = withProjectBuildGradle(config, (mod) => {
    const { android } = readDistribution(mod.modRequest.projectRoot);
    mod.modResults.contents = configureRepositories(mod.modResults.contents, android);
    return mod;
  });
  config = withAndroidManifest(config, (mod) => {
    const { android } = readDistribution(mod.modRequest.projectRoot);
    const application = AndroidConfig.Manifest.getMainApplicationOrThrow(mod.modResults);
    configureManifest(mod.modResults.manifest, application, android);
    return mod;
  });
  config = withInfoPlist(config, (mod) => {
    const { relayOrigins, appleEnvironment } = readDistribution(mod.modRequest.projectRoot);
    mod.modResults.RoamieRelayOrigins = relayOrigins;
    mod.modResults.RoamieRemoteNotifications = !!appleEnvironment;
    return mod;
  });
  return withEntitlementsPlist(config, (mod) => {
    const { appleEnvironment } = readDistribution(mod.modRequest.projectRoot);
    if (appleEnvironment) mod.modResults['aps-environment'] = appleEnvironment;
    else delete mod.modResults['aps-environment'];
    return mod;
  });
}

module.exports = withNotifications;
module.exports.configureRepositories = configureRepositories;
