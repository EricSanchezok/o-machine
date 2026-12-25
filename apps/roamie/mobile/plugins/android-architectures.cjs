// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

const androidBuild = require('./android-build.json');

const ANDROID_ABI_ENV = 'OMACHINE_ROAMIE_ANDROID_ABI';

function resolveAndroidArchitectures(env = process.env, explicitAbi) {
  if (explicitAbi !== undefined) {
    const abi = typeof explicitAbi === 'string' ? explicitAbi.trim() : '';
    if (!androidBuild.architectures.includes(abi)) {
      throw new Error(
        `Invalid --abi "${explicitAbi}": expected one of ${androidBuild.architectures.join(', ')}`,
      );
    }
    return [abi];
  }
  const raw = env[ANDROID_ABI_ENV];
  if (raw === undefined || raw.trim() === '') {
    return [...androidBuild.architectures];
  }
  const abi = raw.trim();
  if (!androidBuild.architectures.includes(abi)) {
    throw new Error(
      `Invalid ${ANDROID_ABI_ENV} "${raw}": expected one of ${androidBuild.architectures.join(', ')}`,
    );
  }
  return [abi];
}

module.exports = { ANDROID_ABI_ENV, resolveAndroidArchitectures };
