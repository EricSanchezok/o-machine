// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { MessageKey } from '../../../i18n/locale';

// Only exact, known names get a local description. A custom namespace must
// keep its identity, even when its final verb matches an installed extension.
const descriptions = {
  // Match the built-in capability names in crates/proto/src/capability.rs.
  spawn: 'stepCreateBot',
  patch_bot: 'stepUpdateBot',
  stop: 'stepStopBot',
  close: 'stepCloseBot',
  send: 'stepSendReply',
  talk: 'stepMessage',
  query_bots: 'stepFindBots',
  read_blob: 'stepReadFile',
  read_skill: 'stepReadSkill',
  ext_todo_todo__set: 'stepSetTasks',
  ext_todo_todo__update: 'stepUpdateTasks',
  ext_memory_memory__recall: 'stepRecall',
  ext_memory_memory__drill_down: 'stepRecallSource',
  ext_memory_memory__remember: 'stepRemember',
  ext_memory_memory__forget: 'stepForget',
  ext_location_location__locate: 'stepLocate',
  ext_workspace_ws__exec: 'stepCommand',
  ext_workspace_ws__proc: 'stepProcess',
  ext_workspace_ws__pull_blob: 'stepSaveToWorkspace',
  ext_workspace_ws__push_blob: 'stepUploadFromWorkspace',
  ext_scheduler_wake__set: 'stepSetWake',
  ext_scheduler_wake__list: 'stepListWakes',
  ext_scheduler_wake__cancel: 'stepCancelWake',
} as const satisfies Record<string, MessageKey>;

export function stepDescription(name: string | null) {
  if (!name || !Object.hasOwn(descriptions, name)) return undefined;
  return descriptions[name as keyof typeof descriptions];
}
