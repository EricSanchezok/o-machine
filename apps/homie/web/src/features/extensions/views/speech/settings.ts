// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// The managed configuration belongs to this package. Other implementations of
// speech@1.1 can have completely different operator settings.
import type { ExtensionItem } from '@/bridge/generated';

export type Direction = 'recognition' | 'synthesis';
export type Credential = 'api_key' | `${Direction}_credential`;
type Field =
  | Credential
  | 'voice'
  | 'voices'
  | 'synthesis_speed'
  | `${Direction}_${'provider' | 'model' | 'base_url'}`;

export interface Configuration {
  extension_id: string;
  revision: number;
  schema: {
    fields: {
      key: string;
      type: string;
      secret?: boolean;
      default?: string | number;
      suggestions?: string[];
      options?: string[];
      max_items?: number;
      max_len?: number;
      min?: number;
      max?: number;
    }[];
  };
  values: Partial<Record<Field, string | number | string[]>>;
  secrets: Partial<Record<Credential, { is_set: boolean }>>;
}

// Only deliberate edits go on the wire. Null explicitly removes a secret.
// An empty password box always keeps the current vault entry.
export type Edits = Partial<Record<Field, string | null>>;
export type Status = {
  revision: number;
  voice: string;
  voices: string[];
  voice_labels: Record<string, Record<string, string>>;
};

export function supportsSpeechSetup(extension: ExtensionItem) {
  return (
    extension.management === 'supervised' &&
    extension.packageId === 'omachine/speech' &&
    extension.provides.includes('speech@1.1')
  );
}

export function validSpeechConfig(config: Configuration, id: string) {
  if (
    config.extension_id !== id ||
    !Number.isSafeInteger(config.revision) ||
    !Array.isArray(config.schema?.fields) ||
    !config.values ||
    !config.secrets
  )
    return false;
  const required: Record<Field, string> = {
    api_key: 'secret',
    voice: 'string',
    voices: 'string_list',
    synthesis_speed: 'number',
    recognition_provider: 'enum',
    synthesis_provider: 'enum',
    recognition_model: 'string',
    synthesis_model: 'string',
    recognition_base_url: 'string',
    synthesis_base_url: 'string',
    recognition_credential: 'secret',
    synthesis_credential: 'secret',
  };
  return Object.entries(required).every(([key, kind]) =>
    config.schema.fields.some(
      (field) =>
        field.key === key &&
        (kind === 'secret'
          ? field.secret && field.type === 'string'
          : !field.secret && field.type === kind),
    ),
  );
}

export function valueFor(config: Configuration, edits: Edits, key: Field): string {
  if (edits[key] !== undefined) return edits[key] ?? '';
  const saved =
    config.values[key] ?? config.schema.fields.find((field) => field.key === key)?.default;
  return Array.isArray(saved) ? saved.join('\n') : String(saved ?? '');
}

export function voiceOptions(config: Configuration, edits: Edits, status?: Status) {
  const supplied = parseVoices(valueFor(config, edits, 'voices'));
  const matches =
    status?.revision === config.revision &&
    (['synthesis_model', 'synthesis_provider', 'synthesis_base_url'] as const).every(
      (key) => valueFor(config, edits, key) === valueFor(config, {}, key),
    );
  const labels = matches ? status?.voice_labels?.['zh-Hans'] : undefined;
  const choices = matches && edits.voices === undefined ? status.voices : supplied;
  return choices.map((id) => ({
    value: id,
    label: labels && Object.hasOwn(labels, id) ? `${labels[id]} · ${id}` : id,
  }));
}

// Only the bundled synthesis model has a built-in catalogue. A configured
// list always supplies a default, even with the daemon stopped.
export function needsVoiceId(config: Configuration, edits: Edits) {
  const provider = valueFor(config, edits, 'synthesis_provider');
  if (provider === 'disabled' || valueFor(config, edits, 'voices').trim()) return false;
  const model = valueFor(config, edits, 'synthesis_model').trim();
  const stockModel = config.schema.fields.find((field) => field.key === 'synthesis_model')
    ?.suggestions?.[0];
  return provider !== 'dashscope' || (model !== '' && model !== stockModel);
}

function parseVoices(raw: string) {
  return [
    ...new Set(
      raw
        .split('\n')
        .map((id) => id.trim())
        .filter(Boolean),
    ),
  ];
}

