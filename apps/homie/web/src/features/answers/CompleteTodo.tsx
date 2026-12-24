// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { TodoReview, TodoTarget } from '@o-machine/interactive-answers';
import { useState } from 'react';
import { toast } from 'sonner';
import { homieBridge } from '@/bridge/client';
import { Button, ConfirmDialog } from '@/design/primitives';
import { label } from './labels';

export function CompleteTodo({ session, target }: { session: string; target: TodoTarget }) {
  const [review, setReview] = useState<TodoReview>();
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState(false);

  async function reviewTask() {
    if (busy || done) return;
    setBusy(true);
    try {
      const { bot, item, revision } = target;
      setReview(await homieBridge.reviewTodo(session, { bot, item, revision }));
    } catch {
      toast.error(label('answerTaskUnavailable'));
    } finally {
      setBusy(false);
    }
  }

  async function confirmTask() {
    if (!review || busy) return;
    setBusy(true);
    try {
      await homieBridge.confirmTodo(session, review);
      setDone(true);
    } catch {
      toast.error(label('answerTaskUnavailable'));
    } finally {
      setBusy(false);
      setReview(undefined);
    }
  }

  return (
    <>
      <Button disabled={busy || done} onClick={reviewTask}>
        {label(done ? 'answerTaskDone' : 'answerReviewTask')}
      </Button>
      <ConfirmDialog
        open={!!review}
        busy={busy}
        busyLabel={label('saving')}
        title={label('answerConfirmTask')}
        tone="primary"
        description={review?.goal ?? undefined}
        onOpenChange={(open) => {
          if (!open) setReview(undefined);
        }}
        cancelLabel={label('cancel')}
        confirmLabel={label('answerCompleteTask')}
        onConfirm={confirmTask}
      >
        <p className="select-text break-words text-sm text-primary">{review?.title}</p>
      </ConfirmDialog>
    </>
  );
}
