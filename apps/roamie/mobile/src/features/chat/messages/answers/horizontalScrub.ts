// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Gesture } from 'react-native-gesture-handler';

// Let the conversation keep vertical drags. A tap and a horizontal scrub
// select the same position without also activating the surrounding message.
export function horizontalScrub(move: (x: number) => void, enabled = true) {
  const drag = Gesture.Pan()
    .enabled(enabled)
    .activeOffsetX([-5, 5])
    .failOffsetY([-8, 8])
    .runOnJS(true)
    .onUpdate(({ x }) => move(x));
  const tap = Gesture.Tap()
    .enabled(enabled)
    .runOnJS(true)
    .onEnd(({ x }, ok) => {
      if (ok) move(x);
    });
  return Gesture.Race(drag, tap);
}
