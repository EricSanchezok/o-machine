// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  FlatList,
  LayoutChangeEvent,
  NativeScrollEvent,
  NativeSyntheticEvent,
} from 'react-native';
import { size } from '../../design/tokens';

// Layout, incoming messages and the keyboard also generate scroll events.
// Only a reader gesture, a targeted jump or an explicit send changes intent.
export function useConversationList<Item>(browsingHistory = false) {
  const list = useRef<FlatList<Item>>(null);
  const [following, setFollowing] = useState(true);
  const followEnd = following && !browsingHistory;
  const dimensions = useRef({ content: 0, viewport: 0 });
  const frame = useRef<number | undefined>(undefined);
  const cancelScroll = useCallback(() => {
    if (frame.current !== undefined) cancelAnimationFrame(frame.current);
    frame.current = undefined;
  }, []);
  // Use the measured extent, including the pending-message footer and padding.
  // The list can have no committed items yet. Coalesce simultaneous resizes.
  const alignEnd = useCallback(() => {
    if (frame.current !== undefined) return;
    frame.current = requestAnimationFrame(() => {
      frame.current = undefined;
      const { content, viewport } = dimensions.current;
      if (viewport > 0)
        list.current?.scrollToOffset({
          animated: false,
          offset: Math.max(0, content - viewport),
        });
    });
  }, []);
  useEffect(() => {
    if (followEnd) alignEnd();
    return cancelScroll;
  }, [followEnd, alignEnd, cancelScroll]);
  const goToLatest = useCallback(() => {
    setFollowing(true);
    alignEnd();
  }, [alignEnd]);
  const pause = useCallback(() => {
    cancelScroll();
    setFollowing(false);
  }, [cancelScroll]);
  const finishScroll = useCallback(({ nativeEvent }: NativeSyntheticEvent<NativeScrollEvent>) => {
    const { contentSize, layoutMeasurement, contentOffset } = nativeEvent;
    setFollowing(contentSize.height - layoutMeasurement.height - contentOffset.y < size.bar);
  }, []);
  return {
    list,
    following: followEnd,
    setFollowing,
    pause,
    goToLatest,
    events: {
      onContentSizeChange: (_width: number, height: number) => {
        dimensions.current.content = height;
        if (followEnd) alignEnd();
      },
      onLayout: ({ nativeEvent }: LayoutChangeEvent) => {
        dimensions.current.viewport = nativeEvent.layout.height;
        if (followEnd) alignEnd();
      },
      onScrollBeginDrag: pause,
      onScrollEndDrag: finishScroll,
      onMomentumScrollEnd: finishScroll,
      maintainVisibleContentPosition: followEnd ? undefined : { minIndexForVisible: 0 },
    },
  };
}
