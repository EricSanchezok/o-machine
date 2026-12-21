// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { verifySources } from '../../../scripts/verify-ui.mjs';

const cases = [
  [
    'illegal chat dependency',
    {
      'features/chat/timeline/events.ts': "import type { Card } from '../messages/Card';",
      'features/chat/messages/Card.tsx': '',
    },
  ],
  [
    'illegal chat dependency',
    {
      'features/chat/media/Image.tsx': "export * from '@/features/chat/ChatScreen';",
      'features/chat/ChatScreen.tsx': '',
    },
  ],
  [
    'illegal chat dependency',
    {
      'features/chat/progress/Run.tsx': "import '../composer/Editor';",
      'features/chat/composer/Editor.tsx': '',
    },
  ],
  [
    'navigate to a chat screen',
    {
      'navigation/Root.tsx': "import 'src/features/chat/composer/Editor';",
      'features/chat/composer/Editor.tsx': '',
    },
  ],
  ['unknown chat directory', { 'features/chat/misc/Helpers.ts': '' }],
  [
    'name the state setter setNameDraft',
    { 'features/chat/r.tsx': "const [nameDraft, rename] = useState('');" },
  ],
  [
    'name the state setter setChoice',
    { 'features/chat/r.tsx': 'const [choice, select] = React.useState<string>();' },
  ],
  [
    'import icons individually',
    { 'features/chat/r.tsx': "import { Send } from 'lucide-react-native';" },
  ],
  [
    'import icons individually',
    { 'features/chat/r.tsx': "export * from 'lucide-react-native/icons';" },
  ],
  ['import cycle', { 'bridge/a.ts': "import './b';", 'bridge/b.ts': "export * from './a';" }],
  [
    'import cycle',
    {
      'bridge/a.ts': "type Value = import('src/bridge/b').Value;",
      'bridge/b.ts': "export * from '@/features/../bridge/a.js';",
    },
  ],
  [
    'illegal dependency',
    { 'bridge/a.ts': "import view = require('src/design/view');", 'design/view.ts': '' },
  ],
  [
    'use an explicit mobile dependency',
    { 'features/chat/r.tsx': "import { bridge } from 'modules/roamie-core-bridge';" },
  ],
  [
    'use named React Native imports',
    { 'features/chat/r.tsx': "import * as Native from 'react-native';" },
  ],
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
    'use a shared overlay',
    { 'features/chat/Popup.tsx': "import { Modal as Popup } from 'react-native';" },
  ],
  [
    'use a shared overlay',
    { 'design/primitives/Dialog.tsx': "import { Modal } from 'react-native';" },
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
  [
    'focus cannot add a border',
    { 'features/chat/r.tsx': 'const focusedField = {borderBottomWidth: 1};' },
  ],
  [
    'small touch target',
    { 'features/chat/r.tsx': 'const a = <Action style={[style, {minWidth:32}]} />;' },
  ],
  ['raw color', { 'features/chat/r.tsx': "const background = '#ffc000';" }],
  ['use a palette color', { 'features/chat/r.tsx': 'const icon = <Plus color="red" />;' }],
  ['raw color', { 'avatar/Face.tsx': "const eyes = '#fff';" }],
  [
    'illegal dependency',
    {
      'bridge/x.ts': "import palette from '../design/identity.json';",
      'design/identity.json': '{}',
    },
  ],
  ['raw spacing', { 'features/chat/r.tsx': 'const s = { marginLeft: 11 };' }],
  ['raw spacing', { 'features/chat/r.tsx': 'const s = { marginTop: -5 };' }],
  ['raw spacing', { 'features/chat/r.tsx': 'const s = { borderTopRightRadius: 9 };' }],
  ['raw typography', { 'features/chat/r.tsx': 'const s = { fontSize: 17 };' }],
  ['untranslated text', { 'features/chat/r.tsx': 'const title = <Text>发送</Text>;' }],
  ['untranslated expression', { 'features/chat/r.tsx': "const title = <Text>{'Send'}</Text>;" }],
  ['untranslated attribute', { 'features/chat/r.tsx': 'const a = <Action label="Send" />;' }],
  ['missing translation', { 'i18n/messages.ts': "const messages = { save: ['Save'] };" }],
  [
    'duplicate translation',
    { 'i18n/messages.ts': "const messages = { save: ['Save', '保存'], 'save': ['Write', '写'] };" },
  ],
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

test('the setter convention only applies to paired React state bindings', () => {
  const bindings = [
    'const [firstEvent] = useState(0);',
    'const [nameDraft, setNameDraft] = useState<string>();',
    'const [selection, dispatch] = useReducer(reducer, initial);',
    'const [pending, start] = useTransition();',
  ];
  assert.deepEqual(verifySources(new Map([['features/chat/r.tsx', bindings.join('\\n')]])), []);
});

test('allows a single icon and shared icon types', () => {
  const imports = [
    "import type { LucideIcon } from 'lucide-react-native';",
    "import Send from 'lucide-react-native/icons/send';",
  ];
  assert.deepEqual(verifySources(new Map([['features/chat/r.tsx', imports.join('\n')]])), []);
});

test('only BrandMark can load the in-app artwork, never the OS icons', () => {
  const source = "const mark = require('../../assets/capybara.png');";
  assert.deepEqual(verifySources(new Map([['design/BrandMark.tsx', source]])), []);
  for (const [path, reference] of [
    ['navigation/Menu.tsx', '../../assets/capybara.png'],
    ['design/Theme.tsx', '../../assets/capybara.png'],
    ['design/BrandMark.tsx', '../../assets/icon.png'],
    ['design/BrandMark.tsx', '../../assets/monochrome.png'],
    ['design/BrandMark.tsx', '../../assets/missing.png'],
    ['design/BrandMark.tsx', '../../package.json'],
    ['design/BrandMark.tsx', '../../../icons/example.png'],
  ]) {
    const errors = verifySources(new Map([[path, `const image = require('${reference}');`]]));
    assert.ok(
      errors.some((error) => error.includes('import outside source')),
      reference,
    );
  }
});

test('allows layout and physical dimensions that depend on the screen', () => {
  const sources = new Map([
    [
      'features/chat/r.tsx',
      'const style = {flex: 1, width: screenWidth / 2, padding: space.medium};',
    ],
  ]);
  assert.deepEqual(verifySources(sources), []);
});
