// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

const packageName = 'dev.omachine.roamie.notifications';
const firebaseInitializer = 'com.google.firebase.provider.FirebaseInitProvider';
const huaweiDeviceInitializer = 'com.huawei.hms.aaid.InitProvider';
const huaweiInitializer = 'com.huawei.agconnect.core.provider.AGConnectInitializeProvider';
const metadata = new Set([
  'firebase_messaging_auto_init_enabled',
  'firebase_messaging_installation_id_enabled',
  'firebase_analytics_collection_enabled',
  'com.google.firebase.messaging.default_notification_channel_id',
  'com.google.firebase.messaging.default_notification_icon',
  'com.huawei.hms.client.appid',
  'push_kit_auto_init_enabled',
  'com.hihonor.push.app_id',
  'com.vivo.push.app_id',
  'com.vivo.push.api_key',
]);

function configureManifest(manifest, app, channels) {
  manifest.$['xmlns:tools'] = 'http://schemas.android.com/tools';
  for (const kind of ['service', 'receiver', 'provider', 'meta-data']) {
    app[kind] = (app[kind] ?? []).filter((node) => {
      const name = node.$['android:name'];
      if (kind === 'meta-data') return !metadata.has(name);
      if (kind === 'provider')
        return ![firebaseInitializer, huaweiInitializer, huaweiDeviceInitializer].includes(name);
      return !name.startsWith(`${packageName}.`);
    });
  }
  const connect = (kind, type, actions, exported = false) =>
    app[kind].push({
      $: { 'android:name': `${packageName}.${type}`, 'android:exported': String(exported) },
      'intent-filter': [{ action: actions.map((name) => ({ $: { 'android:name': name } })) }],
    });
  const set = (name, value, field = 'value') =>
    app['meta-data'].push({
      $: { 'android:name': name, [`android:${field}`]: value },
    });
  const removeProvider = (name) =>
    app.provider.push({
      $: { 'android:name': name, 'tools:node': 'remove' },
    });

  if (channels.fcm) {
    removeProvider(firebaseInitializer);
    set('firebase_messaging_auto_init_enabled', 'false');
    set('firebase_messaging_installation_id_enabled', 'true');
    set('firebase_analytics_collection_enabled', 'false');
    set('com.google.firebase.messaging.default_notification_channel_id', 'roamie.activity');
    set(
      'com.google.firebase.messaging.default_notification_icon',
      '@drawable/roamie_notification',
      'resource',
    );
    connect('service', 'FcmService', ['com.google.firebase.MESSAGING_EVENT']);
  }
  if (channels.huawei) {
    removeProvider(huaweiInitializer);
    removeProvider(huaweiDeviceInitializer);
    set('com.huawei.hms.client.appid', `appid=${channels.huawei.appId}`);
    set('push_kit_auto_init_enabled', 'false');
    connect('service', 'HuaweiService', ['com.huawei.push.action.MESSAGING_EVENT']);
  }
  if (channels.honor) {
    set('com.hihonor.push.app_id', channels.honor.appId);
    connect('service', 'HonorService', ['com.hihonor.push.action.MESSAGING_EVENT']);
  }
  if (channels.xiaomi) {
    // The Mi Push AAR requires a discoverable receiver. Only signed
    // distributions that select Xiaomi install this entry point.
    connect(
      'receiver',
      'XiaomiReceiver',
      [
        'com.xiaomi.mipush.RECEIVE_MESSAGE',
        'com.xiaomi.mipush.MESSAGE_ARRIVED',
        'com.xiaomi.mipush.ERROR',
      ],
      true,
    );
  }
  if (channels.vivo) {
    set('com.vivo.push.app_id', channels.vivo.appId);
    set('com.vivo.push.api_key', channels.vivo.apiKey);
    connect('receiver', 'VivoReceiver', ['com.vivo.pushclient.action.RECEIVE']);
  }
}

module.exports = { configureManifest };
