import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { cn } from '@/design/cn';
import {
  CaretDownIcon,
  CaretRightIcon,
  CheckCircleIcon,
  DiscoverIcon,
  EyeIcon,
  RefreshIcon,
  SearchIcon,
  UrgentIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  Input,
  Select,
  type SelectOption,
  Skeleton,
  Switch,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  ACTION_MODE_LABELS,
  type ActionMode,
  ALL_ACTION_MODES,
  type CerebellumCatalogProtocol,
  type CerebellumDiscoverModelsResponse,
  type CerebellumProtocol,
  type CerebellumSummary,
  type CerebellumTestReport,
  type DiscoveredCerebellumModel,
  formatContextLength,
  formatPricePerMillion,
  REASONING_EFFORT_LABELS,
  type ReasoningEffort,
  resolveCerebellumDisplayName,
} from '@/features/extensions/views/embodied/types';

export interface EmbodiedCerebellumDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  namespace: string;
  catalog: CerebellumCatalogProtocol[];
  existing: CerebellumSummary[];
  editing: CerebellumSummary | null;
  onSaved: () => void;
}

const CEREBELLUM_ID_RE = /^[a-zA-Z0-9._-]{1,64}$/;
const NO_FALLBACK = '__none__';
const AUTO_EFFORT = '__auto__';
const SUPPORTED_EFFORTS: readonly ReasoningEffort[] = ['off', 'low', 'medium', 'high', 'max'];

