// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useEffect, useRef } from 'react';
import { Keyboard, Platform, TextInput, type TextInputProps } from 'react-native';
import { useTheme } from '../Theme';
import { radius, size, space, typography } from '../tokens';

export function Field({
  label,
  embedded = false,
  focusRequest,
  style,
  ...props
}: TextInputProps & { label: string; embedded?: boolean; focusRequest?: number }) {
  const { colors, dark } = useTheme();
  const input = useRef<TextInput>(null);
  useEffect(() => {
    if (!focusRequest) return;
    // Android Back can dismiss only the IME. A second focus() would be
    // ignored for that still-focused field. Reopen only on an explicit reply.
    if (Platform.OS === 'android' && input.current?.isFocused() && !Keyboard.isVisible()) {
      input.current.blur();
    }
    const frame = requestAnimationFrame(() => input.current?.focus());
    return () => cancelAnimationFrame(frame);
  }, [focusRequest]);
  return (
    <TextInput
      {...props}
      ref={input}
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
