import { useEffect, useState } from 'react';
import { useForm } from 'react-hook-form';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type {
  OracleCatalogProvider,
  OracleProviderItem,
  OracleSnapshot,
  OracleWireProtocol,
} from '@/bridge/generated';
import { cn } from '@/design/cn';
import { KeyIcon, SearchIcon, UrgentIcon } from '@/design/icons';
import { Button, Dialog, Input, Select, type SelectOption, Switch } from '@/design/primitives';
import { ModelIdField } from '@/features/models/ModelIdField';

const PROTOCOL_OPTIONS: readonly SelectOption<OracleWireProtocol>[] = [
  { value: 'open_ai_chat', label: 'OpenAI Chat' },
  { value: 'open_ai_responses', label: 'OpenAI Responses' },
  { value: 'anthropic', label: 'Anthropic' },
  { value: 'gemini', label: 'Gemini' },
];

interface ProviderFormValues {
  id: string;
  protocol: OracleWireProtocol;
  baseUrl: string;
  apiKey: string;
  clearApiKey: boolean;
  probeModel: string;
  enabled: boolean;
  setAsDefault: boolean;
}

export interface ProviderEditorDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  editing: OracleProviderItem | null;
  offerSetAsDefault: boolean;
  onSaved: (snapshot: OracleSnapshot) => void;
}

/**
 * Minimal schema-backed dialog for adding/editing an OMS LLM provider with full searchable
 * `models.dev` presets, catalog-assisted probe model picker, and optional one-click default binding.
 */
