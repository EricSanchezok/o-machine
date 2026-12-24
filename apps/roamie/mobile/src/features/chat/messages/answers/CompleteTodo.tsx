// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { TodoTarget } from '@o-machine/interactive-answers';
import { useEffect, useRef, useState } from 'react';
import { request } from '../../../../bridge/client';
import { Action } from '../../../../design/primitives/Action';
import { useDialog } from '../../../../design/primitives/Dialog';
import { useLanguage } from '../../../../i18n/Language';

// The document supplies only a target. The app supplies both the button label
// and the confirmation dialog and resolves the actual title from the service.
export function CompleteTodo({ generation, target }: { generation: string; target: TodoTarget }) {
  const { t } = useLanguage();
  const dialog = useDialog();
  const [status, setStatus] = useState<'idle' | 'busy' | 'done'>('idle');
  const current = useRef(false);
  const withdraw = useRef<() => void>(undefined);
  useEffect(() => {
    current.current = true;
    return () => {
      current.current = false;
      withdraw.current?.();
    };
  }, []);
  function failed() {
    if (!current.current) return;
    setStatus('idle');
    dialog(t('answerTaskUnavailable'));
  }
  async function reviewTask() {
    if (status !== 'idle') return;
    setStatus('busy');
    try {
      const { bot, item, revision } = target;
      const review = await request(generation, 'review_todo', { target: { bot, item, revision } });
      if (!current.current) return;
      withdraw.current = dialog(
        t('answerConfirmTask'),
        [review.goal, review.title].filter(Boolean).join('\n'),
        [
          { text: t('cancel'), style: 'cancel', onPress: () => setStatus('idle') },
          {
            text: t('answerCompleteTask'),
            onPress: () => {
              if (!current.current) return;
              void request(generation, 'confirm_todo', { review }).then(() => {
                if (current.current) setStatus('done');
              }, failed);
            },
          },
        ],
      );
    } catch {
      failed();
    }
  }
  return (
    <Action
      label={t(status === 'done' ? 'answerTaskDone' : 'answerReviewTask')}
      tone="surface"
      busy={status === 'busy'}
      disabled={status !== 'idle'}
      onPress={reviewTask}
    />
  );
}
