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
import { CheckCircleIcon, KeyIcon } from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  Input,
  Select,
  type SelectOption,
  Switch,
} from '@/design/primitives';

const PROTOCOL_OPTIONS: readonly SelectOption<OracleWireProtocol>[] = [
  {
    value: 'open_ai_chat',
    label: 'OpenAI Chat Completions',
    description: 'OpenAI / DeepSeek / Qwen / Ollama',
  },
  { value: 'open_ai_responses', label: 'OpenAI Responses API', description: 'OpenAI 原生推理接口' },
  { value: 'anthropic', label: 'Anthropic Messages', description: 'Claude 原生消息接口' },
  { value: 'gemini', label: 'Google Gemini', description: 'Gemini 流式接口' },
];

interface ProviderFormValues {
  id: string;
  protocol: OracleWireProtocol;
  baseUrl: string;
  apiKey: string;
  probeModel: string;
  enabled: boolean;
}

export interface ProviderEditorDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  editing: OracleProviderItem | null;
  onSaved: (snapshot: OracleSnapshot) => void;
}

/**
 * Schema-backed `react-hook-form` dialog for creating/editing an OMS LLM provider with
 * live `models.dev` catalog presets and draft connectivity probing.
 */
export function ProviderEditorDialog({
  open,
  onOpenChange,
  editing,
  onSaved,
}: ProviderEditorDialogProps) {
  const [catalogPresets, setCatalogPresets] = useState<OracleCatalogProvider[]>([]);
  const [saving, setSaving] = useState(false);
  const [probing, setProbing] = useState(false);

  const form = useForm<ProviderFormValues>({
    defaultValues: {
      id: '',
      protocol: 'open_ai_chat',
      baseUrl: '',
      apiKey: '',
      probeModel: '',
      enabled: true,
    },
  });

  useEffect(() => {
    if (!open) return;
    form.reset({
      id: editing?.id ?? '',
      protocol: editing?.protocol ?? 'open_ai_chat',
      baseUrl: editing?.baseUrl ?? '',
      apiKey: '',
      probeModel: '',
      enabled: editing?.enabled ?? true,
    });
    if (!editing) {
      void homieBridge
        .queryOracleCatalog({ query: null, providerId: null })
        .then((res) => setCatalogPresets(res.providers.slice(0, 8)))
        .catch(() => setCatalogPresets([]));
    }
  }, [editing, form, open]);

  function applyPreset(preset: OracleCatalogProvider) {
    form.setValue('id', preset.id, { shouldDirty: true });
    form.setValue('protocol', preset.protocol, { shouldDirty: true });
    form.setValue('baseUrl', preset.baseUrl, { shouldDirty: true });
  }

  async function handleProbeDraft() {
    const values = form.getValues();
    if (!values.baseUrl.trim() || !values.probeModel.trim()) {
      toast.error('请先填写 Base URL 和测试模型 ID');
      return;
    }
    setProbing(true);
    try {
      const report = await homieBridge.probeOracle({
        model: values.probeModel.trim(),
        draftProtocol: values.protocol,
        draftBaseUrl: values.baseUrl.trim(),
        draftApiKey: values.apiKey.trim() || null,
        reuseSecretsFromProvider: editing?.id ?? null,
      });
      toast.success(`连通成功 · ${report.model} (${report.ttftMs ?? report.latencyMs}ms)`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setProbing(false);
    }
  }

  const handleSubmit = form.handleSubmit(async (values) => {
    setSaving(true);
    try {
      const updated = await homieBridge.putOracleProvider({
        id: values.id.trim(),
        protocol: values.protocol,
        baseUrl: values.baseUrl.trim(),
        apiKey: values.apiKey.trim() || null,
        clearApiKey: false,
        enabled: values.enabled,
      });
      onSaved(updated);
      toast.success(editing ? `已更新 ${values.id}` : `已添加 ${values.id}`);
      onOpenChange(false);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSaving(false);
    }
  });

  const protocolVal = form.watch('protocol');
  const enabledVal = form.watch('enabled');

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={editing ? `编辑供应商 · ${editing.id}` : '添加模型供应商'}
      description="密钥通过 OMS 加密保险库保存，客户端永不明文回显"
      footer={
        <>
          <Button
            variant="soft"
            size="sm"
            disabled={probing || saving}
            onClick={() => void handleProbeDraft()}
          >
            <CheckCircleIcon className="h-3.5 w-3.5" />
            <span>{probing ? '探测中…' : '测试连通'}</span>
          </Button>
          <Button variant="primary" size="sm" disabled={saving} onClick={() => void handleSubmit()}>
            <span>{saving ? '保存中…' : '保存供应商'}</span>
          </Button>
        </>
      }
    >
      <form onSubmit={(ev) => void handleSubmit(ev)} className="space-y-4">
        {!editing && catalogPresets.length > 0 ? (
          <div className="space-y-1.5">
            <span className="text-2xs font-medium text-muted">从 models.dev 目录快速填充</span>
            <div className="flex flex-wrap gap-1.5">
              {catalogPresets.map((preset) => (
                <button
                  key={preset.id}
                  type="button"
                  onClick={() => applyPreset(preset)}
                  className="cursor-pointer rounded-pill bg-wash px-2.5 py-1 text-2xs font-medium text-secondary transition-colors hover:bg-wash-hover hover:text-primary"
                >
                  {preset.name}
                </button>
              ))}
            </div>
          </div>
        ) : null}

        <div className="grid grid-cols-2 gap-3">
          <div className="space-y-1">
            <label htmlFor="provider-id" className="text-2xs font-medium text-muted">
              供应商标识
            </label>
            <Input
              id="provider-id"
              disabled={Boolean(editing)}
              placeholder="openai / deepseek / local"
              className="h-8 font-mono text-xs"
              {...form.register('id', { required: true })}
            />
          </div>
          <div className="space-y-1">
            <span className="block text-2xs font-medium text-muted">协议类型</span>
            <Select
              value={protocolVal}
              onValueChange={(next) => form.setValue('protocol', next)}
              options={PROTOCOL_OPTIONS}
              ariaLabel="协议类型"
              className="w-full"
            />
          </div>
        </div>

        <div className="space-y-1">
          <label htmlFor="provider-base-url" className="text-2xs font-medium text-muted">
            API Base URL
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
            {editing?.hasApiKey ? <Badge tone="ok">保险库已配置</Badge> : null}
          </div>
          <Input
            id="provider-api-key"
            type="password"
            autoComplete="off"
            placeholder={editing?.hasApiKey ? '留空则保持现有密钥不变' : 'sk-...'}
            className="h-8 font-mono text-xs"
            {...form.register('apiKey')}
          />
        </div>

        <div className="space-y-1">
          <label htmlFor="provider-probe-model" className="text-2xs font-medium text-muted">
            连通性测试模型（可选，仅用于「测试连通」）
          </label>
          <Input
            id="provider-probe-model"
            placeholder="例如 gpt-4o-mini / claude-sonnet-4-5"
            className="h-8 font-mono text-xs"
            {...form.register('probeModel')}
          />
        </div>

        <div className="flex items-center justify-between rounded-md bg-wash px-3.5 py-2.5">
          <div>
            <p className="text-xs font-medium text-primary">启用此供应商</p>
            <p className="text-2xs text-muted">关闭后将从 Oracle 路由表中暂时移除</p>
          </div>
          <Switch
            label="启用供应商"
            checked={enabledVal}
            onCheckedChange={(checked) => form.setValue('enabled', checked)}
          />
        </div>
      </form>
    </Dialog>
  );
}
