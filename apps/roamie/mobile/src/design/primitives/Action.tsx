// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { LucideIcon } from 'lucide-react-native';
import { type ReactNode, useRef, useState } from 'react';
import {
  ActivityIndicator,
  Pressable,
  type PressableProps,
  type StyleProp,
  View,
  type ViewStyle,
} from 'react-native';
import { useTheme } from '../Theme';
import { radius, size, space } from '../tokens';
import { Text } from './Text';

type Tone = 'plain' | 'surface' | 'primary' | 'danger';
type ActionProps = Omit<PressableProps, 'style' | 'children' | 'accessibilityLabel'> & {
  label: string;
  icon?: LucideIcon;
  tone?: Tone;
  busy?: boolean;
  iconOnly?: boolean;
  style?: StyleProp<ViewStyle>;
  children?: ReactNode;
};

export function Action({
  label,
  icon: Icon,
  tone = 'plain',
  disabled,
  busy,
  iconOnly,
  children,
  style,
  ...props
}: ActionProps) {
  const { colors } = useTheme();
  const [focused, setFocused] = useState(false);
  const touching = useRef(false);
  const solid = tone === 'primary';
  const foreground = solid ? 'onPrimary' : tone === 'danger' ? 'danger' : 'ink';
  const background = solid ? colors.primary : tone === 'surface' ? colors.raised : undefined;
  const inactive = !!(disabled || busy);
  return (
    <Pressable
      {...props}
      accessible
      accessibilityRole={props.accessibilityRole ?? 'button'}
      accessibilityLabel={label}
      accessibilityState={{ ...props.accessibilityState, disabled: inactive, busy }}
      disabled={inactive}
      onPressIn={(event) => {
        touching.current = true;
        setFocused(false);
        props.onPressIn?.(event);
      }}
      onPressOut={(event) => {
        touching.current = false;
        props.onPressOut?.(event);
      }}
      onFocus={(event) => {
        setFocused(!touching.current);
        props.onFocus?.(event);
      }}
      onBlur={(event) => {
        setFocused(false);
        props.onBlur?.(event);
      }}
      style={({ pressed }) => [
        {
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'center',
          gap: space.small,
          borderRadius: radius.round,
          minHeight: size.action,
          minWidth: size.action,
          paddingHorizontal: iconOnly || children ? 0 : space.regular,
          paddingVertical: iconOnly || children ? 0 : space.medium,
          backgroundColor: background,
        },
        style,
        {
          opacity: inactive ? 0.48 : solid && (pressed || focused) ? 0.8 : 1,
          ...(solid
            ? {}
            : pressed
              ? { backgroundColor: colors.pressed }
              : focused
                ? { backgroundColor: colors.focus }
                : {}),
        },
      ]}
    >
      {busy ? (
        <ActivityIndicator color={colors[foreground]} />
      ) : (
        Icon && <Icon size={size.icon} strokeWidth={1.95} color={colors[foreground]} />
      )}
      {children ??
        (!iconOnly && (
          <Text variant="action" tone={foreground} style={{ textAlign: 'center', flexShrink: 1 }}>
            {label}
          </Text>
        ))}
    </Pressable>
  );
}

export function Row({
  title,
  titleLines,
  detail,
  detailLines,
  icon: Icon,
  trailing,
  destructive,
  ...props
}: {
  title: string;
  titleLines?: number;
  detail?: string;
  detailLines?: number;
  icon?: LucideIcon;
  trailing?: ReactNode;
  destructive?: boolean;
} & Omit<ActionProps, 'label' | 'children' | 'tone'>) {
  const { colors } = useTheme();
  const label = [title, detail].filter(Boolean).join(', ');
  const style: StyleProp<ViewStyle> = [
    {
      flexDirection: 'row',
      alignItems: 'center',
      minHeight: size.bar,
      paddingHorizontal: space.regular,
      paddingVertical: space.medium,
      gap: space.medium,
      borderRadius: radius.medium,
    },
    props.style,
  ];
  const content = (
    <>
      {Icon && (
        <Icon color={destructive ? colors.danger : colors.ink} size={size.icon} strokeWidth={1.8} />
      )}
      <View style={{ flex: 1, gap: space.hair }}>
        <Text tone={destructive ? 'danger' : 'ink'} variant="action" numberOfLines={titleLines}>
          {title}
        </Text>
        {!!detail && (
          <Text tone="secondary" variant="detail" numberOfLines={detailLines}>
            {detail}
          </Text>
        )}
      </View>
      {trailing}
    </>
  );
  if (!props.onPress && !props.onLongPress && !props.disabled && !props.busy) {
    return (
      <View accessible accessibilityLabel={label} style={style}>
        {content}
      </View>
    );
  }
  return (
    <Action label={label} {...props} style={style}>
      {content}
    </Action>
  );
}
