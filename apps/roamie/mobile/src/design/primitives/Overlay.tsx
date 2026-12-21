// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { createContext, type ReactNode, useContext, useId, useLayoutEffect } from 'react';
import { Pressable, StyleSheet } from 'react-native';

export type OverlayLayer = { children: ReactNode; dismiss?: () => void };
export type PresentOverlay = (key: string, layer?: OverlayLayer) => void;
export const OverlayContext = createContext<PresentOverlay | undefined>(undefined);

// Outside taps dismiss the overlay. Only visible controls receive Tab.
export function OverlayBackdrop({ dismiss }: { dismiss?: () => void }) {
  return (
    <Pressable
      accessible={false}
      focusable={false}
      disabled={!dismiss}
      onPress={dismiss}
      style={StyleSheet.absoluteFill}
    />
  );
}

export function Overlay({ children, dismiss }: OverlayLayer) {
  const present = useContext(OverlayContext);
  const key = useId();
  if (!present) throw new Error('Overlay requires an OverlayHost');
  // Updating an existing entry preserves its order. Only unmount removes
  // the entry, so a refreshed parent cannot cover its own child sheet.
  useLayoutEffect(() => {
    present(key, { children, dismiss });
  }, [key, present, children, dismiss]);
  useLayoutEffect(() => () => present(key), [key, present]);
  return null;
}
