// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useMemo, useRef, useState } from 'react';
import type { FlatList, NativeScrollEvent, NativeSyntheticEvent, View } from 'react-native';
import { size } from '../../../design/tokens';

export type AnchorDetails = (row: View) => () => void;

type VerticalBounds = { top: number; height: number };

// Preserve the heading's position if the expanded content fits below it.
// Taller disclosures start at the top so the first step stays reachable.
export function detailsScrollOffset(
  before: VerticalBounds,
  after: VerticalBounds,
  frame: VerticalBounds,
  currentOffset: number,
) {
  let target = before.top;
  if (after.height > before.height) {
    const availableTop = frame.top + frame.height - after.height;
    target = Math.max(frame.top, Math.min(before.top, availableTop));
  }
  // The native list is inverted. Increasing the offset moves the row down.
  return Math.max(0, currentOffset + target - after.top);
}

// Keep domain snapshots chronological. In the inverted native viewport offset
// zero is the latest message, even before variable-height rows are measured.
export function useConversationList<Item>(rows: readonly Item[], browsingHistory = false) {
  const list = useRef<FlatList<Item>>(null);
  const newestFirst = useMemo(() => rows.slice().reverse(), [rows]);
  const [following, setFollowing] = useState(true);
  const followEnd = following && !browsingHistory;
  const goToLatest = useCallback((animated = false) => {
    setFollowing(true);
    list.current?.scrollToOffset({ animated, offset: 0 });
  }, []);
  const pause = useCallback(() => setFollowing(false), []);
  // An inverted list grows upward. Capture the heading before toggling
  // and restore it once the native view can scroll across its new height.
  const anchorDetails = useCallback<AnchorDetails>((row) => {
    setFollowing(false);
    const before = row.getBoundingClientRect();
    return () => {
      const viewport = list.current?.getNativeScrollRef();
      if (!viewport || !('scrollTop' in viewport) || !row.isConnected) return;
      const after = row.getBoundingClientRect();
      const frame = viewport.getBoundingClientRect();
      list.current?.scrollToOffset({
        animated: false,
        offset: detailsScrollOffset(before, after, frame, viewport.scrollTop),
      });
    };
  }, []);
  const finishScroll = useCallback(({ nativeEvent }: NativeSyntheticEvent<NativeScrollEvent>) => {
    setFollowing(nativeEvent.contentOffset.y < size.bar);
  }, []);
  return useMemo(
    () => ({
      rows,
      list,
      newestFirst,
      following: followEnd,
      pause,
      anchorDetails,
      goToLatest,
      events: {
        onScrollBeginDrag: pause,
        onScrollEndDrag: finishScroll,
        onMomentumScrollEnd: finishScroll,
        maintainVisibleContentPosition: followEnd ? undefined : { minIndexForVisible: 0 },
      },
    }),
    [rows, newestFirst, followEnd, pause, anchorDetails, goToLatest, finishScroll],
  );
}