export function ProviderEditorDialog({
  open,
  onOpenChange,
  editing,
  offerSetAsDefault,
  onSaved,
}: ProviderEditorDialogProps) {
  const [presetQuery, setPresetQuery] = useState('');
  const [catalogPresets, setCatalogPresets] = useState<OracleCatalogProvider[]>([]);
  const [saving, setSaving] = useState(false);
  const [probing, setProbing] = useState(false);

  const form = useForm<ProviderFormValues>({
    defaultValues: {
      id: '',
      protocol: 'open_ai_chat',
      baseUrl: '',
      apiKey: '',
      clearApiKey: false,
      probeModel: '',
      enabled: true,
      setAsDefault: false,
    },
  });

  useEffect(() => {
    if (!open) return;
    setPresetQuery('');
    form.reset({
      id: editing?.id ?? '',
      protocol: editing?.protocol ?? 'open_ai_chat',
      baseUrl: editing?.baseUrl ?? '',
      apiKey: '',
      clearApiKey: false,
      probeModel: '',
      enabled: editing?.enabled ?? true,
      setAsDefault: !editing && offerSetAsDefault,
    });
  }, [editing, form, offerSetAsDefault, open]);

  useEffect(() => {
    if (!open || editing) return;
    let cancelled = false;
    const handle = setTimeout(
      () => {
        void homieBridge
          .queryOracleCatalog({ query: presetQuery.trim() || null, providerId: null })
          .then((res) => {
            if (!cancelled) setCatalogPresets(res.providers.slice(0, 12));
          })
          .catch(() => {
            if (!cancelled) setCatalogPresets([]);
          });
      },
      presetQuery.trim() ? 140 : 0,
    );
    return () => {
      cancelled = true;
      clearTimeout(handle);
    };
  }, [editing, open, presetQuery]);

  function applyPreset(preset: OracleCatalogProvider) {
    form.setValue('id', preset.id, { shouldDirty: true });
    form.setValue('protocol', preset.protocol, { shouldDirty: true });
    form.setValue('baseUrl', preset.baseUrl, { shouldDirty: true });
  }

  async function handleProbeDraft() {
    const values = form.getValues();
    if (!values.baseUrl.trim() || !values.probeModel.trim()) {
      toast.error('请填写 Base URL 和模型 ID');
      return;
    }
    setProbing(true);
    try {
      const report = await homieBridge.probeOracle({
        model: values.probeModel.trim(),
        draftProtocol: values.protocol,
        draftBaseUrl: values.baseUrl.trim(),
        draftApiKey: values.apiKey.trim() || null,
        reuseSecretsFromProvider: values.clearApiKey ? null : (editing?.id ?? null),
      });
      toast.success(`${report.model} · ${report.ttftMs ?? report.latencyMs}ms`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setProbing(false);
    }
  }

  const handleSubmit = form.handleSubmit(async (values) => {
    const providerId = values.id.trim();
    const baseUrl = values.baseUrl.trim();
    if (!providerId || !baseUrl) {
      toast.error('请填写标识与 Base URL');
      return;
    }
    setSaving(true);
    try {
      let updated = await homieBridge.putOracleProvider({
        id: providerId,
        protocol: values.protocol,
        baseUrl,
        apiKey: values.clearApiKey ? null : values.apiKey.trim() || null,
        clearApiKey: values.clearApiKey,
        enabled: values.enabled,
      });

      const probeModel = values.probeModel.trim();
      if (!editing && values.setAsDefault && probeModel) {
        try {
          updated = await homieBridge.patchOracleDefaults({
            defaultModel: `${providerId}/${probeModel}`,
            defaultReasoningEffort: { action: 'unchanged' },
            botModel: { action: 'unchanged' },
            botReasoningEffort: { action: 'unchanged' },
            utilityModel: { action: 'unchanged' },
            utilityReasoningEffort: { action: 'unchanged' },
            arbiterModel: { action: 'unchanged' },
            arbiterReasoningEffort: { action: 'unchanged' },
          });
        } catch (err) {
          toast.error(formatBridgeError(err));
        }
      }

      onSaved(updated);
      toast.success(editing ? `已更新 ${providerId}` : `已添加 ${providerId}`);
      onOpenChange(false);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSaving(false);
    }
  });

  const idVal = form.watch('id');
  const protocolVal = form.watch('protocol');
  const enabledVal = form.watch('enabled');
  const clearApiKeyVal = form.watch('clearApiKey');
  const probeModelVal = form.watch('probeModel');
  const setAsDefaultVal = form.watch('setAsDefault');

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={editing ? `编辑 · ${editing.id}` : '添加供应商'}
      footer={
        <>
          <Button variant="ghost" size="sm" disabled={saving} onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            variant="soft"
            size="sm"
            disabled={probing || saving}
            onClick={() => void handleProbeDraft()}
          >
            <UrgentIcon className="h-3.5 w-3.5" />
            <span>{probing ? '测速中…' : '测速'}</span>
          </Button>
          <Button variant="primary" size="sm" disabled={saving} onClick={() => void handleSubmit()}>
            <span>{saving ? '保存中…' : '保存'}</span>
          </Button>
        </>
      }
    >
      <form onSubmit={(ev) => void handleSubmit(ev)} className="space-y-3.5">
        {!editing ? (
          <div className="space-y-2">
            <div className="relative">
              <SearchIcon className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
              <Input
                value={presetQuery}
                onChange={(ev) => setPresetQuery(ev.target.value)}
                placeholder="搜索供应商预设"
                className="h-8 pl-8 text-xs"
              />
            </div>
            {catalogPresets.length > 0 ? (
              <div className="flex flex-wrap gap-1.5">
                {catalogPresets.map((preset) => (
                  <button
                    key={preset.id}
                    type="button"
                    onClick={() => applyPreset(preset)}
                    className={cn(
                      'cursor-pointer rounded-pill px-2.5 py-1 text-2xs font-medium transition-colors outline-none',
                      idVal === preset.id
                        ? 'homie-tactile-accent text-accent-fg'
                        : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    {preset.name}
                  </button>
                ))}
              </div>
            ) : null}
          </div>
        ) : null}

        <div className="grid grid-cols-2 gap-3">
          <div className="space-y-1">
            <label htmlFor="provider-id" className="text-2xs font-medium text-muted">
              标识
            </label>
            <Input
              id="provider-id"
              disabled={Boolean(editing)}
              placeholder="deepseek / openai"
              className="h-8 font-mono text-xs"
              {...form.register('id', { required: true })}
            />
          </div>
          <div className="space-y-1">
            <span className="block text-2xs font-medium text-muted">协议</span>
            <Select
              value={protocolVal}
              onValueChange={(next) => form.setValue('protocol', next)}
              options={PROTOCOL_OPTIONS}
              label="协议"
              className="w-full"
            />
          </div>
        </div>

        <div className="space-y-1">
          <label htmlFor="provider-base-url" className="text-2xs font-medium text-muted">
            Base URL
          </label>
          <Input
            id="provider-base-url"
            placeholder="https://api.openai.com/v1"
            className="h-8 font-mono text-xs"
            {...form.register('baseUrl', { required: true })}
          />
        </div>

        <div className="space-y-1">
          <div className="flex items-center justify-between">
            <label
              htmlFor="provider-api-key"
              className="inline-flex items-center gap-1 text-2xs font-medium text-muted"
            >
              <KeyIcon className="h-3 w-3" />
              <span>API Key</span>
            </label>
            {editing?.hasApiKey ? (
              <button
                type="button"
                onClick={() => {
                  const next = !clearApiKeyVal;
                  form.setValue('clearApiKey', next);
                  if (next) form.setValue('apiKey', '');
                }}
                className={cn(
                  'cursor-pointer text-2xs transition-colors outline-none',
                  clearApiKeyVal ? 'text-err' : 'text-muted hover:text-primary',
                )}
              >
                {clearApiKeyVal ? '取消清除' : '清除密钥'}
              </button>
            ) : null}
          </div>
          <Input
            id="provider-api-key"
            type="password"
            autoComplete="off"
            disabled={clearApiKeyVal}
            placeholder={
              clearApiKeyVal ? '保存时将清除密钥' : editing?.hasApiKey ? '留空保持不变' : 'sk-...'
            }
            className="h-8 font-mono text-xs"
            {...form.register('apiKey')}
          />
        </div>

        <div className="space-y-1">
          <label htmlFor="provider-probe-model" className="text-2xs font-medium text-muted">
            模型（测速{!editing && offerSetAsDefault ? ' / 设为主脑' : ''}）
          </label>
          <ModelIdField
            id="provider-probe-model"
            providerId={idVal}
            value={probeModelVal}
            onChange={(next) => form.setValue('probeModel', next, { shouldDirty: true })}
            placeholder="选择或输入模型 ID"
          />
        </div>

        {!editing && offerSetAsDefault && probeModelVal.trim().length > 0 ? (
          <div className="flex items-center justify-between rounded-md bg-wash px-3.5 py-2">
            <span className="text-xs font-medium text-primary">设为主脑</span>
            <Switch
              label="设为主脑"
              checked={setAsDefaultVal}
              onCheckedChange={(checked) => form.setValue('setAsDefault', checked)}
            />
          </div>
        ) : null}

        {editing ? (
          <div className="flex items-center justify-between rounded-md bg-wash px-3.5 py-2">
            <span className="text-xs font-medium text-primary">启用</span>
            <Switch
              label="启用供应商"
              checked={enabledVal}
              onCheckedChange={(checked) => form.setValue('enabled', checked)}
            />
          </div>
        ) : null}
      </form>
    </Dialog>
  );
}
