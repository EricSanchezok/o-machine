// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  createContext,
  type PropsWithChildren,
  useCallback,
  useContext,
  useRef,
  useState,
} from 'react';
import { Keyboard, Modal, ScrollView, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useLanguage } from '../../i18n/Language';
import { useTheme } from '../Theme';
import { radius, space } from '../tokens';
import { Action } from './Action';
import { Text } from './Text';

type Choice = { text: string; style?: 'cancel' | 'destructive'; onPress?: () => void };
type Dialog = { title: string; body?: string; choices?: Choice[] };
type Present = (title: string, body?: string, choices?: Choice[]) => void;
const DialogContext = createContext<Present | undefined>(undefined);

export function useDialog() {
  const show = useContext(DialogContext);
  if (!show) throw new Error('Missing dialog host');
  return show;
}

// Confirmations use the app language, theme and touch targets even when system
// appearance differs. The host remounts when the pairing changes.
export function DialogProvider({ children }: PropsWithChildren) {
  const { t } = useLanguage();
  const insets = useSafeAreaInsets();
  const { colors, reduceMotion } = useTheme();
  const [queue, setQueue] = useState<Dialog[]>([]);
  const [current] = queue;
  const handled = useRef<Dialog | undefined>(undefined);
  const present = useCallback<Present>((title, body, choices) => {
    Keyboard.dismiss();
    setQueue((previous) => {
      if (
        !choices &&
        previous.some((dialog) => !dialog.choices && dialog.title === title && dialog.body === body)
      )
        return previous;
      return [...previous, { title, body, choices }];
    });
  }, []);
  function select(choice?: Choice) {
    if (!current || current === handled.current) return;
    handled.current = current;
    setQueue((previous) => previous.slice(1));
    choice?.onPress?.();
  }
  return (
    <DialogContext.Provider value={present}>
      {children}
      {current && (
        <Modal
          transparent
          statusBarTranslucent
          navigationBarTranslucent
          animationType={reduceMotion ? 'none' : 'fade'}
          onRequestClose={() => select(current.choices?.find((item) => item.style === 'cancel'))}
        >
          <View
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
                      onPress={() => select(choice)}
                    />
                  ))}
                </View>
              </ScrollView>
            </View>
          </View>
        </Modal>
      )}
    </DialogContext.Provider>
  );
}
