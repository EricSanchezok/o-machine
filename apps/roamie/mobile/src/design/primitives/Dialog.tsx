// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { createContext, useCallback, useContext, useRef, useState } from 'react';
import { Keyboard, ScrollView, View } from 'react-native';
import Animated, { FadeIn } from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useLanguage } from '../../i18n/Language';
import { useTheme } from '../Theme';
import { motion, radius, space } from '../tokens';
import { Action } from './Action';
import { Text } from './Text';

type Choice = { text: string; style?: 'cancel' | 'destructive'; onPress?: () => void };
type Dialog = { title: string; body?: string; choices?: Choice[] };
// Withdrawal belongs to this request only. It never runs a choice or closes
// an unrelated confirmation that happened to arrive next.
type Present = (title: string, body?: string, choices?: Choice[]) => () => void;
export const DialogContext = createContext<Present | undefined>(undefined);

export function useDialog() {
  const show = useContext(DialogContext);
  if (!show) throw new Error('Missing dialog host');
  return show;
}

// Confirmations use the app language, theme and touch targets even when system
// appearance differs. The host remounts when the pairing changes.
export function useDialogHost() {
  const { t } = useLanguage();
  const insets = useSafeAreaInsets();
  const { colors, reduceMotion } = useTheme();
  const [queue, setQueue] = useState<Dialog[]>([]);
  const [current] = queue;
  const settled = useRef(new WeakSet<Dialog>());
  const finish = useCallback((request: Dialog, choice?: Choice) => {
    // Withdrawal and a queued press can arrive in the same React batch.
    if (settled.current.has(request)) return;
    settled.current.add(request);
    setQueue((previous) => previous.filter((entry) => entry !== request));
    choice?.onPress?.();
  }, []);
  const showDialog = useCallback<Present>(
    (title, body, choices) => {
      Keyboard.dismiss();
      const request = { title, body, choices };
      setQueue((previous) => {
        if (
          !choices &&
          previous.some(
            (dialog) => !dialog.choices && dialog.title === title && dialog.body === body,
          )
        )
          return previous;
        return [...previous, request];
      });
      return () => finish(request);
    },
    [finish],
  );
  if (!current) return { showDialog, confirmation: undefined };
  const confirmation = {
    dismiss: () =>
      finish(
        current,
        current.choices?.find((item) => item.style === 'cancel'),
      ),
    children: (
      <Animated.View
        entering={reduceMotion ? undefined : FadeIn.duration(motion.fade)}
        style={{
          flex: 1,
          paddingHorizontal: Math.max(space.wide, insets.left, insets.right),
          paddingVertical: Math.max(space.wide, insets.top, insets.bottom),
          alignItems: 'center',
          justifyContent: 'center',
          backgroundColor: colors.scrim,
        }}
      >
        <View
          accessibilityViewIsModal
          style={{
            backgroundColor: colors.surface,
            width: '100%',
            maxWidth: 420,
            maxHeight: '85%',
            borderRadius: radius.sheet,
            padding: space.large,
            gap: space.regular,
          }}
        >
          <ScrollView contentContainerStyle={{ gap: space.medium }} style={{ flexGrow: 0 }}>
            <Text accessibilityRole="alert" variant="title">
              {current.title}
            </Text>
            {!!current.body && <Text tone="secondary">{current.body}</Text>}
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: space.small }}>
              {(current.choices ?? [{ text: t('done') }]).map((choice) => (
                <Action
                  key={choice.text}
                  label={choice.text}
                  style={{ flexGrow: 1, maxWidth: '100%' }}
                  tone={
                    choice.style === 'cancel'
                      ? 'surface'
                      : choice.style === 'destructive'
                        ? 'danger'
                        : 'primary'
                  }
                  onPress={() => finish(current, choice)}
                />
              ))}
            </View>
          </ScrollView>
        </View>
      </Animated.View>
    ),
  };
  return { showDialog, confirmation };
}
