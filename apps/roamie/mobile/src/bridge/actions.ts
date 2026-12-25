// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type {
  AnswerRequest,
  AnswerView,
  TodoReview,
  TodoTarget,
} from '@o-machine/interactive-answers';
import type {
  AttachmentPage,
  AttachmentQuery,
  Bot,
  BotCursor,
  BotDirectoryPage,
  Channel,
  Message,
  ModelSettings,
  ModelSlot,
  Service,
  SpeechDirectory,
  SpeechProfile,
} from './types';

// Keep the request and its result adjacent. Every entry has a closed Rust variant.
export type ScreenActions = {
  interactive_answer: [{ request: AnswerRequest }, AnswerView];
  review_todo: [{ target: TodoTarget }, TodoReview];
  confirm_todo: [{ review: TodoReview }, null];
  attachments: [{ query: AttachmentQuery }, AttachmentPage];
  earlier_messages: [{ before: string | null }, number];
  quote: [{ event_id: string }, Message | null];
  discard_message: [{ message: string }, null];
  retry_upload: [{ message: string; attachment: string }, boolean];
  cancel_turn: [{ turn_id: string }, null];
  bots: [{ closed: boolean; cursor: BotCursor | null; search: string | null }, BotDirectoryPage];
  create_bot: [{ name: string; role: string }, Bot];
  channels: [undefined, Channel[]];
  channel_history: [
    { source_id: string; before: string | null },
    { messages: Message[]; next_before: string | null },
  ];
  extensions: [undefined, Service[]];
  model_settings: [undefined, ModelSettings];
  change_model: [
    { slot: ModelSlot; expected: string | null; target: string | null },
    { settings: ModelSettings; confirmed: boolean },
  ];
  speech_directory: [{ preferred: string | null }, SpeechDirectory];
  change_shared_voice: [
    { namespace: string; revision: string; voice: string; synthesis_speed: number | null },
    SpeechProfile,
  ];
  context: [undefined, { usage_percent: number | null; has_compacted_history: boolean }];
};

export type Request = <K extends keyof ScreenActions>(
  generation: string,
  action: K,
  ...args: ScreenActions[K][0] extends undefined ? [] : [ScreenActions[K][0]]
) => Promise<ScreenActions[K][1]>;
