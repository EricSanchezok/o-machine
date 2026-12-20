// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { TextStyle } from 'react-native';
import identity from './identity.json';

export type Appearance = 'system' | 'light' | 'dark';
export type Palette = Readonly<Record<keyof typeof light, string>>;

const light = {
  ...identity.light,
  surface: '#FFFFFF',
  raised: '#F0F1F0',
  pressed: '#E4E6E5',
  focus: '#E1EEEB',
  ink: '#151616',
  secondary: '#5D6463',
  divider: '#DDE0DF',
  primary: '#121414',
  onPrimary: '#FFFFFF',
  liveSurface: '#E0F2EB',
  danger: '#B12D35',
  dangerSurface: '#FDEBEC',
  scrim: 'rgba(10, 13, 14, 0.28)',
  shadow: '#121414',
} as const;

const dark: Palette = {
  ...identity.dark,
  surface: '#1E2122',
  raised: '#292D2E',
  pressed: '#373D3E',
  focus: '#304745',
  ink: '#F5F6F6',
  secondary: '#B3BABC',
  divider: '#3F4748',
  primary: '#F3F4F3',
  onPrimary: '#101213',
  liveSurface: '#153E36',
  danger: '#FFA7AB',
  dangerSurface: '#491F27',
  scrim: 'rgba(0, 0, 0, 0.52)',
  shadow: '#000000',
};

export const palettes = { light, dark } as const;
export const space = {
  hair: 2,
  tiny: 4,
  small: 8,
  medium: 12,
  regular: 16,
  large: 20,
  wide: 24,
  section: 32,
  hero: 48,
} as const;
export const radius = { small: 10, medium: 16, bubble: 22, sheet: 28, round: 999 } as const;
export const size = {
  action: 48,
  bar: 56,
  field: 52,
  icon: 23,
  smallIcon: 18,
  column: 720,
  recording: 68,
  attachmentPreview: 280,
} as const;
export const typography = {
  display: { fontSize: 34, lineHeight: 42, fontWeight: '700', letterSpacing: -0.75 },
  heading: { fontSize: 23, lineHeight: 31, fontWeight: '700', letterSpacing: -0.4 },
  title: { fontSize: 18, lineHeight: 25, fontWeight: '600' },
  body: { fontSize: 17, lineHeight: 26 },
  action: { fontSize: 16, lineHeight: 23, fontWeight: '600' },
  detail: { fontSize: 15, lineHeight: 22 },
  caption: { fontSize: 13, lineHeight: 19, fontWeight: '500' },
  code: { fontSize: 15, lineHeight: 23, fontFamily: 'monospace' },
} as const satisfies Record<string, TextStyle>;
