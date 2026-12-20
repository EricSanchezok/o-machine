// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useMemo, useRef, useState } from 'react';
import type { FlatList, NativeScrollEvent, NativeSyntheticEvent, View } from 'react-native';
import { size } from '../../design/tokens';

export type AnchorDetails = (row: View) => () => void;

// Keep domain snapshots chronological. In the inverted native viewport offset
// zero is the latest message, even before variable-height rows are measured.
export function useConversationList<Item>(rows: readonly Item[], browsingHistory = false) {
  const list = useRef<FlatList<Item>>(null);
  const newestFirst = useMemo(() => rows.slice().reverse(), [rows]);
  const [following, setFollowing] = useState(true);
  const followEnd = following && !browsingHistory;
  const goToLatest = useCallback(() => {
    setFollowing(true);
    list.current?.scrollToOffset({ animated: false, offset: 0 });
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
      // Leave the lower half available to read newly opened content.
      const target =
        after.height > before.height
          ? Math.max(frame.top, Math.min(before.top, frame.top + frame.height / 2))
          : before.top;
      const shift = target - after.top;
      list.current?.scrollToOffset({
        animated: false,
        offset: Math.max(0, viewport.scrollTop + shift),
      });
    };
  }, []);
  const finishScroll = useCallback(({ nativeEvent }: NativeSyntheticEvent<NativeScrollEvent>) => {
    setFollowing(nativeEvent.contentOffset.y < size.bar);
  }, []);
  return {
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
  };
}
