// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { verifySources } from '../../../scripts/verify-ui.mjs';

const cases = [
  ['import cycle', { 'bridge/a.ts': "import './b';", 'bridge/b.ts': "export * from './a';" }],
  [
    'illegal dependency',
    { 'features/chat/r.tsx': "import '@/features/bots/Bot';", 'features/bots/Bot.tsx': '' },
  ],
  [
    'illegal dependency',
    { 'bridge/x.ts': "import('../navigation/root');", 'navigation/root.tsx': '' },
  ],
  [
    'native bridge bypass',
    { 'design/Button.tsx': "import { requireNativeModule as load } from 'expo';" },
  ],
  ['native bridge bypass', { 'features/chat/r.tsx': "require('expo-modules-core');" }],
  [
    'use a shared primitive',
    { 'features/chat/r.tsx': "import { Pressable as P } from 'react-native';" },
  ],
  [
    'use the shared Field',
    { 'design/Other.tsx': "import { TextInput as Edit } from 'react-native';" },
  ],
  [
    'disable fullscreen editing',
    { 'design/primitives/Field.tsx': 'const field = <TextInput disableFullscreenUI={false} />' },
  ],
  [
    'hide the Android underline',
    {
      'design/primitives/Field.tsx':
        'const field = <TextInput disableFullscreenUI underlineColorAndroid="transparent" {...props} />',
    },
  ],
  [
    'focus cannot add a border',
    { 'design/Other.tsx': 'const style = {borderColor: focused ? ink : background};' },
  ],
  ['raw color', { 'features/chat/r.tsx': "const background = '#ffc000';" }],
  ['raw color', { 'avatar/Face.tsx': "const eyes = '#fff';" }],
  [
    'illegal dependency',
    {
      'bridge/x.ts': "import palette from '../design/identity.json';",
      'design/identity.json': '{}',
    },
  ],
  ['raw spacing', { 'features/chat/r.tsx': 'const s = { marginLeft: 11 };' }],
  ['raw typography', { 'features/chat/r.tsx': 'const s = { fontSize: 17 };' }],
  ['untranslated text', { 'features/chat/r.tsx': 'const title = <Text>发送</Text>;' }],
  ['untranslated expression', { 'features/chat/r.tsx': "const title = <Text>{'Send'}</Text>;" }],
  ['untranslated attribute', { 'features/chat/r.tsx': 'const a = <Action label="Send" />;' }],
  ['missing translation', { 'i18n/messages.ts': "const messages = { save: ['Save'] };" }],
  [
    'translation parameters differ',
    { 'i18n/messages.ts': "const messages = { x: ['Hi {you}', '你好 {name}'] };" },
  ],
];
for (const [index, [failure, files]] of cases.entries()) {
  test(`rejects ${failure} (${index})`, () => {
    assert.ok(
      verifySources(new Map(Object.entries(files))).some((error) => error.includes(failure)),
    );
  });
}

test('allows layout and physical dimensions that depend on the screen', () => {
  const sources = new Map([
    [
      'features/chat/r.tsx',
      'const style = {flex: 1, width: screenWidth / 2, padding: space.medium};',
    ],
  ]);
  assert.deepEqual(verifySources(sources), []);
});
