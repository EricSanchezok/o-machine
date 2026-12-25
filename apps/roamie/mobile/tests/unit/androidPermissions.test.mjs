// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { verifyAndroidPermissions } from '../../../scripts/android-permissions.mjs';

const base = `package: dev.omachine.roamie
uses-permission: name='android.permission.ACCESS_COARSE_LOCATION'
uses-permission: name='android.permission.ACCESS_FINE_LOCATION'
uses-permission: name='android.permission.ACCESS_NETWORK_STATE'
uses-permission: name='android.permission.CAMERA'
uses-permission: name='android.permission.INTERNET'
uses-permission: name='android.permission.MODIFY_AUDIO_SETTINGS'
uses-permission: name='android.permission.POST_NOTIFICATIONS'
uses-permission: name='android.permission.RECORD_AUDIO'
uses-permission: name='android.permission.VIBRATE'
permission: dev.omachine.roamie.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION
uses-permission: name='dev.omachine.roamie.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION'
uses-permission: name='android.permission.WAKE_LOCK'
`;
const overlay = "uses-permission: name='android.permission.SYSTEM_ALERT_WINDOW'\n";
const xiaomi = `uses-permission: name='android.permission.ACCESS_WIFI_STATE'
permission: dev.omachine.roamie.permission.MIPUSH_RECEIVE
uses-permission: name='dev.omachine.roamie.permission.MIPUSH_RECEIVE'
`;

test('verify merged declarations, including transitive and SDK-scoped requests', () => {
  verifyAndroidPermissions(base, [], false);
  verifyAndroidPermissions(base + overlay, [], true);
  assert.throws(() => verifyAndroidPermissions(base + overlay, [], false), /SYSTEM_ALERT_WINDOW/);
  for (const extra of [
    "uses-permission-sdk-23: name='android.permission.READ_CONTACTS'",
    "uses-permission: name='android.permission.ACCESS_BACKGROUND_LOCATION' maxSdkVersion='30'",
    "uses-permission-sdk-m: name='unrecognized'",
    'permission: dev.omachine.roamie.UNREVIEWED',
  ]) {
    assert.throws(() => verifyAndroidPermissions(base + extra, [], false));
  }
  assert.throws(
    () => verifyAndroidPermissions(base.replace(/.*CAMERA.*\n/, ''), [], false),
    /CAMERA/,
  );
  assert.throws(
    () => verifyAndroidPermissions(base.replace(/.*WAKE_LOCK.*\n/, ''), [], false),
    /WAKE_LOCK/,
  );
});

test('each permission belongs to the distribution that supplies it', () => {
  verifyAndroidPermissions(base + xiaomi, ['xiaomi'], false);
  verifyAndroidPermissions(base + overlay + xiaomi, ['oppo', 'vivo', 'xiaomi'], true);
  assert.throws(() => verifyAndroidPermissions(base + xiaomi, [], false), /ACCESS_WIFI_STATE/);
  assert.throws(() => verifyAndroidPermissions(base, ['xiaomi'], false), /ACCESS_WIFI_STATE/);
  assert.throws(() => verifyAndroidPermissions(base, ['fcm'], false), /c2dm/);
  assert.throws(() => verifyAndroidPermissions(base, ['honor'], false), /hihonor/);
  assert.throws(() => verifyAndroidPermissions(base, ['huawei'], false), /PROCESS_PUSH_MSG/);
  for (const invalid of [['unknown'], ['oppo', 'oppo'], ['constructor'], [null], null]) {
    assert.throws(() => verifyAndroidPermissions(base, invalid, false));
  }
});