function validateEndpoint(base: string, authenticated: boolean) {
  const invalid = new Error('请填写完整的服务地址，去掉账号、查询参数和片段。');
  if (!/^https?:\/\/[^/]/.test(base) || /[\\@?#\s]/.test(base) || !URL.canParse(base)) {
    throw invalid;
  }
  const url = new URL(base);
  if (url.port === '0') throw invalid;
  if (url.protocol === 'https:') return;
  if (authenticated) throw new Error('使用密钥时，服务地址必须以 https:// 开头。');
  if (!/^127(?:\.\d{1,3}){3}$/.test(url.hostname) && url.hostname !== '[::1]') {
    throw new Error('只有本机回环地址可以使用 HTTP。');
  }
}

export function speechPatch(config: Configuration, edits: Edits) {
  const set: Record<string, string | number | string[]> = {};
  const unset: string[] = [];
  const get = (key: Field) => valueFor(config, edits, key).trim();
  const recognition = get('recognition_provider');
  const synthesis = get('synthesis_provider');
  const usesDashScope = recognition === 'dashscope' || synthesis === 'dashscope';
  for (const direction of ['recognition', 'synthesis'] as const) {
    const changed = Object.keys(edits).some(
      (key) =>
        key.startsWith(`${direction}_`) ||
        (direction === 'synthesis' && (key === 'voice' || key === 'voices')),
    );
    if (!changed) continue;
    if (direction === 'synthesis' && !get('voice') && needsVoiceId(config, edits)) {
      throw new Error('请为朗读服务填写音色 ID 或备选音色。');
    }
    if (get(`${direction}_provider`) !== 'openai-compatible') continue;
    const base = get(`${direction}_base_url`);
    const credential = `${direction}_credential` as const;
    const stored = config.secrets[credential]?.is_set && edits[credential] !== null;
    if (stored && !get(credential) && base !== config.values[`${direction}_base_url`]) {
      throw new Error('地址已更改。请重新输入对应的密钥，或清除已保存的密钥。');
    }
    validateEndpoint(base, !!(stored || get(credential)));
    if (!get(`${direction}_model`)) throw new Error('请填写兼容服务使用的模型名称。');
  }
  const encoder = new TextEncoder();
  const voiceLimit = config.schema.fields.find((field) => field.key === 'voice')?.max_len ?? 128;
  function validateId(value: string, limit: number) {
    if (value.includes('://') || /\p{Cc}/u.test(value) || encoder.encode(value).length > limit) {
      throw new Error('请检查音色或模型名称的长度和格式。');
    }
  }
  for (const field of config.schema.fields) {
    const key = field.key as Field;
    if (!Object.hasOwn(edits, key)) continue;
    if (field.secret && edits[key] === null) {
      if (config.secrets[key as Credential]?.is_set) unset.push(key);
      continue;
    }
    const direction = key.startsWith('recognition_') ? recognition : synthesis;
    if (key === 'api_key' ? !usesDashScope : direction === 'disabled' && !key.endsWith('_provider'))
      continue;
    if (
      (key.endsWith('_base_url') || key.endsWith('_credential') || key === 'synthesis_speed') &&
      direction !== 'openai-compatible'
    )
      continue;

    const input = get(key);
    if (field.secret) {
      if (!input) continue;
      if (!/^[!-~]+$/.test(input)) throw new Error('密钥中不能包含空格或换行。');
      const secret =
        key === 'api_key'
          ? input
          : `${get(key === 'recognition_credential' ? 'recognition_base_url' : 'synthesis_base_url')} ${input}`;
      if (field.max_len && encoder.encode(secret).length > field.max_len) {
        throw new Error('密钥或服务地址过长，请检查输入。');
      }
      set[key] = secret;
      continue;
    }
    if (!input) {
      if (Object.hasOwn(config.values, key)) unset.push(key);
      continue;
    }
    if (key === 'voice' || key.endsWith('_model')) validateId(input, field.max_len ?? 128);
    let value: string | number | string[] = input;
    if (key === 'synthesis_speed') {
      value = Number(input);
      if (!Number.isFinite(value) || value < (field.min ?? 0.25) || value > (field.max ?? 4))
        throw new Error('语速超出可选范围。');
    } else if (key === 'voices') {
      value = parseVoices(input);
      for (const item of value) validateId(item, voiceLimit);
      if (value.length > (field.max_items ?? 64)) throw new Error('备选音色过多。');
    }
    if (JSON.stringify(value) !== JSON.stringify(config.values[key] ?? field.default))
      set[key] = value;
  }
  return { set, unset };
}