export function EmbodiedCerebellumDialog({
  open,
  onOpenChange,
  namespace,
  catalog,
  existing,
  editing,
  onSaved,
}: EmbodiedCerebellumDialogProps) {
  const isEdit = editing !== null;

  const [id, setId] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [protocol, setProtocol] = useState<CerebellumProtocol>('openrouter_decisions');
  const [endpoint, setEndpoint] = useState('');
  const [model, setModel] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [clearApiKey, setClearApiKey] = useState(false);
  const [actionModes, setActionModes] = useState<ActionMode[]>(['discrete_choice']);
  const [supportsVision, setSupportsVision] = useState(true);
  const [statefulSession, setStatefulSession] = useState(false);
  const [fallbackId, setFallbackId] = useState(NO_FALLBACK);
  const [timeoutMs, setTimeoutMs] = useState('');
  const [authHeaderName, setAuthHeaderName] = useState('');
  const [actionSpaceId, setActionSpaceId] = useState('');
  const [maxTokens, setMaxTokens] = useState('');
  const [reasoningEffort, setReasoningEffort] = useState<string>(AUTO_EFFORT);

  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [probeResult, setProbeResult] = useState<CerebellumTestReport | null>(null);

  // Live model discovery panel (OpenRouter Decisions etc.)
  const [discoverOpen, setDiscoverOpen] = useState(false);
  const [discoverQuery, setDiscoverQuery] = useState('');
  const [discoverVisionOnly, setDiscoverVisionOnly] = useState(false);
  const [discoverFreeOnly, setDiscoverFreeOnly] = useState(false);
  const [discoverLoading, setDiscoverLoading] = useState(false);
  const [discoveredModels, setDiscoveredModels] = useState<DiscoveredCerebellumModel[]>([]);
  const discoverReqRef = useRef(0);

  const protocolMeta = useMemo(
    () => catalog.find((p) => p.protocol === protocol) ?? null,
    [catalog, protocol],
  );

  // Hydrate dialog state whenever opened
  useEffect(() => {
    if (!open) return;
    setProbeResult(null);
    setDiscoverOpen(false);
    setDiscoverQuery('');
    setDiscoverVisionOnly(false);
    setDiscoverFreeOnly(false);
    setDiscoveredModels([]);

    if (editing) {
      const s = editing.spec;
      setId(s.id);
      setDisplayName(s.display_name ?? '');
      setProtocol(s.protocol);
      setEndpoint(s.endpoint);
      setModel(s.model ?? '');
      setApiKey('');
      setClearApiKey(false);
      setActionModes(
        s.supported_action_modes.length > 0 ? s.supported_action_modes : ['discrete_choice'],
      );
      setSupportsVision(s.supports_vision);
      setStatefulSession(s.stateful_session);
      setFallbackId(s.fallback_id ?? NO_FALLBACK);
      setTimeoutMs(s.timeout_ms != null ? String(s.timeout_ms) : '');
      setAuthHeaderName(s.auth_header_name ?? '');
      setActionSpaceId(s.action_space_id ?? '');
      setMaxTokens(s.max_tokens != null ? String(s.max_tokens) : '');
      setReasoningEffort(s.reasoning_effort ?? AUTO_EFFORT);
      setAdvancedOpen(
        Boolean(s.fallback_id || s.timeout_ms || s.auth_header_name || s.action_space_id),
      );
      return;
    }

    const first = catalog[0] ?? null;
    const defaultProto: CerebellumProtocol = first?.protocol ?? 'openrouter_decisions';
    setId('');
    setDisplayName('');
    setProtocol(defaultProto);
    setEndpoint(first?.default_endpoint ?? '');
    setModel(first?.default_model ?? first?.recommended_models[0]?.id ?? '');
    setApiKey('');
    setClearApiKey(false);
    setActionModes(
      first && first.default_action_modes.length > 0
        ? first.default_action_modes
        : ['discrete_choice'],
    );
    setSupportsVision(first?.supports_vision_by_default ?? true);
    setStatefulSession(false);
    setFallbackId(NO_FALLBACK);
    setTimeoutMs('');
    setAuthHeaderName('');
    setActionSpaceId('');
    setMaxTokens('');
    setReasoningEffort(AUTO_EFFORT);
    setAdvancedOpen(false);
  }, [catalog, editing, open]);

  function handleProtocolChange(nextProto: CerebellumProtocol) {
    setProtocol(nextProto);
    setProbeResult(null);
    setDiscoverOpen(false);
    const meta = catalog.find((p) => p.protocol === nextProto);
    if (!meta) return;
    setEndpoint(meta.default_endpoint ?? '');
    setModel(meta.default_model ?? meta.recommended_models[0]?.id ?? '');
    if (meta.default_action_modes.length > 0) {
      setActionModes(meta.default_action_modes);
    }
    setSupportsVision(meta.supports_vision_by_default);
  }

  const runDiscover = useCallback(
    async (refresh = false) => {
      if (!protocolMeta?.supports_live_model_discovery) return;
      const reqId = ++discoverReqRef.current;
      setDiscoverLoading(true);
      try {
        const payload: Record<string, unknown> = {
          protocol,
          vision_only: discoverVisionOnly,
          free_only: discoverFreeOnly,
          refresh,
        };
        if (discoverQuery.trim()) payload.query = discoverQuery.trim();
        const trimmedEp = endpoint.trim();
        if (trimmedEp && trimmedEp !== protocolMeta.default_endpoint) {
          payload.endpoint = trimmedEp;
        }
        const res = await callExtensionJson<CerebellumDiscoverModelsResponse>(
          namespace,
          'cerebellum.discover_models',
          payload,
        );
        if (reqId !== discoverReqRef.current) return;
        setDiscoveredModels(res.models);
      } catch (err) {
        if (reqId === discoverReqRef.current) {
          toast.error(formatBridgeError(err));
        }
      } finally {
        if (reqId === discoverReqRef.current) {
          setDiscoverLoading(false);
        }
      }
    },
    [
      discoverFreeOnly,
      discoverQuery,
      discoverVisionOnly,
      endpoint,
      namespace,
      protocol,
      protocolMeta,
    ],
  );

  useEffect(() => {
    if (!discoverOpen) return;
    const timer = window.setTimeout(() => {
      void runDiscover(false);
    }, 180);
    return () => window.clearTimeout(timer);
  }, [discoverOpen, runDiscover]);

  function toggleActionMode(mode: ActionMode) {
    setActionModes((prev) => {
      if (prev.includes(mode)) {
        return prev.length > 1 ? prev.filter((m) => m !== mode) : prev;
      }
      return [...prev, mode];
    });
  }

  function buildDraftForTest(): Record<string, unknown> {
    const draft: Record<string, unknown> = {
      protocol,
      supported_action_modes: actionModes,
      supports_vision: supportsVision,
      stateful_session: statefulSession,
    };
    if (endpoint.trim()) draft.endpoint = endpoint.trim();
    if (model.trim()) draft.model = model.trim();
    if (actionSpaceId.trim() && actionModes.includes('action_chunk')) {
      draft.action_space_id = actionSpaceId.trim();
    }
    const parsedTimeout = Number.parseInt(timeoutMs.trim(), 10);
    if (!Number.isNaN(parsedTimeout) && parsedTimeout > 0) draft.timeout_ms = parsedTimeout;
    if (protocol === 'open_ai_chat') {
      const parsedTokens = Number.parseInt(maxTokens.trim(), 10);
      if (!Number.isNaN(parsedTokens) && parsedTokens > 0) draft.max_tokens = parsedTokens;
      if (reasoningEffort !== AUTO_EFFORT) draft.reasoning_effort = reasoningEffort;
    }
    if (authHeaderName.trim()) draft.auth_header_name = authHeaderName.trim();
    if (apiKey.trim()) {
      draft.api_key = apiKey.trim();
    } else if (editing?.has_secret && !clearApiKey) {
      draft.reuse_secret_from_id = editing.spec.id;
    }
    return draft;
  }

  async function handleTestDraft() {
    if (protocolMeta?.requires_endpoint && !endpoint.trim()) {
      toast.error('请先填写接口地址');
      return;
    }
    if (protocolMeta?.requires_model && !model.trim()) {
      toast.error('请先填写模型标识');
      return;
    }
    setTesting(true);
    setProbeResult(null);
    try {
      const report = await callExtensionJson<CerebellumTestReport>(namespace, 'cerebellum.test', {
        draft: buildDraftForTest(),
      });
      setProbeResult(report);
      if (!report.ok) {
        toast.error(formatBridgeError(report.message, '连接失败，请检查地址和授权后重试。'));
      }
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setTesting(false);
    }
  }

  async function handleSave() {
    const trimmedId = id.trim();
    if (!isEdit && !CEREBELLUM_ID_RE.test(trimmedId)) {
      toast.error('小脑 ID 仅支持 1–64 位字母、数字、点、横线或下划线');
      return;
    }
    if (protocolMeta?.requires_endpoint && !endpoint.trim()) {
      toast.error('请填写接口地址');
      return;
    }
    if (protocolMeta?.requires_model && !model.trim()) {
      toast.error('请填写模型标识');
      return;
    }

    setSaving(true);
    try {
      if (isEdit && editing) {
        const payload: Record<string, unknown> = {
          id: editing.spec.id,
          protocol,
          display_name: displayName.trim() || null,
          supported_action_modes: actionModes,
          supports_vision: supportsVision,
          stateful_session: statefulSession,
          model: model.trim() || null,
          fallback_id: fallbackId === NO_FALLBACK ? null : fallbackId,
          auth_header_name: authHeaderName.trim() || null,
          action_space_id:
            actionModes.includes('action_chunk') && actionSpaceId.trim()
              ? actionSpaceId.trim()
              : null,
        };
        if (endpoint.trim()) payload.endpoint = endpoint.trim();
        const parsedTimeout = Number.parseInt(timeoutMs.trim(), 10);
        payload.timeout_ms =
          timeoutMs.trim() && !Number.isNaN(parsedTimeout) ? parsedTimeout : null;
        if (protocol === 'open_ai_chat') {
          const parsedTokens = Number.parseInt(maxTokens.trim(), 10);
          payload.max_tokens =
            maxTokens.trim() && !Number.isNaN(parsedTokens) ? parsedTokens : null;
          payload.reasoning_effort = reasoningEffort === AUTO_EFFORT ? null : reasoningEffort;
        }
        if (apiKey.trim()) {
          payload.api_key = apiKey.trim();
        } else if (clearApiKey) {
          payload.clear_api_key = true;
        }
        await callExtensionJson<CerebellumSummary>(namespace, 'cerebellum.patch', payload);
        toast.success('小脑配置已更新');
      } else {
        const payload: Record<string, unknown> = {
          id: trimmedId,
          protocol,
          supported_action_modes: actionModes,
          supports_vision: supportsVision,
          stateful_session: statefulSession,
        };
        if (displayName.trim()) payload.display_name = displayName.trim();
        if (endpoint.trim()) payload.endpoint = endpoint.trim();
        if (model.trim()) payload.model = model.trim();
        if (apiKey.trim()) payload.api_key = apiKey.trim();
        if (fallbackId !== NO_FALLBACK) payload.fallback_id = fallbackId;
        const parsedTimeout = Number.parseInt(timeoutMs.trim(), 10);
        if (!Number.isNaN(parsedTimeout) && parsedTimeout > 0) payload.timeout_ms = parsedTimeout;
        if (authHeaderName.trim()) payload.auth_header_name = authHeaderName.trim();
        if (actionModes.includes('action_chunk') && actionSpaceId.trim()) {
          payload.action_space_id = actionSpaceId.trim();
        }
        if (protocol === 'open_ai_chat') {
          const parsedTokens = Number.parseInt(maxTokens.trim(), 10);
          if (!Number.isNaN(parsedTokens) && parsedTokens > 0) payload.max_tokens = parsedTokens;
          if (reasoningEffort !== AUTO_EFFORT) payload.reasoning_effort = reasoningEffort;
        }
        await callExtensionJson<CerebellumSummary>(namespace, 'cerebellum.upsert', payload);
        toast.success(`已添加小脑 ${trimmedId}`);
      }
      onSaved();
      onOpenChange(false);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSaving(false);
    }
  }

  const protocolOptions = useMemo<SelectOption<CerebellumProtocol>[]>(
    () =>
      catalog.map((p) => ({
        value: p.protocol,
        label: p.display_name,
        description: p.default_endpoint ? formatHintHost(p.default_endpoint) : undefined,
      })),
    [catalog],
  );

  const fallbackOptions = useMemo<SelectOption[]>(
    () => [
      { value: NO_FALLBACK, label: '无兜底' },
      ...existing
        .filter((c) => c.spec.id !== editing?.spec.id)
        .map((c) => ({
          value: c.spec.id,
          label: resolveCerebellumDisplayName(c),
        })),
    ],
    [editing?.spec.id, existing],
  );

  const effortOptions = useMemo<SelectOption[]>(
    () => [
      { value: AUTO_EFFORT, label: '默认' },
      ...SUPPORTED_EFFORTS.map((e) => ({ value: e, label: REASONING_EFFORT_LABELS[e] })),
    ],
    [],
  );

  const envHint =
    protocolMeta && protocolMeta.default_env_vars.length > 0
      ? `API 密钥（如 ${protocolMeta.default_env_vars[0]}）`
      : 'API 密钥（可选）';

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={isEdit ? `编辑小脑 · ${resolveCerebellumDisplayName(editing)}` : '添加小脑模型'}
      className="w-[min(520px,calc(100%-32px))]"
      footer={
        <div className="flex w-full flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Button
              size="sm"
              variant="soft"
              disabled={testing || saving}
              onClick={() => void handleTestDraft()}
            >
              {testing ? (
                <RefreshIcon className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <UrgentIcon className="h-3.5 w-3.5" />
              )}
              <span>测试连接</span>
            </Button>
            {probeResult ? (
              <span
                className={cn(
                  'inline-flex items-center gap-1 text-2xs font-medium',
                  probeResult.ok ? 'text-ok' : 'text-err',
                )}
              >
                {probeResult.ok ? <CheckCircleIcon className="h-3.5 w-3.5" /> : null}
                <span>{probeResult.ok ? `已连通 · ${probeResult.latency_ms} ms` : '连接失败'}</span>
              </span>
            ) : null}
          </div>

          <div className="flex items-center gap-2">
            <Button size="sm" variant="ghost" onClick={() => onOpenChange(false)}>
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={saving || (!isEdit && !id.trim())}
              onClick={() => void handleSave()}
            >
              {saving ? '保存中…' : '保存'}
            </Button>
          </div>
        </div>
      }
    >
      <div className="space-y-3.5">
        {/* Protocol */}
        <div className="space-y-1">
          <span className="block text-2xs font-medium text-secondary">协议</span>
          <Select
            value={protocol}
            onValueChange={handleProtocolChange}
            options={protocolOptions}
            label="小脑协议"
            className="w-full"
          />
        </div>

        {/* ID & Display Name */}
        <div className="grid grid-cols-2 gap-2.5">
          <div className="space-y-1">
            <label htmlFor="cb-id" className="text-2xs font-medium text-secondary">
              标识 ID
            </label>
            <Input
              id="cb-id"
              value={id}
              disabled={isEdit}
              placeholder="openrouter_vision"
              onChange={(ev) => setId(ev.target.value)}
            />
          </div>
          <div className="space-y-1">
            <label htmlFor="cb-name" className="text-2xs font-medium text-secondary">
              显示名称（可选）
            </label>
            <Input
              id="cb-name"
              value={displayName}
              placeholder="视觉快速小脑"
              onChange={(ev) => setDisplayName(ev.target.value)}
            />
          </div>
        </div>

        {/* Model + Curated presets + Live Discovery */}
        {protocol !== 'action_chunk' && protocol !== 'http_custom' ? (
          <div className="space-y-2">
            <div className="flex items-center justify-between gap-2">
              <label htmlFor="cb-model" className="text-2xs font-medium text-secondary">
                模型{protocolMeta?.requires_model ? '' : '（可选）'}
              </label>
              {protocolMeta?.supports_live_model_discovery ? (
                <button
                  type="button"
                  onClick={() => setDiscoverOpen((prev) => !prev)}
                  className="inline-flex cursor-pointer items-center gap-1 text-2xs font-medium text-accent outline-none hover:opacity-80"
                >
                  <DiscoverIcon className="h-3.5 w-3.5" />
                  <span>{discoverOpen ? '收起目录' : '浏览目录'}</span>
                </button>
              ) : null}
            </div>

            <Input
              id="cb-model"
              value={model}
              placeholder={protocolMeta?.default_model ?? '输入模型标识'}
              onChange={(ev) => setModel(ev.target.value)}
            />

            {/* Quick curated presets */}
            {!discoverOpen && (protocolMeta?.recommended_models.length ?? 0) > 0 ? (
              <div className="flex flex-wrap gap-1.5">
                {protocolMeta?.recommended_models.slice(0, 4).map((preset) => (
                  <button
                    key={preset.id}
                    type="button"
                    onClick={() => {
                      setModel(preset.id);
                      setSupportsVision(preset.supports_vision);
                    }}
                    className={cn(
                      'inline-flex cursor-pointer items-center gap-1 rounded-pill px-2.5 py-0.5 text-2xs transition-colors outline-none',
                      model === preset.id
                        ? 'bg-accent-wash font-medium text-accent'
                        : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    <span>{preset.name}</span>
                    {preset.supports_vision ? <EyeIcon className="h-3 w-3 opacity-75" /> : null}
                  </button>
                ))}
              </div>
            ) : null}

            {/* Live OpenRouter / Gateway model discovery */}
            {discoverOpen && protocolMeta?.supports_live_model_discovery ? (
              <div className="space-y-2 rounded-md bg-wash p-2.5">
                <div className="flex flex-wrap items-center gap-2">
                  <div className="relative min-w-[140px] flex-1">
                    <SearchIcon className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
                    <Input
                      value={discoverQuery}
                      placeholder="搜索模型…"
                      className="h-7 bg-elevated pl-8 text-2xs"
                      onChange={(ev) => setDiscoverQuery(ev.target.value)}
                    />
                  </div>
                  <button
                    type="button"
                    onClick={() => setDiscoverVisionOnly((v) => !v)}
                    className={cn(
                      'inline-flex h-7 cursor-pointer items-center gap-1 rounded-pill px-2.5 text-2xs transition-colors outline-none',
                      discoverVisionOnly
                        ? 'bg-accent-wash font-medium text-accent'
                        : 'bg-elevated text-secondary hover:text-primary',
                    )}
                  >
                    <EyeIcon className="h-3 w-3" />
                    <span>视觉</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setDiscoverFreeOnly((v) => !v)}
                    className={cn(
                      'inline-flex h-7 cursor-pointer items-center rounded-pill px-2.5 text-2xs transition-colors outline-none',
                      discoverFreeOnly
                        ? 'bg-accent-wash font-medium text-accent'
                        : 'bg-elevated text-secondary hover:text-primary',
                    )}
                  >
                    免费
                  </button>
                  <button
                    type="button"
                    aria-label="刷新模型目录"
                    disabled={discoverLoading}
                    onClick={() => void runDiscover(true)}
                    className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-pill bg-elevated text-secondary outline-none hover:text-primary disabled:opacity-45"
                  >
                    <RefreshIcon className={cn('h-3.5 w-3.5', discoverLoading && 'animate-spin')} />
                  </button>
                </div>

                <div className="homie-scroll max-h-44 space-y-1 overflow-y-auto">
                  {discoverLoading ? (
                    <div className="space-y-1.5 p-1">
                      <Skeleton className="h-9 w-full rounded-sm" />
                      <Skeleton className="h-9 w-full rounded-sm" />
                    </div>
                  ) : discoveredModels.length === 0 ? (
                    <p className="py-5 text-center text-2xs text-muted">未匹配到可用模型</p>
                  ) : (
                    discoveredModels.slice(0, 40).map((m) => {
                      const price = formatPricePerMillion(m.prompt_price_per_million_usd);
                      const ctx = formatContextLength(m.context_length);
                      const selected = model === m.id;
                      return (
                        <button
                          key={m.id}
                          type="button"
                          onClick={() => {
                            setModel(m.id);
                            setSupportsVision(m.supports_vision);
                            setDiscoverOpen(false);
                          }}
                          className={cn(
                            'flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm px-2.5 py-1.5 text-left transition-colors outline-none',
                            selected
                              ? 'bg-accent-wash text-primary'
                              : 'bg-elevated hover:bg-wash-hover',
                          )}
                        >
                          <div className="min-w-0">
                            <div className="flex items-center gap-1.5">
                              <span className="truncate text-xs font-medium text-primary">
                                {m.name}
                              </span>
                              {m.supports_vision ? (
                                <EyeIcon className="h-3 w-3 shrink-0 text-accent" />
                              ) : null}
                            </div>
                            <p className="truncate font-mono text-2xs text-muted">{m.id}</p>
                          </div>
                          <div className="flex shrink-0 items-center gap-1.5 font-mono text-2xs text-muted tabular-nums">
                            {ctx ? <span>{ctx}</span> : null}
                            {price ? (
                              <Badge tone={m.is_free ? 'ok' : 'neutral'} className="text-2xs">
                                {price}
                              </Badge>
                            ) : null}
                          </div>
                        </button>
                      );
                    })
                  )}
                </div>
              </div>
            ) : null}
          </div>
        ) : null}

        {/* Endpoint */}
        <div className="space-y-1">
          <label htmlFor="cb-endpoint" className="text-2xs font-medium text-secondary">
            接口地址
          </label>
          <Input
            id="cb-endpoint"
            value={endpoint}
            placeholder={protocolMeta?.default_endpoint ?? 'https://...'}
            onChange={(ev) => setEndpoint(ev.target.value)}
          />
        </div>

        {/* API Key */}
        <div className="space-y-1.5">
          <div className="flex items-center justify-between gap-2">
            <label htmlFor="cb-key" className="text-2xs font-medium text-secondary">
              {envHint}
            </label>
            {isEdit && editing?.has_secret ? (
              <div className="flex items-center gap-1.5 text-2xs text-muted">
                <span>清除已存密钥</span>
                <Switch
                  checked={clearApiKey}
                  label="清除已存密钥"
                  onCheckedChange={(checked) => {
                    setClearApiKey(checked);
                    if (checked) setApiKey('');
                  }}
                />
              </div>
            ) : null}
          </div>
          <Input
            id="cb-key"
            type="password"
            disabled={clearApiKey}
            value={apiKey}
            placeholder={isEdit && editing?.has_secret ? '已加密保存，留空保持不变' : 'sk-...'}
            onChange={(ev) => setApiKey(ev.target.value)}
          />
        </div>

        {/* Collapsible Advanced Options */}
        <div className="rounded-md bg-wash">
          <button
            type="button"
            onClick={() => setAdvancedOpen((prev) => !prev)}
            className="flex w-full cursor-pointer items-center justify-between px-3 py-2 text-xs font-medium text-secondary outline-none hover:text-primary"
          >
            <span>高级选项</span>
            {advancedOpen ? (
              <CaretDownIcon className="h-3.5 w-3.5 text-muted" />
            ) : (
              <CaretRightIcon className="h-3.5 w-3.5 text-muted" />
            )}
          </button>

          {advancedOpen ? (
            <div className="space-y-3 border-t border-hairline px-3 py-3">
              {/* Supported Action Modes */}
              <div className="space-y-1.5">
                <span className="block text-2xs text-muted">支持动作模式</span>
                <div className="flex flex-wrap gap-1.5">
                  {ALL_ACTION_MODES.map((mode) => {
                    const active = actionModes.includes(mode);
                    const lockedByProtocol =
                      (protocolMeta?.category === 'decision' && mode !== 'discrete_choice') ||
                      (protocolMeta?.category === 'action_chunk' && mode !== 'action_chunk');
                    return (
                      <button
                        key={mode}
                        type="button"
                        disabled={lockedByProtocol}
                        onClick={() => toggleActionMode(mode)}
                        className={cn(
                          'cursor-pointer rounded-pill px-2.5 py-1 text-2xs transition-colors outline-none disabled:pointer-events-none disabled:opacity-35',
                          active
                            ? 'bg-accent-wash font-medium text-accent'
                            : 'bg-elevated text-secondary hover:text-primary',
                        )}
                      >
                        {ACTION_MODE_LABELS[mode]}
                      </button>
                    );
                  })}
                </div>
              </div>

              <div className="grid grid-cols-2 gap-3">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs text-primary">支持视觉帧</span>
                  <Switch
                    checked={supportsVision}
                    label="支持视觉帧"
                    onCheckedChange={setSupportsVision}
                  />
                </div>
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs text-primary">有状态会话</span>
                  <Switch
                    checked={statefulSession}
                    label="有状态会话"
                    onCheckedChange={setStatefulSession}
                  />
                </div>
              </div>

              <div className="grid grid-cols-2 gap-2.5">
                <div className="space-y-1">
                  <span className="block text-2xs text-muted">熔断兜底小脑</span>
                  <Select
                    value={fallbackId}
                    onValueChange={setFallbackId}
                    options={fallbackOptions}
                    label="熔断兜底小脑"
                    className="w-full bg-elevated"
                  />
                </div>
                <div className="space-y-1">
                  <label htmlFor="cb-timeout" className="text-2xs text-muted">
                    请求超时 (ms)
                  </label>
                  <Input
                    id="cb-timeout"
                    type="number"
                    min={50}
                    max={60000}
                    value={timeoutMs}
                    placeholder="默认 400"
                    className="bg-elevated"
                    onChange={(ev) => setTimeoutMs(ev.target.value)}
                  />
                </div>
              </div>

              <div className="space-y-1">
                <label htmlFor="cb-auth-header" className="text-2xs text-muted">
                  自定义鉴权请求头（可选）
                </label>
                <Input
                  id="cb-auth-header"
                  value={authHeaderName}
                  placeholder={protocolMeta?.default_auth_header ?? 'Authorization'}
                  className="bg-elevated"
                  onChange={(ev) => setAuthHeaderName(ev.target.value)}
                />
              </div>

              {actionModes.includes('action_chunk') ? (
                <div className="space-y-1">
                  <label htmlFor="cb-action-space" className="text-2xs text-muted">
                    连续动作空间 ID
                  </label>
                  <Input
                    id="cb-action-space"
                    value={actionSpaceId}
                    placeholder="arm_7dof_v1"
                    className="bg-elevated"
                    onChange={(ev) => setActionSpaceId(ev.target.value)}
                  />
                </div>
              ) : null}

              {protocol === 'open_ai_chat' ? (
                <div className="grid grid-cols-2 gap-2.5">
                  <div className="space-y-1">
                    <label htmlFor="cb-max-tokens" className="text-2xs text-muted">
                      最大输出 Token
                    </label>
                    <Input
                      id="cb-max-tokens"
                      type="number"
                      min={1}
                      value={maxTokens}
                      placeholder="256"
                      className="bg-elevated"
                      onChange={(ev) => setMaxTokens(ev.target.value)}
                    />
                  </div>
                  <div className="space-y-1">
                    <span className="block text-2xs text-muted">推理强度</span>
                    <Select
                      value={reasoningEffort}
                      onValueChange={setReasoningEffort}
                      options={effortOptions}
                      label="推理强度"
                      className="w-full bg-elevated"
                    />
                  </div>
                </div>
              ) : null}
            </div>
          ) : null}
        </div>
      </div>
    </Dialog>
  );
}

function formatHintHost(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}
