// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

const fs = require('node:fs');
const { withAppBuildGradle } = require('expo/config-plugins');

const KEYSTORE_PATH_ENV = 'OMACHINE_ROAMIE_ANDROID_KEYSTORE_PATH';
const KEYSTORE_PASSWORD_ENV = 'OMACHINE_ROAMIE_ANDROID_KEYSTORE_PASSWORD';
const KEY_ALIAS_ENV = 'OMACHINE_ROAMIE_ANDROID_KEY_ALIAS';
const KEY_PASSWORD_ENV = 'OMACHINE_ROAMIE_ANDROID_KEY_PASSWORD';

const SIGNING_BEGIN = '// Roamie release signing';
const SIGNING_END = '// End Roamie release signing';

function hasReleaseSigningEnv(env = process.env) {
  const pathValue = env[KEYSTORE_PATH_ENV]?.trim() ?? '';
  const storePassword = env[KEYSTORE_PASSWORD_ENV] ?? '';
  const keyAlias = env[KEY_ALIAS_ENV]?.trim() ?? '';
  const keyPassword = env[KEY_PASSWORD_ENV] ?? '';
  const anySet = Boolean(pathValue || storePassword || keyAlias || keyPassword);
  if (!anySet) return false;
  if (!pathValue || !storePassword || !keyAlias) {
    throw new Error(
      `Incomplete Android release signing configuration: set ${KEYSTORE_PATH_ENV}, ${KEYSTORE_PASSWORD_ENV}, and ${KEY_ALIAS_ENV}`,
    );
  }
  if (!fs.existsSync(pathValue)) {
    throw new Error(`${KEYSTORE_PATH_ENV} does not exist: ${pathValue}`);
  }
  return true;
}

function configureAndroidSigning(contents, env = process.env) {
  const previous = new RegExp(`\\n?[ \\t]*${SIGNING_BEGIN}[\\s\\S]*?${SIGNING_END}\\n?`);
  let updated = contents.replace(previous, '\n');

  if (!hasReleaseSigningEnv(env)) {
    return updated;
  }

  const releaseConfigBlock = [
    `        ${SIGNING_BEGIN}`,
    '        release {',
    `            storeFile file(System.getenv('${KEYSTORE_PATH_ENV}'))`,
    `            storePassword System.getenv('${KEYSTORE_PASSWORD_ENV}')`,
    `            keyAlias System.getenv('${KEY_ALIAS_ENV}')`,
    `            keyPassword(System.getenv('${KEY_PASSWORD_ENV}') ?: System.getenv('${KEYSTORE_PASSWORD_ENV}'))`,
    '        }',
    `        ${SIGNING_END}`,
  ].join('\n');

  const signingConfigsHeader = /([ \t]*signingConfigs\s*\{\r?\n)/;
  if (!signingConfigsHeader.test(updated)) {
    throw new Error('Expected signingConfigs block in android/app/build.gradle');
  }
  updated = updated.replace(signingConfigsHeader, `$1${releaseConfigBlock}\n`);

  const buildTypesIndex = updated.indexOf('buildTypes');
  if (buildTypesIndex === -1) {
    throw new Error('Expected buildTypes block in android/app/build.gradle');
  }
  const head = updated.slice(0, buildTypesIndex);
  const tail = updated.slice(buildTypesIndex);
  const releaseBlockPattern =
    /(release\s*\{[\s\S]*?signingConfig\s+)signingConfigs\.(?:debug|release)/;
  if (!releaseBlockPattern.test(tail)) {
    throw new Error('Expected release signingConfig declaration in android/app/build.gradle');
  }
  return head + tail.replace(releaseBlockPattern, '$1signingConfigs.release');
}

function withAndroidReleaseSigning(config) {
  return withAppBuildGradle(config, (mod) => {
    mod.modResults.contents = configureAndroidSigning(mod.modResults.contents);
    return mod;
  });
}

module.exports = withAndroidReleaseSigning;
module.exports.configureAndroidSigning = configureAndroidSigning;
module.exports.hasReleaseSigningEnv = hasReleaseSigningEnv;
