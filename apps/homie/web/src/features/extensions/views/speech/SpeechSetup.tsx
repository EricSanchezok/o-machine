// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useEffect, useState } from 'react';
import { toast } from 'sonner';
import { homieBridge } from '@/bridge/client';
import type { ExtensionItem } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { CaretDownIcon, CheckIcon } from '@/design/icons';
import { Button, Input, Select, Skeleton, Textarea } from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  type Configuration,
  type Credential,
  type Direction,
  type Edits,
  needsVoiceId,
  type Status,
  speechPatch,
  validSpeechConfig,
  valueFor,
  voiceOptions,
} from './settings';

const providerLabels: Record<string, string> = {
  dashscope: '阿里云百炼',
  'openai-compatible': 'OpenAI 兼容服务',
  disabled: '关闭',
};

async function readConfig(id: string): Promise<Configuration> {
  const config = JSON.parse(await homieBridge.getExtensionConfig(id));
  if (!validSpeechConfig(config, id)) throw new Error('Unexpected Speech configuration');
  return config;
}

interface Props {
  extension: ExtensionItem;
  onSaved: () => void;
}

export function SpeechSetup({ extension, onSaved }: Props) {
  const { id, controlNamespaces } = extension;
  const [machine] = useState(() => useHomieStore.getState().machine.activeMachine);
  const namespace = controlNamespaces.length === 1 ? controlNamespaces[0] : undefined;
  const [config, setConfig] = useState<Configuration>();
  const [status, setStatus] = useState<Status>();
  const [statusPending, setStatusPending] = useState(() =>
    Boolean(namespace && extension.connected),
  );
  const [edits, setEdits] = useState<Edits>({});
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [customVoice, setCustomVoice] = useState(false);

  useEffect(() => {
    let active = true;
    void readConfig(id)
      .then((view) => {
        if (active) setConfig(view);
      })
      .catch(() => {
        if (active) setError('无法读取语音设置，请重新打开。');
      });
    return () => {
      active = false;
    };
  }, [id]);

  useEffect(() => {
    setStatus(undefined);
    if (!namespace || !extension.connected) {
      setStatusPending(false);
      return;
    }
    let active = true;
    setStatusPending(true);
    void callExtensionJson<Status>(namespace, 'status')
      .then((reply) => {
        if (
          active &&
          Array.isArray(reply.voices) &&
          reply.voices.every((v) => typeof v === 'string')
        )
          setStatus(reply);
      })
      .catch(() => {}) // Configuration remains available while the daemon is offline.
      .finally(() => {
        if (active) setStatusPending(false);
      });
    return () => {
      active = false;
    };
  }, [namespace, extension.connected]);

  if (!config)
    return error ? (
      <p role="alert" className="text-xs text-err">
        {error}
      </p>
    ) : (
      <Skeleton className="h-32" />
    );

  const get = (key: keyof Edits) => valueFor(config, edits, key);
  const field = (key: keyof Edits) => config.schema.fields.find((item) => item.key === key);
  const usesDashScope = [get('recognition_provider'), get('synthesis_provider')].includes(
    'dashscope',
  );
  const voices = voiceOptions(config, edits, status);
  const voice = get('voice');
  const requiresVoice = needsVoiceId(config, edits);
  const defaultVoice =
    !voice && !config.values.voice && status?.revision === config.revision
      ? voices.find((option) => option.value === status.voice)?.label
      : undefined;
  const awaitingSavedVoice =
    statusPending && Boolean(voice) && edits.voice === undefined && !customVoice;
  const selectVoices =
    awaitingSavedVoice && !voices.some((option) => option.value === voice)
      ? [{ value: voice, label: voice }, ...voices]
      : voices;
  const typedVoice =
    customVoice ||
    (voice
      ? !awaitingSavedVoice && !selectVoices.some((option) => option.value === voice)
      : requiresVoice);

  function update(changes: Edits) {
    setEdits((previous) => ({ ...previous, ...changes }));
    setError('');
  }

  function credential(key: Credential, title: string) {
    const stored = config?.secrets[key]?.is_set;
    const clearing = edits[key] === null;
    return (
      <div className="space-y-1.5">
        <div className="flex items-center justify-between gap-2">
          <label htmlFor={key} className="text-xs font-medium text-primary">
            {title}
          </label>
          {stored && (
            <Button
              size="sm"
              variant="ghost"
              onClick={() => update({ [key]: clearing ? '' : null })}
            >
              {clearing ? '撤销清除' : '清除密钥'}
            </Button>
          )}
        </div>
        <Input
          id={key}
          type="password"
          autoComplete="new-password"
          spellCheck={false}
          placeholder={
            clearing
              ? '保存后清除'
              : stored
                ? '已保存，留空则保留'
                : key === 'api_key'
                  ? '粘贴北京地域的 API Key'
                  : '可选，无需授权时留空'
          }
          value={edits[key] ?? ''}
          onChange={(event) => update({ [key]: event.target.value })}
        />
      </div>
    );
  }

  function directionFields(direction: Direction) {
    const title = direction === 'recognition' ? '语音识别' : '朗读';
    const key = `${direction}_provider` as const;
    const model = `${direction}_model` as const;
    const base = `${direction}_base_url` as const;
    const secret = `${direction}_credential` as const;
    const provider = get(key);
    const compatible = provider === 'openai-compatible';
    return (
      <div className="space-y-2.5">
        <div className="flex items-center justify-between gap-2">
          <span className="text-xs font-medium text-primary">{title}</span>
          <Select
            label={title}
            value={provider}
            options={(field(key)?.options ?? []).map((value) => ({
              value,
              label: providerLabels[value] ?? value,
            }))}
            onValueChange={(value) => update({ [key]: value })}
          />
        </div>
        {provider !== 'disabled' && (
          <label htmlFor={model} className="flex items-center gap-3 text-xs text-secondary">
            <span className="w-14 shrink-0">模型</span>
            <Input
              id={model}
              aria-label={`${title}模型`}
              spellCheck={false}
              value={get(model)}
              placeholder={
                compatible ? '模型名称' : `默认模型 · ${field(model)?.suggestions?.[0] ?? ''}`
              }
              onChange={(event) => update({ [model]: event.target.value })}
            />
          </label>
        )}
        {compatible && (
          <>
            <label htmlFor={base} className="flex items-center gap-3 text-xs text-secondary">
              <span className="w-14 shrink-0">服务地址</span>
              <Input
                id={base}
                aria-label={`${title}服务地址`}
                value={get(base)}
                spellCheck={false}
                placeholder="https://example.com/v1"
                onChange={(event) =>
                  update({
                    [base]: event.target.value,
                    [secret]: edits[secret] === null ? null : '',
                  })
                }
              />
            </label>
            {credential(secret, `${title}密钥`)}
            {direction === 'synthesis' && (
              <label
                htmlFor="synthesis_speed"
                className="flex items-center justify-between gap-2 text-xs font-medium text-primary"
              >
                语速
                <Input
                  id="synthesis_speed"
                  className="max-w-28"
                  type="number"
                  step="any"
                  min={field('synthesis_speed')?.min}
                  max={field('synthesis_speed')?.max}
                  value={get('synthesis_speed')}
                  onChange={(event) => update({ synthesis_speed: event.target.value })}
                />
              </label>
            )}
          </>
        )}
      </div>
    );
  }

  async function save() {
    if (!config || saving) return;
    let patch: ReturnType<typeof speechPatch>;
    try {
      patch = speechPatch(config, edits);
    } catch (problem) {
      setError(problem instanceof Error ? problem.message : '请检查输入。');
      return;
    }
    if (!Object.keys(patch.set).length && !patch.unset.length) {
      toast.info('设置未发生变化');
      return;
    }
    setSaving(true);
    setError('');
    try {
      if (
        (await readConfig(id)).revision !== config.revision ||
        machine !== useHomieStore.getState().machine.activeMachine
      ) {
        setError('其他设备已更新语音设置，请重新打开后再试。');
        return;
      }
      await homieBridge.patchExtensionConfig({
        id,
        setJson: JSON.stringify(patch.set),
        unset: patch.unset,
      });
      setEdits({});
      toast.success('语音设置已保存');
      onSaved();
    } catch {
      setError('未能确认保存结果。请重新打开语音设置核对。');
    } finally {
      setSaving(false);
    }
  }

  return (
    <form
      className="space-y-4"
      onSubmit={(event) => {
        event.preventDefault();
        void save();
      }}
    >
      <fieldset disabled={saving} className="min-w-0 space-y-4">
        {usesDashScope && credential('api_key', '百炼密钥')}
        {get('synthesis_provider') !== 'disabled' && (
          <div className="space-y-1.5">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-medium text-primary">共享音色</span>
              <Select
                label="共享音色"
                value={typedVoice ? 'custom' : voice ? `id:${voice}` : 'default'}
                options={[
                  ...(requiresVoice
                    ? []
                    : [
                        {
                          value: 'default',
                          label: defaultVoice ? `默认 · ${defaultVoice}` : '跟随服务默认音色',
                        },
                      ]),
                  ...selectVoices.map(({ value, label }) => ({ value: `id:${value}`, label })),
                  { value: 'custom', label: '自定义音色' },
                ]}
                onValueChange={(value) => {
                  setCustomVoice(value === 'custom');
                  if (value !== 'custom')
                    update({ voice: value === 'default' ? '' : value.slice(3) });
                }}
              />
            </div>
            {typedVoice && (
              <Input
                value={voice}
                aria-label="音色 ID"
                placeholder="音色 ID"
                spellCheck={false}
                onChange={(event) => update({ voice: event.target.value })}
              />
            )}
          </div>
        )}
        <details className="group border-t border-hairline pt-3">
          <summary className="flex cursor-pointer list-none items-center justify-between text-xs font-medium text-secondary">
            高级设置
            <CaretDownIcon className="h-3.5 w-3.5 transition-transform group-open:rotate-180" />
          </summary>
          <div className="mt-4 space-y-4">
            {directionFields('recognition')}
            {directionFields('synthesis')}
            {get('synthesis_provider') !== 'disabled' && (
              <label
                htmlFor="voices"
                className="block space-y-1.5 text-xs font-medium text-primary"
              >
                <span>备选音色</span>
                <Textarea
                  id="voices"
                  rows={3}
                  value={get('voices')}
                  spellCheck={false}
                  placeholder="每行一个音色 ID，留空使用推荐列表"
                  onChange={(event) => update({ voices: event.target.value })}
                />
              </label>
            )}
          </div>
        </details>
      </fieldset>
      {error && (
        <p role="alert" className="text-xs text-err">
          {error}
        </p>
      )}
      <div className="flex justify-end border-t border-hairline pt-3">
        <Button variant="primary" size="sm" type="submit" disabled={saving}>
          <CheckIcon className="h-3.5 w-3.5" />
          {saving ? '保存中…' : '保存设置'}
        </Button>
      </div>
    </form>
  );
}
