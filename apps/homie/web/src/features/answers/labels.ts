// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { answerMessages } from '@o-machine/interactive-answers';

const labels = {
  ...answerMessages,
  loading: ['Loading…', '正在加载…'],
  retry: ['Try again', '重试'],
  close: ['Close', '关闭'],
  cancel: ['Cancel', '取消'],
  saving: ['Saving…', '正在保存…'],
} as const;

// Match Roamie's system-language fallback. Never translate author content.
function languageIndex() {
  for (const tag of navigator.languages?.length ? navigator.languages : [navigator.language]) {
    const language = tag.toLowerCase().replaceAll('_', '-');
    if (/^en(-|$)/.test(language)) return 0;
    if (/^zh($|-hans(-|$)|-(cn|sg)(-|$))/.test(language)) return 1;
  }
  return 0;
}

export function label(key: keyof typeof labels) {
  return labels[key][languageIndex()];
}

export function showCount(count: number) {
  return label('answerExpand').replace('{count}', String(count));
}

export function rowCount(shown: number, total: number) {
  return label('answerRowCount')
    .replace('{shown}', String(shown))
    .replace('{total}', String(total));
}
