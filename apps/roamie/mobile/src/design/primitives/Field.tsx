// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { TextInput, type TextInputProps } from 'react-native';
import { useTheme } from '../Theme';
import { radius, size, space, typography } from '../tokens';

export function Field({
  label,
  embedded = false,
  style,
  ...props
}: TextInputProps & { label: string; embedded?: boolean }) {
  const { colors, dark } = useTheme();
  return (
    <TextInput
      {...props}
      accessibilityLabel={label}
      placeholder={props.placeholder ?? label}
      keyboardAppearance={dark ? 'dark' : 'light'}
      placeholderTextColor={colors.secondary}
      selectionColor={colors.live}
      cursorColor={colors.live}
      disableFullscreenUI
      underlineColorAndroid="transparent"
      style={[
        typography.body,
        {
          color: colors.ink,
          paddingHorizontal: embedded ? space.tiny : space.regular,
          paddingVertical: space.medium,
          borderRadius: radius.medium,
          minHeight: size.field,
          backgroundColor: embedded ? undefined : colors.raised,
        },
        style,
      ]}
    />
  );
}
