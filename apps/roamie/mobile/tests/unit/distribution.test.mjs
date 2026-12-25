// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';
import { resolveAndroidArchitectures } from '../../plugins/android-architectures.cjs';
import androidBuild from '../../plugins/android-build.json' with { type: 'json' };
import { configureAndroidSigning } from '../../plugins/android-signing.cjs';
import {
  parseDistribution,
  readDistribution,
  writeCatalog,
} from '../../plugins/notifications/distribution.cjs';
import { configureRepositories } from '../../plugins/notifications/index.cjs';
import { configureManifest } from '../../plugins/notifications/manifest.cjs';

const relayOrigins = ['https://relay.example'];
const fixture = {
  fcm: {
    appId: '1:10000002:android:ccccdddd3333',
    projectId: 'roamie-fixture',
    senderId: '10000002',
    apiKey: 'fixture-client-only',
  },
  huawei: { appId: '10000001' },
  honor: { appId: '10000002' },
  oppo: { appKey: 'development-client', clientSecret: 'development-public-identifier' },
  xiaomi: { appId: '10000003', appKey: 'development-client' },
  vivo: { appId: '10000004', apiKey: 'development-client' },
};
test('distributions reject untrusted origins, extra secrets and unknown channels', () => {
  for (const origin of [
    'https://trusted.example/',
    'http://private.example',
    'https://user@relay.example',
    'https://relay.example/path',
    'https://relay.example?query',
  ]) {
    assert.throws(() => parseDistribution({ relayOrigins: [origin] }));
  }
  assert.throws(() => parseDistribution({ android: { fcm: fixture.fcm } }));
  assert.throws(() => parseDistribution({ relayOrigins, android: { amazon: {} } }));
  assert.throws(() =>
    parseDistribution({
      relayOrigins,
      android: { fcm: { ...fixture.fcm, privateKey: 'unexpected' } },
    }),
  );
  assert.throws(() => parseDistribution({ relayOrigins, appleEnvironment: 'preview' }));
  assert.throws(() =>
    parseDistribution({ relayOrigins, android: { vivo: { appId: '1', apiKey: 'quoted"string' } } }),
  );
  assert.deepEqual(parseDistribution({}).android, {});
});

test('repeated prebuild preserves unrelated entries and drops removed SDK hooks', () => {
  const metadata = { $: { 'android:name': 'unrelated', 'android:value': 'kept' } };
  const manifest = { $: {} };
  const app = { 'meta-data': [metadata] };
  for (let attempt = 0; attempt < 2; attempt++) configureManifest(manifest, app, fixture);
  assert.equal(app.service.length, 3);
  assert.equal(app.receiver.length, 2);
  const exported = app.receiver.filter((entry) => entry.$['android:exported'] === 'true');
  assert.deepEqual(
    exported.map((entry) => entry.$['android:name']),
    ['dev.omachine.roamie.notifications.XiaomiReceiver'],
  );
  assert.deepEqual(
    exported[0]['intent-filter'][0].action.map((entry) => entry.$['android:name']),
    [
      'com.xiaomi.mipush.RECEIVE_MESSAGE',
      'com.xiaomi.mipush.MESSAGE_ARRIVED',
      'com.xiaomi.mipush.ERROR',
    ],
  );
  assert.equal(app.provider.length, 3);
  assert.ok(app.provider.every(({ $: item }) => item['tools:node'] === 'remove'));
  assert.ok(
    app['meta-data'].some(
      ({ $: item }) =>
        item['android:name'] === 'firebase_messaging_installation_id_enabled' &&
        item['android:value'] === 'true',
    ),
  );
  assert.ok(
    app['meta-data'].some(
      ({ $: item }) =>
        item['android:name'] === 'firebase_messaging_auto_init_enabled' &&
        item['android:value'] === 'false',
    ),
  );
  configureManifest(manifest, app, {});
  assert.deepEqual(app['meta-data'], [metadata]);
  assert.deepEqual([app.receiver, app.provider, app.service], [[], [], []]);
  const build = 'allprojects {}\n';
  const configured = configureRepositories(build, fixture);
  assert.equal(configureRepositories(configured, fixture), configured);
  assert.equal(configureRepositories(configured, {}), build);
});

