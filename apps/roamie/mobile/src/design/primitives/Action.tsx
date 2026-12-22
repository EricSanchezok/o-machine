// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import ChevronRight from 'lucide-react-native/icons/chevron-right';
import { type ReactNode, useRef, useState } from 'react';
import {
  ActivityIndicator,
  Pressable,
  type PressableProps,
  type StyleProp,
  View,
  type ViewStyle,
} from 'react-native';
import type { Glyph } from '../glyphs';
import { useTheme } from '../Theme';
import { floatingSurface, radius, size, space } from '../tokens';
import { Text } from './Text';

type Tone = 'plain' | 'subtle' | 'surface' | 'floating' | 'primary' | 'danger' | 'viewer';
export type ActionAlternatives = Pick<
  PressableProps,
  'accessibilityActions' | 'onAccessibilityAction'
>;
type ActionProps = Omit<PressableProps, 'style' | 'children' | 'accessibilityLabel'> & {
  label: string;
  icon?: Glyph;
  tone?: Tone;
  busy?: boolean;
  iconOnly?: boolean;
  insetIcon?: boolean;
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
  insetIcon,
  children,
  style,
  ...props
}: ActionProps) {
  const { colors, reduceMotion } = useTheme();
  const [focused, setFocused] = useState(false);
  const touching = useRef(false);
  const solid = tone === 'primary';
  const inactive = !!(disabled || busy);
  const showFocus = focused && !inactive;
  const filled = solid || tone === 'viewer';
  const focusColor = solid ? colors.live : tone === 'viewer' ? colors.viewerFocus : colors.focus;
  const foreground =
    tone === 'subtle'
      ? 'secondary'
      : tone === 'viewer'
        ? 'viewerInk'
        : solid
          ? 'onPrimary'
          : tone === 'danger'
            ? 'danger'
            : 'ink';
  const background =
    tone === 'viewer'
      ? colors.viewerAction
      : solid
        ? colors.primary
        : tone === 'surface'
          ? colors.raised
          : undefined;
  const glyph = busy ? (
    <ActivityIndicator color={colors[foreground]} />
  ) : (
    Icon && (
      <Icon
        size={insetIcon || tone === 'subtle' ? size.smallIcon : size.icon}
        strokeWidth={2}
        color={showFocus && !filled && tone !== 'danger' ? colors.live : colors[foreground]}
      />
    )
  );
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
          backgroundColor: insetIcon ? undefined : background,
        },
        tone === 'floating' && floatingSurface(colors),
        style,
        {
          ...(!reduceMotion && iconOnly && pressed ? { transform: [{ scale: 0.94 }] } : null),
          opacity: inactive ? 0.48 : pressed && (filled || insetIcon) ? 0.8 : 1,
        },
        !insetIcon && !filled && pressed && { backgroundColor: colors.pressed },
        !insetIcon && showFocus && { backgroundColor: focusColor },
      ]}
    >
      {insetIcon ? (
        <View
          pointerEvents="none"
          style={{
            width: size.buttonFace,
            height: size.buttonFace,
            borderRadius: radius.round,
            backgroundColor: showFocus ? focusColor : background,
            alignItems: 'center',
            justifyContent: 'center',
          }}
        >
          {glyph}
        </View>
      ) : (
        glyph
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
  disclosure,
  checked,
  destructive,
  ...props
}: {
  title: string;
  titleLines?: number;
  detail?: string;
  detailLines?: number;
  icon?: Glyph;
  trailing?: ReactNode;
  disclosure?: boolean;
  checked?: boolean;
  destructive?: boolean;
} & Omit<ActionProps, 'label' | 'children' | 'tone'>) {
  const { colors } = useTheme();
  const label = [title, detail].filter(Boolean).join(', ');
  const style: StyleProp<ViewStyle> = [
    {
      flexDirection: 'row',
      alignItems: 'center',
      minHeight: size.field,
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
        <Text
          tone={destructive ? 'danger' : 'ink'}
          variant={detail ? 'row' : 'body'}
          numberOfLines={titleLines}
        >
          {title}
        </Text>
        {!!detail && (
          <Text tone="secondary" variant="detail" numberOfLines={detailLines}>
            {detail}
          </Text>
        )}
      </View>
      {checked !== undefined ? (
        <View style={{ width: size.icon }}>
          {checked && <Check size={size.icon} color={colors.live} />}
        </View>
      ) : (
        (trailing ??
        (disclosure && <ChevronRight size={size.smallIcon} color={colors.secondary} />))
      )}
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
    <Action
      label={label}
      {...props}
      accessibilityRole={checked === undefined ? props.accessibilityRole : 'radio'}
      accessibilityState={
        checked === undefined ? props.accessibilityState : { ...props.accessibilityState, checked }
      }
      style={style}
    >
      {content}
    </Action>
  );
}
