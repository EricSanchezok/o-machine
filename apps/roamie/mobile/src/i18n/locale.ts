// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { messages } from './messages';

export type Language = 'en' | 'zh-Hans';
export type LanguagePreference = Language | 'system';
export type MessageKey = keyof typeof messages;

export function selectLanguage(
  preference: LanguagePreference,
  languages: readonly string[],
): Language {
  if (preference !== 'system') return preference;
  for (const tag of languages) {
    const language = tag.toLowerCase().replaceAll('_', '-');
    if (/^en(-|$)/.test(language)) return 'en';
    if (/^zh($|-hans(-|$)|-(cn|sg)(-|$))/.test(language)) return 'zh-Hans';
  }
  return 'en';
}

type ParamNames<Text extends string> = Text extends `${string}{${infer Key}}${infer Rest}`
  ? Key | ParamNames<Rest>
  : never;
type Args<K extends MessageKey> =
  ParamNames<(typeof messages)[K][0]> extends never
    ? []
    : [Record<ParamNames<(typeof messages)[K][0]>, string | number>];

export function translator(language: Language) {
  return function translate<K extends MessageKey>(key: K, ...args: Args<K>): string {
    const template = messages[key][language === 'en' ? 0 : 1];
    const values: Record<string, string | number> = args[0] ?? {};
    return template.replace(/\{(\w+)\}/g, (_, name: string) => String(values[name]));
  };
}

// Show a readable label without passing MIME parameters through to the UI.
// Opening a file still uses its original media type at the native boundary.
export function fileTypeLabel(mime: string) {
  const type = mime.split(';', 1)[0].trim().toLowerCase();
  if (type === 'application/pdf') return 'filePdf';
  switch (type.split('/', 1)[0]) {
    case 'image':
      return 'fileImage';
    case 'text':
      return 'fileText';
    case 'video':
      return 'fileVideo';
    case 'audio':
      return 'fileAudio';
    default:
      return 'fileOther';
  }
}

export function formatBytes(bytes: number, language: Language): string {
  // Use decimal file sizes, in the same units as the system picker.
  const order = Math.min(3, Math.floor(Math.log10(Math.max(1, bytes)) / 3));
  const value = new Intl.NumberFormat(language, { maximumFractionDigits: 1 }).format(
    bytes / 1000 ** order,
  );
  return [value, ['B', 'KB', 'MB', 'GB'][order]].join(' ');
}

export function formatMoment(epochMs: number, language: Language): string {
  return new Intl.DateTimeFormat(language, {
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  }).format(epochMs);
}

// Compare calendar dates in the phone's time zone. Subtracting 24 hours
// instead would skip or duplicate a date at daylight-saving transitions.
export function conversationClock(language: Language) {
  const t = translator(language);
  const clock = new Intl.DateTimeFormat(language, { hour: 'numeric', minute: '2-digit' });
  const date = new Intl.DateTimeFormat(language, {
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  });
  const full = new Intl.DateTimeFormat(language, {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  });
  return {
    time: (epochMs: number) => clock.format(epochMs),
    group(epochMs: number, now = Date.now()) {
      const message = new Date(epochMs);
      const today = new Date(now);
      const yesterday = new Date(now);
      yesterday.setDate(today.getDate() - 1);
      if (message.toDateString() === today.toDateString())
        return t('todayAt', { time: clock.format(epochMs) });
      if (message.toDateString() === yesterday.toDateString())
        return t('yesterdayAt', { time: clock.format(epochMs) });
      return (message.getFullYear() === today.getFullYear() ? date : full).format(epochMs);
    },
  };
}
