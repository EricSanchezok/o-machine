// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { directoryLabels } from './directoryLabels';
import type { Bot } from './types';

// Only display IDs when a name is ambiguous or missing. References can outlive
// a bounded roster. They still identify individual Bots in tasks and settings.
export function botDisplayNames(
  bots: readonly Bot[],
  {
    reservedName,
    references,
  }: {
    reservedName?: string;
    references?: { ids: readonly string[]; label: string };
  } = {},
) {
  const names = new Map(bots.map((bot) => [bot.bot_id, bot.name]));
  for (const id of references?.ids ?? []) {
    if (!names.has(id)) names.set(id, '');
  }
  return directoryLabels(names, { reserved: reservedName, fallback: references?.label });
}

// A bounded roster can refresh known rows. It cannot define query membership
// or prove that a Bot missing from this particular update has been closed.
export function botDirectoryRows(items: readonly Bot[], roster: readonly Bot[]): Bot[] {
  const rows = new Map<string, Bot>();
  for (const item of items) {
    const previous = rows.get(item.bot_id);
    if (!previous || item.updated_at_ms >= previous.updated_at_ms) rows.set(item.bot_id, item);
  }
  for (const active of roster) {
    const item = rows.get(active.bot_id);
    if (item && item.status !== 'closed' && active.updated_at_ms >= item.updated_at_ms) {
      rows.set(item.bot_id, active);
    }
  }
  return [...rows.values()];
}

// Requery when the roster gains or loses a member. Stream activity alone
// must never reorder the list or send a directory request for each delta.
export function rosterMembershipChanged(previous: readonly Bot[], next: readonly Bot[]) {
  if (previous.length !== next.length) return true;
  const known = new Set(previous.map((bot) => bot.bot_id));
  return next.some((bot) => !known.has(bot.bot_id));
}
