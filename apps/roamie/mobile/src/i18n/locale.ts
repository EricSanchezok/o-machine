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

export function formatBytes(bytes: number, language: Language): string {
  const order = Math.max(0, Math.min(3, Math.floor(Math.log2(Math.max(1, bytes)) / 10)));
  const value = new Intl.NumberFormat(language, { maximumFractionDigits: 1 }).format(
    bytes / 1024 ** order,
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
