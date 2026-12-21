// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  createContext,
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useState,
} from 'react';
import { BackHandler, StyleSheet, View } from 'react-native';

type Layer = { children: ReactNode; dismiss?: () => void };
type Present = (key: string, layer?: Layer) => void;
const Presentation = createContext<Present | undefined>(undefined);

// A menu, a sheet and a viewer can nest. Keep them in the same application
// window so opening one never takes focus from the active Android session.
// Confirmations always sit above the stack, even if another sheet mounts.
export function OverlayHost({
  children,
  confirmation,
}: {
  children: ReactNode;
  confirmation?: Layer;
}) {
  const [layers, setLayers] = useState(() => new Map<string, Layer>());
  const present = useCallback<Present>((key, layer) => {
    setLayers((previous) => {
      const next = new Map(previous);
      if (layer) next.set(key, layer);
      else next.delete(key);
      return next;
    });
  }, []);
  const ordered = Array.from(layers);
  if (confirmation) ordered.push(['confirmation', confirmation]);
  const top = ordered.at(-1)?.[1];
  useEffect(() => {
    if (!top) return;
    const subscription = BackHandler.addEventListener('hardwareBackPress', () => {
      // A sheet with a pending confirmation can intentionally block Back.
      top.dismiss?.();
      return true;
    });
    return () => subscription.remove();
  }, [top]);
  return (
    <Presentation.Provider value={present}>
      <View
        style={{ flex: 1 }}
        collapsable={false}
        aria-hidden={!!top}
        pointerEvents={top ? 'none' : 'auto'}
      >
        {children}
      </View>
      {ordered.map(([key, layer]) => (
        <View
          key={key}
          style={StyleSheet.absoluteFill}
          accessibilityViewIsModal={layer === top}
          aria-hidden={layer !== top}
          pointerEvents={layer === top ? 'auto' : 'none'}
        >
          {layer.children}
        </View>
      ))}
    </Presentation.Provider>
  );
}

export function Overlay({ children, dismiss }: Layer) {
  const present = useContext(Presentation);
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
