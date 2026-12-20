// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronLeft from 'lucide-react-native/icons/chevron-left';
import X from 'lucide-react-native/icons/x';
import { type ReactNode, useSyncExternalStore } from 'react';
import {
  Keyboard,
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  useWindowDimensions,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useLanguage } from '../../i18n/Language';
import { useTheme } from '../Theme';
import { radius, size, space } from '../tokens';
import { Action } from './Action';
import { Text } from './Text';

function subscribeKeyboard(notify: () => void) {
  const shown = Keyboard.addListener('keyboardDidShow', notify);
  const hidden = Keyboard.addListener('keyboardDidHide', notify);
  return () => {
    shown.remove();
    hidden.remove();
  };
}

function keyboardTop() {
  return Keyboard.metrics()?.screenY;
}

// Some Android windows resize for the IME, others draw behind it. Use the
// smaller measured extent rather than subtracting the keyboard height twice.
export function useKeyboardLayout() {
  const { height, fontScale } = useWindowDimensions();
  const insets = useSafeAreaInsets();
  const top = useSyncExternalStore(subscribeKeyboard, keyboardTop);
  const visible = top !== undefined;
  const available = Math.min(height, top ?? height) - insets.top;
  return {
    visible,
    compact: available < size.action * 9 || (visible && fontScale > 1.15),
    constrained: visible && available < size.action * 4,
  };
}

export function Page({
  title,
  back,
  action,
  children,
  scroll = true,
  footer,
}: {
  title?: string;
  back?: () => void;
  action?: ReactNode;
  children: ReactNode;
  scroll?: boolean;
  footer?: ReactNode;
}) {
  const { colors } = useTheme();
  const { t } = useLanguage();
  const insets = useSafeAreaInsets();
  const { visible: keyboard, constrained } = useKeyboardLayout();
  const edge = Math.max(insets.left, insets.right);
  return (
    <KeyboardAvoidingView
      style={{
        flex: 1,
        backgroundColor: colors.canvas,
        paddingTop: insets.top,
        paddingHorizontal: edge,
      }}
      behavior={Platform.OS === 'ios' || keyboard ? 'padding' : undefined}
    >
      <View
        style={{
          flex: 1,
          alignSelf: 'center',
          width: '100%',
          maxWidth: size.column,
          paddingBottom: keyboard ? 0 : insets.bottom,
        }}
      >
        {!!title && constrained && (
          <Text
            accessibilityRole="header"
            variant="caption"
            numberOfLines={1}
            style={{ textAlign: 'center' }}
          >
            {title}
          </Text>
        )}
        {!!title && !constrained && (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              paddingHorizontal: space.small,
              minHeight: size.bar,
            }}
          >
            {back ? (
              <Action iconOnly icon={ChevronLeft} label={t('back')} onPress={back} />
            ) : (
              <View style={{ width: size.action }} />
            )}
            <Text
              accessibilityRole="header"
              variant="title"
              numberOfLines={2}
              style={{ flex: 1, textAlign: 'center' }}
            >
              {title}
            </Text>
            {action ?? <View style={{ width: size.action }} />}
          </View>
        )}
        {scroll ? (
          <ScrollView
            keyboardShouldPersistTaps="handled"
            keyboardDismissMode="on-drag"
            contentContainerStyle={{
              padding: space.regular,
              paddingBottom: space.wide,
              gap: space.medium,
              flexGrow: 1,
            }}
          >
            {children}
            {constrained && footer}
          </ScrollView>
        ) : (
          children
        )}
        {footer && (!constrained || !scroll) && (
          <View style={{ paddingHorizontal: space.regular, paddingVertical: space.medium }}>
            {footer}
          </View>
        )}
      </View>
    </KeyboardAvoidingView>
  );
}

export function Sheet({
  title,
  dismiss,
  children,
  side = false,
}: {
  title: string;
  dismiss: () => void;
  children: ReactNode;
  side?: boolean;
}) {
  const { colors, reduceMotion } = useTheme();
  const { visible: keyboard, constrained } = useKeyboardLayout();
  const insets = useSafeAreaInsets();
  const { t } = useLanguage();
  const header = (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        paddingLeft: space.small,
        marginBottom: space.small,
      }}
    >
      <Text
        accessibilityRole="header"
        accessibilityLabel={title}
        numberOfLines={2}
        ellipsizeMode="tail"
        variant="title"
        style={{ flex: 1 }}
      >
        {title}
      </Text>
      <Action iconOnly icon={X} label={t('close')} onPress={dismiss} />
    </View>
  );
  return (
    <Modal
      transparent
      statusBarTranslucent
      navigationBarTranslucent
      visible
      animationType={reduceMotion ? 'none' : side ? 'fade' : 'slide'}
      onRequestClose={dismiss}
    >
      <KeyboardAvoidingView
        style={{ flex: 1, justifyContent: 'flex-end', backgroundColor: colors.scrim }}
        behavior={Platform.OS === 'ios' || keyboard ? 'padding' : undefined}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={t('close')}
          onPress={dismiss}
          style={{ position: 'absolute', top: 0, left: 0, bottom: 0, right: 0 }}
        />
        <View
          accessibilityViewIsModal
          style={[
            {
              backgroundColor: colors.surface,
              paddingBottom: keyboard ? space.tiny : insets.bottom + space.regular,
              paddingTop: space.small,
              paddingHorizontal: space.regular + Math.max(insets.left, insets.right),
              borderTopRightRadius: radius.sheet,
            },
            side
              ? {
                  height: '100%',
                  width: '86%',
                  maxWidth: 400,
                  paddingTop: insets.top + space.small,
                  borderBottomRightRadius: radius.sheet,
                }
              : {
                  alignSelf: 'center',
                  width: '100%',
                  maxWidth: size.column,
                  maxHeight: constrained ? '100%' : '90%',
                  borderTopLeftRadius: radius.sheet,
                },
          ]}
        >
          {!constrained && header}
          <ScrollView
            style={{ flexShrink: 1 }}
            keyboardShouldPersistTaps="handled"
            keyboardDismissMode="on-drag"
            contentContainerStyle={{ gap: space.small }}
          >
            {constrained && header}
            {children}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}

export function Group({ title, children }: { title?: string; children: ReactNode }) {
  const { colors } = useTheme();
  return (
    <View style={{ gap: space.small }}>
      {!!title && (
        <Text variant="caption" tone="secondary" style={{ marginLeft: space.small }}>
          {title}
        </Text>
      )}
      <View style={{ backgroundColor: colors.surface, borderRadius: radius.medium }}>
        {children}
      </View>
    </View>
  );
}
