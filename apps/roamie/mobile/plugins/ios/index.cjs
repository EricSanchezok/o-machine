// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

const {
  withAppDelegate,
  withDangerousMod,
  withEntitlementsPlist,
  withInfoPlist,
  withPodfile,
  withXcodeProject,
} = require('expo/config-plugins');
const { installBindings, installEntry } = require('./entry.cjs');
const { configureProject } = require('./project.cjs');
const { writeResources } = require('./targets.cjs');

module.exports = function withRoamieApple(config) {
  config = withAppDelegate(config, (mod) => {
    if (mod.modResults.language !== 'swift')
      throw new Error('Roamie needs the Expo Swift AppDelegate');
    mod.modResults.contents = installEntry(mod.modResults.contents);
    return mod;
  });
  config = withPodfile(config, (mod) => {
    mod.modResults.contents = installBindings(mod.modResults.contents);
    return mod;
  });
  config = withDangerousMod(config, [
    'ios',
    (mod) => {
      writeResources(mod.modRequest.platformProjectRoot, mod);
      return mod;
    },
  ]);
  config = withInfoPlist(config, (mod) => {
    const modes = mod.modResults.UIBackgroundModes?.filter(
      (mode) => mode !== 'remote-notification',
    );
    if (modes?.length) mod.modResults.UIBackgroundModes = modes;
    else delete mod.modResults.UIBackgroundModes;
    return mod;
  });
  config = withEntitlementsPlist(config, (mod) => {
    const groups = mod.modResults['keychain-access-groups']?.filter(
      (group) => group !== '$(AppIdentifierPrefix)dev.omachine.roamie.shared',
    );
    if (groups?.length) mod.modResults['keychain-access-groups'] = groups;
    else delete mod.modResults['keychain-access-groups'];
    return mod;
  });
  return withXcodeProject(config, (mod) => {
    configureProject(mod.modResults, mod);
    return mod;
  });
};
