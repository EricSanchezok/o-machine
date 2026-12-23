// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Message, Session, Upload } from '../../../bridge/types';
import { outboxRows, type PendingRow } from './outbox';
import { placeTurns } from './turns';

type ReplyState = 'working' | 'failed';
export type ConversationRow =
  | { key: string; kind: 'pending'; pending: PendingRow }
  | {
      key: string;
      kind: 'message';
      message: Message;
      showDate: boolean;
      quoteId: string | null;
      replyFailed: boolean;
    };

const groupInterval = 5 * 60 * 1000;

function startsGroup(previous: Message | undefined, current: Message) {
  if (!previous) return true;
  const interval = current.created_at_ms - previous.created_at_ms;
  return (
    interval < 0 ||
    interval >= groupInterval ||
    new Date(previous.created_at_ms).getDate() !== new Date(current.created_at_ms).getDate()
  );
}

// Render each delivery once, including the snapshot where the outbox and
// authoritative history overlap. The local ID survives the receipt so the
// same cell can become a delivered message without a second entrance.
export function conversationTimeline(
  session: Pick<Session, 'messages' | 'pending' | 'turns' | 'cancellable_turn_ids'>,
  uploads: readonly Upload[],
) {
  const replies = new Map<string, ReplyState>();
  for (const { turn, anchor } of placeTurns(session)) {
    if (anchor && replies.get(anchor) !== 'working') {
      replies.set(anchor, turn.failed ? 'failed' : 'working');
    }
  }
  const delivered = new Set<string>();
  const rows: ConversationRow[] = session.messages.map((message, index) => {
    const local = message.role === 'user' ? message.local_message_id : null;
    const firstReceipt = local && !delivered.has(local);
    if (local) delivered.add(local);
    const previous = session.messages[index - 1];
    const showDate = startsGroup(previous, message);
    // Some replies carry the same context as the question. Keep the
    // original event untouched while displaying that preview only once.
    const repeat =
      !showDate && message.role === 'assistant' && previous?.reply_to === message.reply_to;
    return {
      kind: 'message',
      key: firstReceipt ? `local/${local}` : `event/${message.event_id}`,
      message,
      showDate,
      quoteId: repeat ? null : message.reply_to,
      replyFailed: replies.get(message.event_id) === 'failed',
    };
  });
  for (const pending of outboxRows(session.pending, uploads).rows) {
    if (!delivered.has(pending.id))
      rows.push({ key: `local/${pending.id}`, kind: 'pending', pending });
  }
  // Keep the live signal outside delivery identity, receipt ordering and arrival animations.
  return { rows, preparingReply: Array.from(replies.values()).includes('working') };
}

// Only animate the live tail. Paging back, reconnecting, receiving an ACK,
// and reopening a window must not make a history of old messages fly in.
export function arrivingRows(
  previous: readonly { key: string }[] | undefined,
  rows: readonly { key: string }[],
) {
  const arrivals = new Set<string>();
  if (!previous || previous === rows) return arrivals;
  const last = previous.at(-1);
  const lastIndex = last ? rows.findIndex((row) => row.key === last.key) : -1;
  if (last && lastIndex < 0) return arrivals;
  // Two sends can be acknowledged out of order. Neither a previously seen
  // receipt nor a displaced pending cell should look like a new message.
  const known = new Set(previous.map((row) => row.key));
  for (const row of rows.slice(Math.max(lastIndex + 1, rows.length - 3))) {
    if (!known.has(row.key)) arrivals.add(row.key);
  }
  return arrivals;
}
