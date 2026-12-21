// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { TextStyle, ViewStyle } from 'react-native';
import identity from './identity.json';

export type Appearance = 'system' | 'light' | 'dark';
export type Palette = Readonly<Record<keyof typeof light, string>>;

const light = {
  ...identity.light,
  panel: '#F4F4F4',
  surface: '#FFFFFF',
  raised: '#EEEEF0',
  pressed: '#E4E4E6',
  focus: '#E1EEEB',
  ink: '#0B0B0B',
  secondary: '#626267',
  divider: '#DEDEE0',
  primary: '#0B0B0B',
  onPrimary: '#FFFFFF',
  outgoing: '#0B0B0B',
  outgoingText: '#FFFFFF',
  outgoingFocus: '#384341',
  incoming: '#F2F2F1',
  messageFocus: '#E2ECEB',
  liveSurface: '#E0F2EB',
  danger: '#B12D35',
  dangerSurface: '#FDEBEC',
  scrim: 'rgba(12,12,15,0.24)',
  veil: 'rgba(208,208,208,0.86)',
  shadow: '#141414',
  viewer: '#000000',
  viewerInk: '#FFFFFF',
  viewerAction: 'rgba(45,45,47,0.88)',
  viewerFocus: '#3B5652',
} as const;

const dark: Palette = {
  ...identity.dark,
  panel: '#101010',
  surface: '#2C2C2E',
  raised: '#3D3D42',
  pressed: '#47474A',
  focus: '#2A4140',
  ink: '#F8F8F8',
  secondary: '#B7B7BD',
  divider: '#414144',
  primary: '#FAFAFA',
  onPrimary: '#111111',
  outgoing: '#5C5C5C',
  outgoingText: '#FFFFFF',
  outgoingFocus: '#3B5652',
  incoming: '#222222',
  messageFocus: '#293E3B',
  liveSurface: '#153E36',
  danger: '#FFA7AB',
  dangerSurface: '#491F27',
  scrim: 'rgba(0,0,0,0.54)',
  veil: 'rgba(10,10,10,0.93)',
  shadow: '#000000',
  viewer: '#000000',
  viewerInk: '#FFFFFF',
  viewerAction: 'rgba(45,45,47,0.88)',
  viewerFocus: '#3B5652',
};

export const palettes = { light, dark } as const;
export const space = {
  hair: 2,
  tiny: 4,
  snug: 6,
  small: 8,
  medium: 12,
  inset: 14,
  regular: 16,
  large: 20,
  wide: 24,
  section: 32,
  hero: 48,
} as const;
export const radius = {
  message: 20,
  small: 10,
  medium: 16,
  bubble: 22,
  sheet: 28,
  round: 999,
} as const;
export const size = {
  action: 48,
  bar: 56,
  field: 52,
  icon: 22,
  smallIcon: 18,
  buttonFace: 34,
  thumbnail: 88,
  welcomeMark: identity.welcomeMarkSize,
  column: 720,
  recording: 68,
  attachmentPreview: 320,
  picture: 260,
  menu: 238,
  miniPhoto: 30,
} as const;
// Compare the actual reading column against the space taken by scaled text.
export function isNarrowColumn(windowWidth: number, fontScale: number) {
  return Math.min(size.column, windowWidth) / fontScale < 340;
}

export const motion = {
  press: 105,
  fade: 150,
  reveal: 210,
  settle: 265,
  hold: 400,
  pulse: 1100,
} as const;

export function floatingSurface(colors: Palette): ViewStyle {
  return {
    backgroundColor: colors.surface,
    boxShadow: [
      { offsetX: 0, offsetY: 3, blurRadius: 18, color: `${colors.shadow}15` },
      { offsetX: 0, offsetY: 1, blurRadius: 4, color: `${colors.shadow}0A` },
    ],
  };
}

export const typography = {
  display: { fontSize: 34, lineHeight: 42, fontWeight: '700', letterSpacing: -0.75 },
  heading: { fontSize: 23, lineHeight: 31, fontWeight: '700', letterSpacing: -0.4 },
  title: { fontSize: 18, lineHeight: 25, fontWeight: '600', letterSpacing: -0.25 },
  body: { fontSize: 17, lineHeight: 25 },
  message: { fontSize: 17, lineHeight: 24, letterSpacing: 0.45 },
  action: { fontSize: 16, lineHeight: 23, fontWeight: '600' },
  row: { fontSize: 16, lineHeight: 23, fontWeight: '500' },
  detail: { fontSize: 15, lineHeight: 22 },
  caption: { fontSize: 13, lineHeight: 19, fontWeight: '500' },
  quote: { fontSize: 13, lineHeight: 18 },
  time: { fontSize: 12, lineHeight: 16, fontVariant: ['tabular-nums'] },
  code: { fontSize: 15, lineHeight: 23, fontFamily: 'monospace' },
} as const satisfies Record<string, TextStyle>;
