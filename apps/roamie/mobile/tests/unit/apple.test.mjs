// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { readIosDeploymentTarget } from '../../../scripts/native-tools.mjs';

const require = createRequire(import.meta.url);
const plist = require('@expo/plist').default;
const xcode = require('xcode');
const { installBindings, installEntry } = require('../../plugins/ios/entry.cjs');
const { configureProject } = require('../../plugins/ios/project.cjs');
const { extensions, writeResources } = require('../../plugins/ios/targets.cjs');
const mobile = fileURLToPath(new URL('../../', import.meta.url));
const { version } = JSON.parse(readFileSync(join(mobile, 'package.json'), 'utf8'));
const group = 'com.apple.security.application-groups';
const config = {
  version,
  ios: {
    bundleIdentifier: 'dev.omachine.roamie',
    entitlements: { [group]: ['group.dev.omachine.roamie'] },
  },
};
function template(file) {
  const archive = join(mobile, 'node_modules/expo/template.tgz');
  return execFileSync('tar', ['-xOf', archive, `package/ios/${file}`], {
    encoding: 'utf8',
  }).replaceAll('HelloWorld', 'Roamie');
}

test('Expo startup intercepts invitations before React and fails closed on incompatible templates', () => {
  const raw = template('HelloWorld/AppDelegate.swift');
  const entry = installEntry(raw);
  assert.equal(installEntry(entry), entry);
  assert.match(entry, /launchOptions: safeOptions\)/);
  assert.doesNotMatch(entry, /launchOptions: launchOptions\)/);
  assert.ok(
    entry.indexOf('if RoamieSystemEntry.shared.open(url)') <
      entry.indexOf('RCTLinkingManager.application'),
  );
  assert.throws(() =>
    installEntry(raw.replace('launchOptions: launchOptions)', 'launchOptions: nil)')),
  );
  assert.throws(() =>
    installEntry(entry.replace('launchOptions: safeOptions)', 'launchOptions: launchOptions)')),
  );
  const pods = installBindings(template('Podfile'));
  assert.equal(installBindings(pods), pods);
  assert.ok(pods.includes("pod 'RoamieBindings'"));
});

test('Apple extension targets have isolated sources, private entitlements and one stable embedding phase', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'roamie-apple-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const path = join(root, 'project.pbxproj');
  writeFileSync(path, template('HelloWorld.xcodeproj/project.pbxproj'));
  writeResources(root, config);
  function generate() {
    const project = xcode.project(path).parseSync();
    configureProject(project, config);
    const contents = project.writeSync();
    writeFileSync(path, contents);
    return contents;
  }
  const once = generate();
  assert.equal(generate(), once);
  const project = xcode.project(path).parseSync();
  const {
    PBXNativeTarget,
    PBXBuildFile,
    PBXFileReference,
    PBXCopyFilesBuildPhase,
    PBXSourcesBuildPhase,
  } = project.hash.project.objects;
  const targets = Object.values(PBXNativeTarget).filter((t) => t.isa);
  const app = project.getFirstTarget().firstTarget;
  assert.equal(targets.length, extensions.length + 1);
  assert.equal(app.dependencies.length, extensions.length);
  const embeds = app.buildPhases
    .map((p) => PBXCopyFilesBuildPhase[p.value])
    .filter((p) => Number(p?.dstSubfolderSpec) === 13);
  assert.equal(embeds.length, 1);
  const products = embeds[0].files.map((p) => PBXBuildFile[p.value].fileRef);
  assert.equal(products.length, extensions.length);
  for (const { name, sources } of extensions) {
    const target = targets.find((t) => t.name.replaceAll('"', '') === name);
    assert.ok(products.includes(target.productReference));
    const phase = target.buildPhases.map((p) => PBXSourcesBuildPhase[p.value]).find(Boolean);
    const paths = phase.files.map((f) =>
      PBXFileReference[PBXBuildFile[f.value].fileRef].path.replaceAll('"', ''),
    );
    assert.deepEqual(paths, [...sources]);
    for (const source of paths) {
      assert.doesNotMatch(
        source,
        /Keychain|FFI|Runtime|DeviceHost|Voice|BridgeModule|\/Notifications\//,
      );
      assert.ok(existsSync(join(mobile, 'ios', source)), source);
    }
    const read = (file) => plist.parse(readFileSync(join(root, name, file), 'utf8'));
    assert.deepEqual({ ...read(`${name}.entitlements`) }, config.ios.entitlements);
    const entry = read('Info.plist').NSExtension;
    assert.ok(entry.NSExtensionPointIdentifier);
    if (name === 'RoamieWidget') {
      assert.equal(entry.NSExtensionPointIdentifier, 'com.apple.widgetkit-extension');
      assert.equal(entry.NSExtensionPrincipalClass, undefined);
      assert.ok(paths.some((source) => source.endsWith('/RoamieLiveActivity.swift')));
      for (const source of paths) {
        assert.doesNotMatch(
          readFileSync(join(mobile, 'ios', source), 'utf8'),
          /import (?:o_machine|Expo|Security|Network)/,
        );
      }
    }
    assert.equal(read('PrivacyInfo.xcprivacy').NSPrivacyTracking, false);
    assert.deepEqual(read('PrivacyInfo.xcprivacy').NSPrivacyCollectedDataTypes, []);
  }
  const appPrivacy = plist.parse(
    readFileSync(join(root, 'Roamie', 'PrivacyInfo.xcprivacy'), 'utf8'),
  );
  assert.equal(appPrivacy.NSPrivacyTracking, false);
  assert.deepEqual(
    appPrivacy.NSPrivacyCollectedDataTypes.map((entry) => entry.NSPrivacyCollectedDataType),
    ['NSPrivacyCollectedDataTypePreciseLocation', 'NSPrivacyCollectedDataTypeCoarseLocation'],
  );
  for (const entry of appPrivacy.NSPrivacyCollectedDataTypes) {
    assert.equal(entry.NSPrivacyCollectedDataTypeLinked, false);
    assert.equal(entry.NSPrivacyCollectedDataTypeTracking, false);
    assert.deepEqual(entry.NSPrivacyCollectedDataTypePurposes, [
      'NSPrivacyCollectedDataTypePurposeAppFunctionality',
    ]);
  }
  for (const locale of ['en', 'zh-Hans']) {
    const usage = readFileSync(
      join(root, 'Roamie', `${locale}.lproj`, 'InfoPlist.strings'),
      'utf8',
    );
    for (const permission of ['Camera', 'Microphone', 'LocalNetwork', 'LocationWhenInUse']) {
      assert.ok(usage.includes(`NS${permission}UsageDescription`));
    }
  }
});

test('iOS FFI build deployment target stays aligned with RoamieBindings.podspec and Xcode targets', () => {
  const target = readIosDeploymentTarget();
  assert.match(target, /^\d+\.\d+$/);
  const projectPlugin = readFileSync(join(mobile, 'plugins/ios/project.cjs'), 'utf8');
  assert.ok(
    projectPlugin.includes(`IPHONEOS_DEPLOYMENT_TARGET: '${target}'`),
    `Expected project.cjs to declare IPHONEOS_DEPLOYMENT_TARGET '${target}'`,
  );
});
