// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useSyncExternalStore } from 'react';
import { Keyboard, useWindowDimensions } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { size } from '../tokens';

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
