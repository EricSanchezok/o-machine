// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { type ReactNode, useCallback, useEffectEvent, useLayoutEffect, useState } from 'react';
import { BackHandler, StyleSheet } from 'react-native';
import { OverlaySurface } from '../bridge/overlay';
import {
  OverlayContext,
  type OverlayLayer,
  PageCovered,
  type PresentOverlay,
} from '../design/primitives/Overlay';

// A menu, a sheet and a viewer can nest. Keep them in the same application
// window so opening one never takes focus from the active Android session.
// Confirmations always sit above the stack, even if another sheet mounts.
export function OverlayHost({
  children,
  confirmation,
}: {
  children: ReactNode;
  confirmation?: OverlayLayer;
}) {
  const [layers, setLayers] = useState(() => new Map<string, OverlayLayer>());
  const present = useCallback<PresentOverlay>((key, layer) => {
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
  const covered = !!top;
  const dismissTop = useEffectEvent(() => top?.dismiss?.());
  useLayoutEffect(() => {
    if (!covered) return;
    const subscription = BackHandler.addEventListener('hardwareBackPress', () => {
      // A sheet with a pending confirmation can intentionally block Back.
      dismissTop();
      return true;
    });
    return () => subscription.remove();
  }, [covered]);
  return (
    <OverlayContext.Provider value={present}>
      <OverlaySurface style={{ flex: 1 }} covered={covered}>
        <PageCovered.Provider value={covered}>{children}</PageCovered.Provider>
      </OverlaySurface>
      {ordered.map(([key, layer]) => (
        <OverlaySurface
          key={key}
          style={StyleSheet.absoluteFill}
          accessibilityViewIsModal={layer === top}
          covered={layer !== top}
        >
          {layer.children}
        </OverlaySurface>
      ))}
    </OverlayContext.Provider>
  );
}
