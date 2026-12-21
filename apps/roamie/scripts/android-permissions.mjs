// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import build from "../mobile/plugins/android-build.json" with { type: "json" };

const receiver = "dev.omachine.roamie.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION";
const huaweiMessage = "dev.omachine.roamie.permission.PROCESS_PUSH_MSG";
const huaweiProvider = "dev.omachine.roamie.permission.PUSH_PROVIDER";
const xiaomiMessage = "dev.omachine.roamie.permission.MIPUSH_RECEIVE";

// Changes to the SDKs' merged manifest require review, including declarations
// added by transitive dependencies. Never derive this list from the APK.
const channels = {
  fcm: { requests: ["com.google.android.c2dm.permission.RECEIVE"] },
  huawei: {
    requests: [huaweiMessage, huaweiProvider],
    declarations: [huaweiMessage, huaweiProvider, "dev.omachine.roamie.permission.PUSH_WRITE_PROVIDER"],
  },
  honor: { requests: ["com.hihonor.push.permission.READ_PUSH_NOTIFICATION_INFO"] },
  xiaomi: {
    requests: ["android.permission.ACCESS_WIFI_STATE", xiaomiMessage],
    declarations: [xiaomiMessage],
  },
  oppo: { requests: [] },
  vivo: { requests: [] },
};

function checkList(expected, actual) {
  for (const name of actual) {
    if (!expected.has(name)) throw new Error("Unexpected APK permission " + name);
  }
  for (const name of expected) {
    if (!actual.has(name)) throw new Error("APK missing permission " + name);
  }
}

export function verifyAndroidPermissions(dump, providers, debug) {
  if (!Array.isArray(providers) || new Set(providers).size !== providers.length) {
    throw new Error("Invalid Android notification catalog");
  }
  const expected = new Set([
    ...build.permissions,
    "android.permission.VIBRATE",
    "android.permission.WAKE_LOCK",
    receiver,
  ]);
  const declarations = new Set([receiver]);
  if (debug) expected.add("android.permission.SYSTEM_ALERT_WINDOW");
  for (const provider of providers) {
    if (typeof provider !== "string" || !Object.hasOwn(channels, provider)) {
      throw new Error("Unknown Android notification provider");
    }
    for (const name of channels[provider].requests) expected.add(name);
    for (const name of channels[provider].declarations ?? []) declarations.add(name);
  }

  const requested = new Set();
  const declared = new Set();
  for (const line of dump.split(/\r?\n/)) {
    if (!line || line === "package: dev.omachine.roamie") continue;
    const request = /^uses-permission(?:-sdk-\d+)?: name='([^']+)'$/.exec(line);
    const declaration = /^permission: ([\w.]+)$/.exec(line);
    if (request) requested.add(request[1]);
    else if (declaration) declared.add(declaration[1]);
    else throw new Error("Unrecognized aapt2 permission record");
  }
  checkList(expected, requested);
  checkList(declarations, declared);
}
