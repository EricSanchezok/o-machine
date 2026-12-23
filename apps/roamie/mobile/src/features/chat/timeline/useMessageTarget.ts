// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useEffect, useEffectEvent, useRef, useState } from 'react';
import type { View } from 'react-native';
import { request } from '../../../bridge/client';
import type { Message } from '../../../bridge/types';
import { useDialog } from '../../../design/primitives/Dialog';
import { useTheme } from '../../../design/Theme';
import { size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import type { ConversationRow } from './conversation';
import type { useConversationList } from './useConversationList';

export function useMessageTarget(
  generation: string,
  visible: boolean,
  target: string | undefined,
  targetHandled: () => void,
  { list, newestFirst, pause, goToLatest }: ReturnType<typeof useConversationList<ConversationRow>>,
) {
  const showDialog = useDialog();
  const { t } = useLanguage();
  const { reduceMotion } = useTheme();
  const [referenced, setReferenced] = useState<Message>();
  const [highlight, setHighlight] = useState<string>();
  const index = target
    ? newestFirst.findIndex((row) => row.kind === 'message' && row.message.event_id === target)
    : -1;
  useEffect(() => {
    if (!highlight) return;
    const timeout = setTimeout(() => setHighlight(undefined), 1200);
    return () => clearTimeout(timeout);
  }, [highlight]);

  // A retained, inverted list can report success before its viewport has
  // returned from display:none or before variable-height cells are measured.
  // Verify the event, not the estimated offset. Never chase a moving index.
  const viewport = useRef<View>(null);
  const destination = useRef<View>(null);
  const isDestinationVisible = useEffectEvent(() => {
    const frame = viewport.current?.getBoundingClientRect();
    const row = destination.current?.getBoundingClientRect();
    if (!frame || !row?.height) return false;
    const start = Math.max(frame.top + size.action + space.regular, row.top);
    const end = Math.min(frame.bottom, row.bottom);
    return end - start >= Math.min(row.height / 2, size.action);
  });
  const showExactMessage = useEffectEvent((id: string) => {
    const row = newestFirst.find((row) => row.kind === 'message' && row.message.event_id === id);
    if (row?.kind === 'message') setReferenced(row.message);
  });
  useEffect(() => {
    if (!visible || !target) return;
    if (index >= 0) {
      if (index > 0) pause();
      setReferenced(undefined);
      setHighlight(undefined);
      let timer: ReturnType<typeof setTimeout>;
      const scroll = (remaining: number) => {
        const animated = !reduceMotion && remaining === 2 && index < 12;
        if (index === 0) goToLatest(animated);
        else list.current?.scrollToIndex({ index, animated, viewPosition: 0.56 });
        timer = setTimeout(
          () => {
            if (isDestinationVisible()) setHighlight(target);
            else if (remaining) return scroll(remaining - 1);
            else showExactMessage(target);
            targetHandled();
          },
          animated ? 420 : 180,
        );
      };
      const frame = requestAnimationFrame(() => scroll(2));
      return () => {
        cancelAnimationFrame(frame);
        clearTimeout(timer);
      };
    }
    // A quote, Activity and a notification all resolve in the same channel.
    // Fetch an older item directly without unbounded pagination or retargeting.
    let current = true;
    void request(generation, 'quote', { event_id: target })
      .then((message) => {
        if (!current) return;
        if (message) setReferenced(message);
        else showDialog(t('destinationUnavailable'));
      })
      .catch(() => {
        if (current) showDialog(t('destinationCheck'));
      })
      .finally(() => {
        if (current) targetHandled();
      });
    return () => {
      current = false;
    };
  }, [
    visible,
    target,
    targetHandled,
    generation,
    index,
    pause,
    goToLatest,
    showDialog,
    t,
    list,
    reduceMotion,
  ]);
  return {
    viewport,
    destination,
    referenced,
    highlight,
    dismiss: () => setReferenced(undefined),
    unmeasured({ index, averageItemLength }: { index: number; averageItemLength: number }) {
      list.current?.scrollToOffset({ offset: index * averageItemLength, animated: false });
    },
  };
}
