// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Message, Session, Turn } from '../../../bridge/types';

// Foreground status carries phases only. Even a successful tool is not a finished reply.
export function replyProgress(turn: Turn) {
  if (turn.has_other_triggers) return 'sharedTurn';
  if (turn.failed) return 'failed';
  if (turn.steps.includes('running')) return 'workingOnReply';
  if (turn.steps.includes('staged')) return 'staged';
  if (turn.steps_truncated) return 'workingOnReply';
  return 'preparingReply';
}

export type TurnPlacement = {
  turn: Turn;
  anchor: string | undefined;
  canStop: boolean;
};

// Rust orders each turn's inputs by event ID. Choose the last loaded one
// without converting a 64-bit ID into a JS number. Activity shows all turns,
// including those whose inputs are outside the current reading window.
export function placeTurns({
  turns,
  messages,
  cancellable_turn_ids,
}: Pick<Session, 'turns' | 'cancellable_turn_ids'> & {
  messages: readonly Pick<Message, 'event_id'>[];
}): TurnPlacement[] {
  const visible = new Set(messages.map((message) => message.event_id));
  const cancellable = new Set(cancellable_turn_ids);
  return turns.map((turn) => {
    let anchor: string | undefined;
    for (const id of turn.trigger_event_ids) {
      if (visible.has(id)) anchor = id;
    }
    return { turn, anchor, canStop: cancellable.has(turn.turn_id) };
  });
}
