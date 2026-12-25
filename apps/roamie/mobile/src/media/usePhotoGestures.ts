// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useLayoutEffect } from 'react';
import { Gesture } from 'react-native-gesture-handler';
import {
  Easing,
  type SharedValue,
  useAnimatedStyle,
  useDerivedValue,
  useSharedValue,
  withTiming,
} from 'react-native-reanimated';
import { scheduleOnRN, scheduleOnUI } from 'react-native-worklets';
import { motion } from '../design/tokens';
import {
  constrainPhoto,
  doubleTapZoom,
  type Extent,
  originalFit,
  photoDragMode,
  pullToClose,
  shouldMovePhoto,
  type Transform,
  zoomPhoto,
} from './photoGeometry';

type Navigation = {
  previous?: () => void;
  next?: () => void;
  dismiss: () => void;
  toggleControls: () => void;
  setControls: (visible: boolean) => void;
};

export function usePhotoGestures(
  {
    index,
    photo,
    frame,
    ready,
    restingY,
    thumbnail,
    progress,
    reduceMotion,
  }: {
    index: number;
    photo: Extent;
    frame: Extent;
    ready: boolean;
    restingY: number;
    thumbnail?: Transform;
    progress: SharedValue<number>;
    reduceMotion: boolean;
  },
  { previous, next, dismiss, toggleControls, setControls }: Navigation,
) {
  const position = useSharedValue(originalFit);
  const start = useSharedValue(originalFit);
  const origin = useSharedValue({ x: 0, y: 0 });
  const down = useSharedValue({ x: 0, y: 0 });
  const page = useSharedValue(index);
  const vertical = useSharedValue(0);
  const mode = useSharedValue<'idle' | 'page' | 'close' | 'zoom' | 'pan'>('idle');
  const duration = reduceMotion ? 0 : motion.reveal;
  const { width, height } = frame;
  const contentWidth = photo.width;
  const contentHeight = photo.height;
  // The page origin doesn't move when the selected component changes.
  // A late decode may constrain zoom but cannot cancel an in-flight swipe.
  useLayoutEffect(() => {
    scheduleOnUI(() => {
      'worklet';
      // A swipe has already settled here. Slide one button step, but skip
      // distant or interrupted moves so a retired page never crosses the screen.
      const adjacent = Math.abs(page.value - index) === 1;
      page.value =
        adjacent && !reduceMotion
          ? withTiming(index, { duration: motion.fade, easing: Easing.out(Easing.cubic) })
          : index;
      position.value = originalFit;
      vertical.value = 0;
      mode.value = 'idle';
    });
  }, [index, page, position, vertical, mode, reduceMotion]);
  useLayoutEffect(() => {
    if (position.value.scale > 1)
      position.value = constrainPhoto(
        position.value,
        { width: contentWidth, height: contentHeight },
        { width, height },
      );
  }, [contentWidth, contentHeight, width, height, position]);

  function toggleZoom(x = 0, y = 0) {
    'worklet';
    const focus = { x, y };
    const target =
      position.value.scale > 1
        ? originalFit
        : zoomPhoto(originalFit, focus, focus, doubleTapZoom, photo, frame);
    scheduleOnRN(setControls, target.scale === 1);
    position.value = withTiming(target, { duration, easing: Easing.out(Easing.cubic) });
  }
  const tap = Gesture.Tap()
    .maxDistance(9)
    .onEnd((_event, success) => {
      if (success) scheduleOnRN(toggleControls);
    });
  const double = Gesture.Tap()
    .enabled(ready)
    .maxDistance(9)
    .numberOfTaps(2)
    .maxDelay(230)
    .onEnd((event, success) => {
      if (success) toggleZoom(event.x - width / 2, event.y - height / 2);
    });
  const pinch = Gesture.Pinch()
    .enabled(ready)
    .onStart((event) => {
      mode.value = 'zoom';
      page.value = index;
      vertical.value = 0;
      start.value = position.value;
      origin.value = { x: event.focalX - width / 2, y: event.focalY - height / 2 };
    })
    .onUpdate((event) => {
      const focus = { x: event.focalX - width / 2, y: event.focalY - height / 2 };
      position.value = zoomPhoto(
        start.value,
        origin.value,
        focus,
        start.value.scale * event.scale,
        photo,
        frame,
      );
    })
    .onFinalize(() => {
      if (mode.value === 'zoom') {
        mode.value = 'idle';
        scheduleOnRN(setControls, position.value.scale === 1);
      }
    });
  const drag = Gesture.Pan()
    .minDistance(9)
    .maxPointers(1)
    .onBegin((event) => {
      down.value = { x: event.absoluteX, y: event.absoluteY };
    })
    .onStart((event) => {
      if (mode.value === 'zoom') return;
      start.value = position.value;
      mode.value = photoDragMode(
        position.value.scale,
        event.absoluteX - down.value.x,
        event.absoluteY - down.value.y,
      );
    })
    .onUpdate((event) => {
      if (mode.value === 'pan') {
        position.value = constrainPhoto(
          {
            scale: start.value.scale,
            x: start.value.x + event.translationX,
            y: start.value.y + event.translationY,
          },
          photo,
          frame,
        );
      } else if (mode.value === 'page') {
        const available = event.translationX > 0 ? previous : next;
        page.value = index - (event.translationX / width) * (available ? 1 : 0.18);
      } else if (mode.value === 'close') {
        vertical.value = event.translationY;
      }
    })
    .onFinalize((event, success) => {
      const settle = { duration, easing: Easing.out(Easing.cubic) };
      if (mode.value === 'page') {
        const distance = (index - page.value) * width;
        const move = distance > 0 ? previous : next;
        if (success && move && shouldMovePhoto(distance, event.velocityX, width)) {
          page.value = withTiming(index - Math.sign(distance), settle, (finished) => {
            if (finished) scheduleOnRN(move);
          });
        } else page.value = withTiming(index, settle);
      }
      if (mode.value === 'close') {
        const leave = success && shouldMovePhoto(vertical.value, event.velocityY, height);
        if (leave) scheduleOnRN(dismiss);
        else vertical.value = withTiming(0, settle);
      }
      if (mode.value !== 'zoom') mode.value = 'idle';
    });

  const pull = useDerivedValue(() => pullToClose(vertical.value, height));
  const backdrop = useAnimatedStyle(() => ({
    opacity: progress.value * pull.value.backdrop,
  }));
  const chrome = useAnimatedStyle(() => ({
    opacity: progress.value * pull.value.controls,
  }));
  const pages = useAnimatedStyle(() => ({ transform: [{ translateX: -page.value * width }] }));
  const image = useAnimatedStyle(() => {
    const current = position.value;
    const expanded = thumbnail ? progress.value : 1;
    const tile = thumbnail ?? originalFit;
    // Hold the same visual center while letterboxed. Hand the entire
    // vertical axis to pan when the content fills the viewport.
    const lift = Math.min(0, Math.max(restingY, (contentHeight * current.scale - height) / 2));
    const y = current.y + lift + (reduceMotion ? 0 : pull.value.y);
    const scale = current.scale * (reduceMotion ? 1 : pull.value.scale);
    return {
      opacity: thumbnail ? 1 : progress.value,
      transform: [
        { translateX: current.x * expanded + tile.x * (1 - expanded) },
        { translateY: y * expanded + tile.y * (1 - expanded) },
        { scale: scale * expanded + tile.scale * (1 - expanded) },
      ],
    };
  });
  return {
    gesture: Gesture.Race(Gesture.Simultaneous(pinch, drag), Gesture.Exclusive(double, tap)),
    zoom: () => toggleZoom(),
    chrome,
    pages,
    image,
    backdrop,
  };
}
