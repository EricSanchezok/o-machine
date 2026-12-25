// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import ts from 'typescript';

const read = (relative) => readFileSync(new URL(`../../${relative}`, import.meta.url), 'utf8');
const root = 'modules/roamie-core-bridge/';
const kotlin = read(
  `${root}android/src/main/java/dev/omachine/roamie/bridge/RoamieCoreBridgeModule.kt`,
);
const swift = read(`${root}ios/RoamieCoreBridgeModule.swift`);
const client = ts.createSourceFile(
  'client.ts',
  read('src/bridge/client.ts'),
  ts.ScriptTarget.Latest,
  true,
);
const aliases = new Set(['BotCommand', 'InputSource', 'VoiceCommand', 'keyof DevicePreferences']);

function clientParameter(parameter) {
  const name = parameter.name.getText(client);
  const type = parameter.type.getText(client);
  const nullable = type.endsWith(' | null');
  const actual = type.replace(/ \| null$/, '');
  const strings = actual.split(' | ').every((item) => /^'[^']+'$/.test(item));
  const kind = strings || aliases.has(actual) ? 'string' : actual;
  return `${name}:${kind}${nullable ? '?' : ''}`;
}

function nativeParameter(parameter) {
  const [name, raw] = parameter.split(':').map((value) => value.trim());
  const type = raw.replace(/\?$/, '');
  const kind = {
    String: 'string',
    Int: 'number',
    Double: 'number',
    Bool: 'boolean',
    Boolean: 'boolean',
    '[String]': 'string[]',
    'List<String>': 'string[]',
  }[type];
  assert.ok(kind, `Unexpected bridge parameter ${parameter}`);
  if (name === 'synthesisSpeed') assert.equal(type, 'Double', 'Preserve fractional rates');
  return `${name}:${kind}${raw.endsWith('?') ? '?' : ''}`;
}

// Parse the small, explicit Expo declaration headers. Native compiler checks and
// on-device probes cover the bodies. Preserve names to catch transposed strings.
function nativeMethods(source, platform) {
  const result = new Map();
  for (const match of source.matchAll(
    /\b(AsyncFunction|Function)\("(\w+)"\)(?: Coroutine)?\s*\{/g,
  )) {
    const [, kind, name] = match;
    const body = source.slice(match.index + match[0].length);
    const header =
      platform === 'ios' ? /^\s*\(([^()]*)\)\s*in/.exec(body) : /^\s*([\w\s:,?<>]*)->/.exec(body);
    const args = header?.[1].trim() ? header[1].split(',').map((value) => value.trim()) : [];
    const async = kind === 'AsyncFunction';
    if (platform === 'ios' && async) assert.equal(args.pop(), 'promise: Promise', name);
    assert.ok(!result.has(name), `Duplicate method ${name}`);
    result.set(name, { async, parameters: args.map(nativeParameter) });
  }
  return result;
}

for (const [platform, source] of [
  ['android', kotlin],
  ['ios', swift],
]) {
  test(
    platform +
      ' implements every client action with matching parameter names, order, types and nullability',
    () => {
      const bridge = client.statements.find(
        (node) => ts.isClassDeclaration(node) && node.name?.text === 'CoreBridge',
      );
      const methods = nativeMethods(source, platform);
      for (const item of bridge.members) {
        const name = item.name.text;
        assert.deepEqual(
          methods.get(name),
          {
            async: item.type.getText(client).startsWith('Promise<'),
            parameters: item.parameters.map(clientParameter),
          },
          name,
        );
        methods.delete(name);
      }
      assert.deepEqual([...methods.keys()], []);
    },
  );
  test(`${platform} publishes the same module and event names`, () => {
    const events = client.statements.find(
      (node) => ts.isTypeAliasDeclaration(node) && node.name.text === 'Events',
    );
    const names = /\bEvents\(([^)]+)\)/.exec(source)[1];
    assert.deepEqual(
      JSON.parse(`[${names}]`).sort(),
      events.type.members.map((member) => member.name.text).sort(),
    );
    assert.equal(
      /\bName\("(\w+)"\)/.exec(source)[1],
      /requireNativeModule<CoreBridge>\('(\w+)'\)/.exec(client.text)[1],
    );
  });
  test(`${platform} photo results pair a request ID with dimensions only`, () => {
    const declaration = read('src/bridge/photo.ts');
    const view = read(
      root +
        (platform === 'ios'
          ? 'ios/NativePhotoView.swift'
          : 'android/src/main/java/dev/omachine/roamie/bridge/NativePhotoView.kt'),
    );
    assert.match(declaration, /source: PhotoSource;/);
    assert.match(
      declaration,
      /type PhotoLoad = \{ width: number; height: number; requestId: string \}/,
    );
    assert.match(declaration, /onPhotoLoad\?: .*NativeSyntheticEvent<PhotoLoad>/);
    assert.match(
      source,
      /View\(NativePhotoView.*\)\s*\{[^{}]+Events\("onPhotoLoad"\)\s*Prop\("source"\)/,
    );
    const display = platform === 'ios' ? read(root + 'ios/Media/PhotoDisplay.swift') : '';
    const keys = new Set(
      [...(source + view + display).matchAll(/source\?(?:\.get\(|\[)"(\w+)"/g)].map(
        (match) => match[1],
      ),
    );
    assert.deepEqual([...keys].sort(), [
      'displayPairing',
      'fit',
      'generation',
      'id',
      'kind',
      'mime',
      'name',
      'rendition',
      'requestId',
      'thumbnailPolicy',
    ]);
    for (const key of keys) assert.match(declaration, new RegExp(`\\b${key}\\??:`));
    const emitted = [...view.matchAll(/"(\w+)"(?:\s+to\s+|:\s+)/g)].map((match) => match[1]);
    assert.deepEqual(emitted.sort(), ['height', 'requestId', 'width']);
  });
}
