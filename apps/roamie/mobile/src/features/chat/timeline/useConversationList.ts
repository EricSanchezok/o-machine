// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useMemo, useRef, useState } from 'react';
import type { FlatList, NativeScrollEvent, NativeSyntheticEvent, ViewToken } from 'react-native';
import { size, space } from '../../../design/tokens';

type ReadingPosition = 'latest' | 'near' | 'away';

// VirtualizedList resets indices on every data replacement. Report visibility
// immediately and let the mounted photo own its dwell time across streaming updates.
const viewabilityConfig = { viewAreaCoveragePercentThreshold: 1 };
const noVisibleRows: ReadonlySet<string> = new Set();

// In an inverted list zero is the newest message. Ignore overscroll, tiny
// drags and viewport changes that do not hide a meaningful amount of text.
// Keep the button steady until the reader is within a single line of the end.
export function readingPosition(
  previous: ReadingPosition,
  offset: number,
  height: number,
  content: number,
): ReadingPosition {
  const distance = Math.min(offset, content - height);
  if (height <= 0 || distance <= space.wide) return 'latest';
  const threshold = Math.min(size.bar * 2 + space.regular, Math.max(size.action * 2, height / 4));
  return previous === 'away' || distance >= threshold ? 'away' : 'near';
}

export function useConversationList<Item>(rows: readonly Item[], browsingHistory = false) {
  const list = useRef<FlatList<Item>>(null);
  const newestFirst = useMemo(() => rows.slice().reverse(), [rows]);
  const [position, setPosition] = useState<ReadingPosition>('latest');
  const [visibleKeys, setVisibleKeys] = useState(noVisibleRows);
  const returning = useRef(false);
  // A retry can replace the FlatList without replacing the editor or this
  // hook. Visibility, scroll position and any animated jump belong to the list.
  const attach = useCallback((node: FlatList<Item> | null) => {
    list.current = node;
    if (!node) {
      returning.current = false;
      setPosition('latest');
      setVisibleKeys(noVisibleRows);
    }
  }, []);
  const onViewableItemsChanged = useCallback(
    ({ viewableItems }: { viewableItems: ViewToken<Item>[] }) => {
      setVisibleKeys((previous) => {
        if (
          previous.size === viewableItems.length &&
          viewableItems.every(({ key }) => previous.has(key))
        )
          return previous;
        return new Set(viewableItems.map(({ key }) => key));
      });
    },
    [],
  );
  const following = position === 'latest' && !browsingHistory;
  const goToLatest = useCallback((animated = false) => {
    returning.current = animated;
    setPosition('latest');
    list.current?.scrollToOffset({ animated, offset: 0 });
  }, []);
  const pause = useCallback(() => {
    returning.current = false;
    setPosition((previous) => (previous === 'latest' ? 'near' : previous));
  }, []);
  const measure = useCallback(({ nativeEvent }: NativeSyntheticEvent<NativeScrollEvent>) => {
    const { contentOffset, layoutMeasurement, contentSize } = nativeEvent;
    if (returning.current && contentOffset.y > space.wide) return;
    returning.current = false;
    setPosition((previous) =>
      readingPosition(previous, contentOffset.y, layoutMeasurement.height, contentSize.height),
    );
  }, []);
  return useMemo(
    () => ({
      rows,
      list,
      newestFirst,
      visibleKeys,
      following,
      browsingHistory,
      showJump: position === 'away' || browsingHistory,
      pause,
      goToLatest,
      events: {
        ref: attach,
        viewabilityConfig,
        onViewableItemsChanged,
        onScrollBeginDrag: pause,
        onScroll: measure,
        scrollEventThrottle: 32,
        onScrollEndDrag: measure,
        onMomentumScrollEnd: measure,
        maintainVisibleContentPosition: following ? undefined : { minIndexForVisible: 0 },
      },
    }),
    [
      rows,
      newestFirst,
      visibleKeys,
      following,
      position,
      browsingHistory,
      pause,
      goToLatest,
      measure,
      attach,
      onViewableItemsChanged,
    ],
  );
}
