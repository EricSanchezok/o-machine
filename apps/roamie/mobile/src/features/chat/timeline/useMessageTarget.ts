// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  useCallback,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import type { View } from 'react-native';
import { request } from '../../../bridge/client';
import type { Message } from '../../../bridge/types';
import { useDialog } from '../../../design/primitives/Dialog';
import { useTheme } from '../../../design/Theme';
import { size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import type { ConversationRow } from './conversation';
import { nextScrollAttempt, type ScrollProgress } from './messageScroll';
import type { useConversationList } from './useConversationList';

export function useMessageTarget(
  generation: string,
  visible: boolean,
  { list, newestFirst, pause, goToLatest }: ReturnType<typeof useConversationList<ConversationRow>>,
) {
  const showDialog = useDialog();
  const { t } = useLanguage();
  const { reduceMotion } = useTheme();
  const [target, setTarget] = useState<{ eventId: string; generation: string }>();
  const [referenced, setReferenced] = useState<Message>();
  const [highlight, setHighlight] = useState<string>();
  const frame = useRef<View>(null);
  const destination = useRef<View>(null);
  const rowsToMeasure = useRef(0);

  const locate = useCallback(
    (eventId: string) => {
      setReferenced(undefined);
      setHighlight(undefined);
      setTarget({ eventId, generation });
    },
    [generation],
  );
  const dismiss = useCallback(() => {
    setTarget(undefined);
    setReferenced(undefined);
    setHighlight(undefined);
  }, []);
  const previousGeneration = useRef(generation);
  useLayoutEffect(() => {
    if (!visible || previousGeneration.current !== generation) dismiss();
    previousGeneration.current = generation;
  }, [visible, generation, dismiss]);
  useEffect(() => {
    if (!highlight) return;
    const timeout = setTimeout(() => setHighlight(undefined), 1200);
    return () => clearTimeout(timeout);
  }, [highlight]);

  // A retained list can report success before layout has settled. Check
  // the actual occurrence in the frame after each bounded scroll attempt.
  const isDestinationVisible = useEffectEvent(() => {
    const bounds = frame.current?.getBoundingClientRect();
    const row = destination.current?.getBoundingClientRect();
    if (!bounds || !row?.height) return false;
    const start = Math.max(bounds.top + size.action + space.regular, row.top);
    const end = Math.min(bounds.bottom, row.bottom);
    return end - start >= Math.min(row.height / 2, size.action);
  });
  // Read the latest index on each attempt. New arrivals never restart the clock.
  const findIndex = useEffectEvent((id: string) =>
    newestFirst.findIndex((row) => row.kind === 'message' && row.message.event_id === id),
  );
  const showExactMessage = useEffectEvent((id: string) => {
    const row = newestFirst.find((row) => row.kind === 'message' && row.message.event_id === id);
    if (row?.kind !== 'message') return false;
    setReferenced(row.message);
    return true;
  });
  useLayoutEffect(() => {
    if (!visible || !target || target.generation !== generation) return;
    const { eventId } = target;
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // The message may be older than the window, or evicted during measurement.
    async function readReference() {
      try {
        const message = await request(generation, 'quote', { event_id: eventId });
        if (!active) return;
        if (message) setReferenced(message);
        else showDialog(t('destinationUnavailable'));
      } catch {
        if (active) showDialog(t('destinationCheck'));
      } finally {
        if (active) setTarget(undefined);
      }
    }
    function scroll(previous?: ScrollProgress) {
      const index = findIndex(eventId);
      if (index < 0) return void readReference();
      const animated = !reduceMotion && !previous && index < 12;
      // FlatList reports an unmeasured index during scrollToIndex.
      rowsToMeasure.current = 0;
      if (index === 0) goToLatest(animated);
      else {
        pause();
        list.current?.scrollToIndex({ index, animated, viewPosition: 0.56 });
      }
      timer = setTimeout(
        () => {
          if (isDestinationVisible()) setHighlight(eventId);
          else {
            const next = nextScrollAttempt(previous, rowsToMeasure.current);
            if (next) return scroll(next);
            if (!showExactMessage(eventId)) return void readReference();
          }
          setTarget(undefined);
        },
        animated ? 420 : 180,
      );
    }
    const start = requestAnimationFrame(() => scroll());
    return () => {
      active = false;
      cancelAnimationFrame(start);
      clearTimeout(timer);
    };
  }, [target, visible, generation, list, pause, goToLatest, reduceMotion, showDialog, t]);

  return useMemo(
    () => ({
      frame,
      destination,
      referenced,
      highlight,
      eventId: target?.eventId,
      locate,
      dismiss,
      onScrollToIndexFailed({
        index,
        highestMeasuredFrameIndex,
        averageItemLength,
      }: {
        index: number;
        highestMeasuredFrameIndex: number;
        averageItemLength: number;
      }) {
        rowsToMeasure.current = index - highestMeasuredFrameIndex;
        list.current?.scrollToOffset({ offset: index * averageItemLength, animated: false });
      },
    }),
    [target, locate, dismiss, referenced, highlight, list],
  );
}
