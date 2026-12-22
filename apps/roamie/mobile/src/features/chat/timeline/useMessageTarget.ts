// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useEffect, useState } from 'react';
import { request } from '../../../bridge/client';
import type { Message } from '../../../bridge/types';
import { useDialog } from '../../../design/primitives/Dialog';
import { useTheme } from '../../../design/Theme';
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

  useEffect(() => {
    if (!visible || !target) return;
    if (index >= 0) {
      if (index > 0) pause();
      setReferenced(undefined);
      setHighlight(undefined);
      const frame = requestAnimationFrame(() => {
        if (index === 0) goToLatest(!reduceMotion);
        else list.current?.scrollToIndex({ index, animated: !reduceMotion, viewPosition: 0.56 });
        setHighlight(target);
        targetHandled();
      });
      return () => cancelAnimationFrame(frame);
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
    referenced,
    highlight,
    dismiss: () => setReferenced(undefined),
    unmeasured(index: number) {
      const row = newestFirst[index];
      if (row?.kind === 'message') setReferenced(row.message);
    },
  };
}