test('native catalog contains exactly the selected adapters and clears old identifiers', () => {
  const root = mkdtempSync(join(tmpdir(), 'roamie-prebuild-'));
  const read = (file) => readFileSync(join(root, 'roamie-notifications', file), 'utf8');
  try {
    writeCatalog(root, parseDistribution({ relayOrigins, android: fixture }));
    assert.deepEqual(JSON.parse(read('providers.json')).sort(), Object.keys(fixture).sort());
    assert.match(read('Distribution.kt'), /FcmTransport\(/);
    writeCatalog(root, parseDistribution({}));
    assert.equal(read('providers.json'), '[]');
    assert.ok(!read('Distribution.kt').includes('FcmTransport'));
    assert.ok(!read('Distribution.kt').includes(fixture.oppo.appKey));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('official distribution profile validates and fails closed when configured path is missing', () => {
  const mobileRoot = resolve(import.meta.dirname, '../..');
  const official = readDistribution(mobileRoot, {
    OMACHINE_ROAMIE_NOTIFICATION_DISTRIBUTION: 'notification-distribution.official.json',
  });
  assert.deepEqual(official.relayOrigins, ['https://push.omachine.sanchezcloud.net']);
  assert.deepEqual(Object.keys(official.android).sort(), ['fcm', 'huawei']);
  assert.equal(official.android.fcm.projectId, 'o-machine-roamie');
  assert.equal(official.android.huawei.appId, '120406489');

  const scratch = mkdtempSync(join(tmpdir(), 'roamie-dist-env-'));
  try {
    assert.deepEqual(readDistribution(scratch, {}).android, {});
    assert.throws(() =>
      readDistribution(scratch, {
        OMACHINE_ROAMIE_NOTIFICATION_DISTRIBUTION: 'missing-distribution.json',
      }),
    );
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
});

test('android release signing plugin injects env-backed signingConfig idempotently and fails closed', () => {
  const gradle = `android {
    signingConfigs {
        debug {
            storeFile file('debug.keystore')
        }
    }
    buildTypes {
        debug {
            signingConfig signingConfigs.debug
        }
        release {
            signingConfig signingConfigs.debug
            minifyEnabled true
        }
    }
}
`;
  assert.equal(configureAndroidSigning(gradle, {}), gradle);
  assert.throws(() =>
    configureAndroidSigning(gradle, {
      OMACHINE_ROAMIE_ANDROID_KEYSTORE_PATH: '/nonexistent/roamie.jks',
      OMACHINE_ROAMIE_ANDROID_KEYSTORE_PASSWORD: 'secret-value',
      OMACHINE_ROAMIE_ANDROID_KEY_ALIAS: 'roamie-release',
    }),
  );

  const scratch = mkdtempSync(join(tmpdir(), 'roamie-signing-'));
  try {
    const ksPath = join(scratch, 'roamie-release.jks');
    writeFileSync(ksPath, 'placeholder');
    assert.throws(() =>
      configureAndroidSigning(gradle, {
        OMACHINE_ROAMIE_ANDROID_KEYSTORE_PATH: ksPath,
      }),
    );
    const env = {
      OMACHINE_ROAMIE_ANDROID_KEYSTORE_PATH: ksPath,
      OMACHINE_ROAMIE_ANDROID_KEYSTORE_PASSWORD: 'canary-password-never-written',
      OMACHINE_ROAMIE_ANDROID_KEY_ALIAS: 'roamie-release',
    };
    const once = configureAndroidSigning(gradle, env);
    assert.equal(configureAndroidSigning(once, env), once);
    assert.match(once, /release\s*\{[\s\S]*signingConfig signingConfigs\.release/);
    assert.match(once, /System\.getenv\('OMACHINE_ROAMIE_ANDROID_KEYSTORE_PATH'\)/);
    assert.ok(!once.includes('canary-password-never-written'));
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
});

test('OMACHINE_ROAMIE_ANDROID_ABI narrows builds to one supported ABI and fails closed on invalid values', () => {
  assert.deepEqual(resolveAndroidArchitectures({}), androidBuild.architectures);
  assert.deepEqual(
    resolveAndroidArchitectures({ OMACHINE_ROAMIE_ANDROID_ABI: '' }),
    androidBuild.architectures,
  );
  assert.deepEqual(
    resolveAndroidArchitectures({ OMACHINE_ROAMIE_ANDROID_ABI: '   ' }),
    androidBuild.architectures,
  );
  assert.deepEqual(resolveAndroidArchitectures({ OMACHINE_ROAMIE_ANDROID_ABI: 'arm64-v8a' }), [
    'arm64-v8a',
  ]);
  assert.deepEqual(resolveAndroidArchitectures({ OMACHINE_ROAMIE_ANDROID_ABI: ' x86_64 ' }), [
    'x86_64',
  ]);
  assert.deepEqual(
    resolveAndroidArchitectures({ OMACHINE_ROAMIE_ANDROID_ABI: 'arm64-v8a' }, 'x86_64'),
    ['x86_64'],
  );
  for (const invalid of ['armeabi-v7a', 'arm64-v8a,x86_64', 'ARM64-V8A', 'riscv64']) {
    assert.throws(
      () => resolveAndroidArchitectures({ OMACHINE_ROAMIE_ANDROID_ABI: invalid }),
      /OMACHINE_ROAMIE_ANDROID_ABI/,
    );
    assert.throws(() => resolveAndroidArchitectures({}, invalid), /--abi/);
  }
  assert.throws(() => resolveAndroidArchitectures({}, ''), /--abi/);
});
