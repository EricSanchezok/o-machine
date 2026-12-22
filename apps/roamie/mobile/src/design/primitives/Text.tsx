// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Text as NativeText, type TextProps } from 'react-native';
import { useTheme } from '../Theme';
import { type Palette, typography } from '../tokens';

export function Text({
  variant = 'body',
  tone = 'ink',
  style,
  ...props
}: TextProps & {
  variant?: keyof typeof typography;
  tone?: keyof Palette;
}) {
  const { colors } = useTheme();
  return <NativeText {...props} style={[typography[variant], { color: colors[tone] }, style]} />;
}
