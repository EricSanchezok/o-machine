// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { ComponentType } from 'react';
import Svg, { Circle, Path, Rect } from 'react-native-svg';

type GlyphProps = { size: number; color: string; strokeWidth?: number };
export type Glyph = ComponentType<GlyphProps>;

// Native equivalents of Homie's BotsIcon, CapabilitiesIcon and PreferencesIcon
// (apps/homie/web/src/design/icons.tsx). Keep the web and mobile bundles independent.
export function LibraryIcon({ size, color }: GlyphProps) {
  return (
    <Svg width={size} height={size} viewBox="0 0 24 24" fill={color}>
      <Rect x={3} y={5} width={4.5} height={15} rx={1.6} />
      <Rect x={9} y={3.5} width={4.5} height={16.5} rx={1.6} opacity={0.58} />
      <Rect x={14.4} y={6.5} width={4.4} height={14.2} rx={1.6} transform="rotate(-14 14.4 6.5)" />
    </Svg>
  );
}

export function BotsIcon({ size, color }: GlyphProps) {
  return (
    <Svg width={size} height={size} viewBox="0 0 24 24" fill={color}>
      <Circle cx={12} cy={12} r={4.2} />
      <Circle cx={18.2} cy={6.4} r={2.3} opacity={0.65} />
      <Circle cx={6.2} cy={17.8} r={2} opacity={0.45} />
    </Svg>
  );
}

export function CapabilitiesIcon({ size, color }: GlyphProps) {
  return (
    <Svg width={size} height={size} viewBox="0 0 24 24" fill={color}>
      <Circle cx={7.5} cy={7.5} r={3.1} />
      <Circle cx={16.5} cy={7.5} r={3.1} opacity={0.6} />
      <Circle cx={7.5} cy={16.5} r={3.1} opacity={0.6} />
      <Circle cx={16.5} cy={16.5} r={3.1} />
    </Svg>
  );
}

export function PreferencesIcon({ size, color }: GlyphProps) {
  return (
    <Svg width={size} height={size} viewBox="0 0 24 24" fill={color}>
      <Rect x={4} y={6.8} width={16} height={2.4} rx={1.2} opacity={0.38} />
      <Circle cx={9.5} cy={8} r={3} />
      <Rect x={4} y={14.8} width={16} height={2.4} rx={1.2} opacity={0.38} />
      <Circle cx={15} cy={16} r={3} />
    </Svg>
  );
}

export function ActivityIcon({ size, color }: GlyphProps) {
  return (
    <Svg width={size} height={size} viewBox="0 0 24 24" fill={color}>
      <Rect x={5} y={5} width={2} height={14} rx={1} opacity={0.25} />
      <Circle cx={6} cy={6} r={3} />
      <Circle cx={6} cy={18} r={2.5} opacity={0.65} />
      <Rect x={12} y={4.8} width={9} height={2.4} rx={1.2} />
      <Rect x={12} y={16.8} width={6.5} height={2.4} rx={1.2} opacity={0.65} />
    </Svg>
  );
}

export function ConversationIcon({ size, color }: GlyphProps) {
  return (
    <Svg width={size} height={size} viewBox="0 0 24 24" fill={color}>
      <Rect x={3.5} y={4.5} width={17} height={12.5} rx={5.5} />
      <Path d="M8.5 16.5v3.2c0 .6.7.9 1.15.5l4-3.7H8.5Z" />
    </Svg>
  );
}
