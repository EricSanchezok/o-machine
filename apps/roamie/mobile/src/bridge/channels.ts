// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { directoryLabels } from './directoryLabels';
import type { Channel } from './types';

const channelNames = new Map([
  ['tg', 'Telegram'],
  ['telegram', 'Telegram'],
  ['roamie', 'Roamie'],
  ['homie', 'Homie'],
  ['cli', 'CLI'],
  ['wechat', 'WeChat'],
  ['discord', 'Discord'],
  ['slack', 'Slack'],
]);

// IDs route history reads and are searchable. The prefix is only a display
// hint, never evidence of identity, trust or ownership.
export function channelRows(channels: readonly Channel[], fallback: string, search: string) {
  const names = new Map<string, string>();
  for (const { source_id: id } of channels) {
    const [prefix, alias] = id.split(':', 2);
    const title = channelNames.get(prefix.toLowerCase());
    names.set(
      id,
      title ?? (alias && alias.length <= 24 && !/^[0-9a-f-]{8,}$/i.test(alias) ? alias : fallback),
    );
  }
  const labels = directoryLabels(names, { fallback });
  const query = search.trim().toLowerCase();
  return channels
    .map((channel) => ({ ...channel, title: labels.get(channel.source_id) ?? fallback }))
    .filter(
      (row) =>
        row.title.toLowerCase().includes(query) || row.source_id.toLowerCase().includes(query),
    );
}
