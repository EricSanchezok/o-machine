// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// This file is read by the native prebuild, outside the Expo app manifest.
// Only provider-issued mobile client identifiers belong in a distribution.
const fs = require('node:fs');
const path = require('node:path');

const channels = {
  fcm: { type: 'FcmTransport', fields: ['appId', 'projectId', 'senderId', 'apiKey'] },
  huawei: { type: 'HuaweiTransport', fields: ['appId'] },
  honor: { type: 'HonorTransport', manifestOnly: true, fields: ['appId'] },
  xiaomi: { type: 'XiaomiTransport', fields: ['appId', 'appKey'] },
  oppo: { type: 'OppoTransport', fields: ['appKey', 'clientSecret'] },
  vivo: { type: 'VivoTransport', manifestOnly: true, fields: ['appId', 'apiKey'] },
};

function requireFields(value, allowed) {
  if (
    !value ||
    typeof value !== 'object' ||
    Array.isArray(value) ||
    Object.keys(value).some((key) => !allowed.includes(key))
  ) {
    throw new Error('Unexpected notification distribution settings');
  }
}

function resolveDistributionPath(root, env = process.env) {
  const localFile = path.join(root, 'notification-distribution.local.json');
  if (fs.existsSync(localFile)) return localFile;
  const configured = env.OMACHINE_ROAMIE_NOTIFICATION_DISTRIBUTION?.trim();
  if (!configured) return null;
  const resolved = path.isAbsolute(configured) ? configured : path.resolve(root, configured);
  if (!fs.existsSync(resolved)) {
    throw new Error(
      `OMACHINE_ROAMIE_NOTIFICATION_DISTRIBUTION points to missing file: ${configured}`,
    );
  }
  return resolved;
}

function readDistribution(root, env = process.env) {
  const file = resolveDistributionPath(root, env);
  return parseDistribution(file ? JSON.parse(fs.readFileSync(file, 'utf8')) : {});
}

function parseDistribution(input) {
  requireFields(input, ['relayOrigins', 'android', 'appleEnvironment']);
  const { relayOrigins = [], android = {}, appleEnvironment } = input;
  if (
    !Array.isArray(relayOrigins) ||
    relayOrigins.length > 16 ||
    relayOrigins.some(
      (origin) =>
        typeof origin !== 'string' ||
        !origin.startsWith('https://') ||
        new URL(origin).origin !== origin ||
        origin.length > 512,
    )
  ) {
    throw new Error('Use exact HTTPS relay origins without credentials, paths or a trailing slash');
  }
  if (appleEnvironment !== undefined && !['development', 'production'].includes(appleEnvironment)) {
    throw new Error('Invalid APNs environment');
  }
  requireFields(android, Object.keys(channels));
  for (const [channel, config] of Object.entries(android)) {
    const { fields } = channels[channel];
    requireFields(config, fields);
    for (const field of fields) {
      if (typeof config[field] !== 'string' || !/^[a-zA-Z0-9.:_+/-]{1,512}$/.test(config[field])) {
        throw new Error(`Invalid mobile identifier for ${channel}.${field}`);
      }
    }
  }
  if ((appleEnvironment || Object.keys(android).length) && !relayOrigins.length) {
    throw new Error('A signed notification distribution requires an approved HTTPS relay');
  }
  return { relayOrigins, android, appleEnvironment };
}

function writeCatalog(platformRoot, { relayOrigins, android }) {
  const directory = path.join(platformRoot, 'roamie-notifications');
  fs.mkdirSync(directory, { recursive: true });
  const providers = Object.keys(channels).filter((key) => android[key]);
  const registrations = providers.map((key) => {
    const { type, fields, manifestOnly } = channels[key];
    const values = manifestOnly ? [] : fields.map((name) => JSON.stringify(android[key][name]));
    return `    ${type}(${values.join(', ')}),`;
  });
  fs.writeFileSync(path.join(directory, 'providers.json'), JSON.stringify(providers));
  fs.writeFileSync(
    path.join(directory, 'Distribution.kt'),
    [
      'package dev.omachine.roamie.notifications',
      '',
      `internal val signedRelayOrigins = listOf<String>(${relayOrigins.map((origin) => JSON.stringify(origin)).join(', ')})`,
      'internal val installedTransports = listOf<PlatformTransport>(',
      ...registrations,
      ')',
      '',
    ].join('\n'),
  );
}

module.exports = { parseDistribution, readDistribution, writeCatalog };
