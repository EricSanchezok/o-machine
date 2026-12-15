import { useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import {
  CaretDownIcon,
  CaretRightIcon,
  CloseIcon,
  CopyIcon,
  KeyIcon,
  PlusIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  InlineConfirm,
  Input,
  SectionGroup,
  SegmentedTabs,
  Select,
  type SelectOption,
  Switch,
  Textarea,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  type BodySummary,
  type BodyTokenCreateResponse,
  type BodyTransportSpec,
  CEREBELLUM_BRAIN_ONLY,
  CEREBELLUM_FOLLOW_DEFAULT,
  type CerebellumSummary,
  type EmbodiedStatusReport,
  formatWsUrl,
  type RemoveResponse,
  resolveBodyCerebellumSelectValue,
  resolveCerebellumDisplayName,
} from '@/features/extensions/views/embodied/types';

export interface BodyEnvRowDraft {
  id: string;
  key: string;
  value: string;
}

export interface BodyConfigDraft {
  displayName: string;
  transportKind: BodyTransportSpec['kind'];
  stdioCommand: string;
  stdioArgsText: string;
  stdioCwd: string;
  stdioEnvRows: BodyEnvRowDraft[];
  forwardWsUrl: string;
  cerebellumBinding: string;
  forceRequireSafetyUnlock: boolean;
  maxRateHz: string;
  switchMargin: string;
  minCommitMs: string;
  pendingSecrets: Record<string, string>;
  unsetSecrets: string[];
}

let envRowSeq = 0;
function nextEnvRowId(): string {
  envRowSeq += 1;
  return `env_${envRowSeq}`;
}

export function hydrateBodyConfigDraft(body: BodySummary): BodyConfigDraft {
  const { spec } = body;
  const stdio = spec.transport.kind === 'stdio' ? spec.transport : null;
  const forward = spec.transport.kind === 'forward_ws' ? spec.transport : null;

  return {
    displayName: spec.display_name ?? '',
    transportKind: spec.transport.kind,
    stdioCommand: stdio?.command ?? '',
    stdioArgsText: (stdio?.args ?? []).join('\n'),
    stdioCwd: stdio?.cwd ?? '',
    stdioEnvRows: Object.entries(stdio?.env ?? {}).map(([key, value]) => ({
      id: nextEnvRowId(),
      key,
      value,
    })),
    forwardWsUrl: forward?.url ?? '',
    cerebellumBinding: resolveBodyCerebellumSelectValue(spec),
    forceRequireSafetyUnlock: spec.force_require_safety_unlock,
    maxRateHz:
      spec.max_rate_hz_override !== null && spec.max_rate_hz_override !== undefined
        ? String(spec.max_rate_hz_override)
        : '',
    switchMargin:
      spec.hysteresis_override?.switch_margin !== null &&
      spec.hysteresis_override?.switch_margin !== undefined
        ? String(spec.hysteresis_override.switch_margin)
        : '',
    minCommitMs:
      spec.hysteresis_override?.min_commit_ms !== null &&
      spec.hysteresis_override?.min_commit_ms !== undefined
        ? String(spec.hysteresis_override.min_commit_ms)
        : '',
    pendingSecrets: {},
    unsetSecrets: [],
  };
}

export function buildBodyPatchPayload(
  original: BodySummary,
  draft: BodyConfigDraft,
): Record<string, unknown> {
  const payload: Record<string, unknown> = { body_id: original.spec.id };

  const origName = original.spec.display_name ?? '';
  const nextName = draft.displayName.trim();
  if (nextName !== origName) {
    payload.display_name = nextName.length > 0 ? nextName : null;
  }

  // Build target transport and include only when changed
  let nextTransport: BodyTransportSpec;
  if (draft.transportKind === 'reverse_ws') {
    nextTransport = { kind: 'reverse_ws' };
  } else if (draft.transportKind === 'forward_ws') {
    nextTransport = { kind: 'forward_ws', url: draft.forwardWsUrl.trim() };
  } else {
    const args = draft.stdioArgsText
      .split('\n')
      .map((line) => line.trim())
      .filter((line) => line.length > 0);
    const env: Record<string, string> = {};
    for (const row of draft.stdioEnvRows) {
      const k = row.key.trim();
      if (k.length > 0) env[k] = row.value;
    }
    const cwd = draft.stdioCwd.trim();
    nextTransport = {
      kind: 'stdio',
      command: draft.stdioCommand.trim(),
      ...(args.length > 0 ? { args } : {}),
      ...(cwd.length > 0 ? { cwd } : {}),
      ...(Object.keys(env).length > 0 ? { env } : {}),
    };
  }
  if (JSON.stringify(nextTransport) !== JSON.stringify(original.spec.transport)) {
    payload.transport = nextTransport;
  }

  // Write-only stdio Vault secrets (strictly valid only when target transport is `stdio`)
  if (draft.transportKind === 'stdio') {
    if (Object.keys(draft.pendingSecrets).length > 0) {
      payload.secret_env = draft.pendingSecrets;
    }
    if (draft.unsetSecrets.length > 0) {
      payload.unset_secret_env = draft.unsetSecrets;
    }
  }

  // Cerebellum binding
  const origBinding = resolveBodyCerebellumSelectValue(original.spec);
  if (draft.cerebellumBinding !== origBinding) {
    if (draft.cerebellumBinding === CEREBELLUM_FOLLOW_DEFAULT) {
      payload.default_cerebellum_id = null;
      payload.cerebellum_disabled = false;
    } else if (draft.cerebellumBinding === CEREBELLUM_BRAIN_ONLY) {
      payload.default_cerebellum_id = null;
      payload.cerebellum_disabled = true;
    } else {
      payload.default_cerebellum_id = draft.cerebellumBinding;
      payload.cerebellum_disabled = false;
    }
  }

  if (draft.forceRequireSafetyUnlock !== original.spec.force_require_safety_unlock) {
    payload.force_require_safety_unlock = draft.forceRequireSafetyUnlock;
  }

  // Max rate Hz override
  const origRate =
    original.spec.max_rate_hz_override !== null && original.spec.max_rate_hz_override !== undefined
      ? String(original.spec.max_rate_hz_override)
      : '';
  if (draft.maxRateHz.trim() !== origRate) {
    const trimmed = draft.maxRateHz.trim();
    if (!trimmed) {
      payload.max_rate_hz_override = null;
    } else {
      const parsed = Number.parseInt(trimmed, 10);
      if (!Number.isNaN(parsed) && parsed > 0) {
        payload.max_rate_hz_override = parsed;
      }
    }
  }

  // Hysteresis override
  const origMargin =
    original.spec.hysteresis_override?.switch_margin !== null &&
    original.spec.hysteresis_override?.switch_margin !== undefined
      ? String(original.spec.hysteresis_override.switch_margin)
      : '';
  const origCommit =
    original.spec.hysteresis_override?.min_commit_ms !== null &&
    original.spec.hysteresis_override?.min_commit_ms !== undefined
      ? String(original.spec.hysteresis_override.min_commit_ms)
      : '';
  if (draft.switchMargin.trim() !== origMargin || draft.minCommitMs.trim() !== origCommit) {
    const mTrim = draft.switchMargin.trim();
    const cTrim = draft.minCommitMs.trim();
    if (!mTrim && !cTrim) {
      payload.hysteresis_override = null;
    } else {
      const nextHint: { switch_margin?: number; min_commit_ms?: number } = {};
      if (mTrim) {
        const parsed = Number.parseFloat(mTrim);
        if (!Number.isNaN(parsed)) nextHint.switch_margin = parsed;
      }
      if (cTrim) {
        const parsed = Number.parseInt(cTrim, 10);
        if (!Number.isNaN(parsed)) nextHint.min_commit_ms = parsed;
      }
      payload.hysteresis_override = nextHint;
    }
  }

  return payload;
}

export interface EmbodiedBodyConfigTabProps {
  namespace: string;
  status: EmbodiedStatusReport | null;
  body: BodySummary;
  cerebellums: CerebellumSummary[];
  draft: BodyConfigDraft;
  onChangeDraft: (updater: (prev: BodyConfigDraft) => BodyConfigDraft) => void;
  onMutated: () => void;
}

export function EmbodiedBodyConfigTab({
  namespace,
  status,
  body,
  cerebellums,
  draft,
  onChangeDraft,
  onMutated,
}: EmbodiedBodyConfigTabProps) {
  const [tokenBusy, setTokenBusy] = useState(false);
  const [mintedToken, setMintedToken] = useState<BodyTokenCreateResponse | null>(null);
  const [advancedOpen, setAdvancedOpen] = useState(
    body.spec.force_require_safety_unlock ||
      body.spec.max_rate_hz_override != null ||
      body.spec.hysteresis_override != null,
  );
  const [newSecretKey, setNewSecretKey] = useState('');
  const [newSecretVal, setNewSecretVal] = useState('');

  const wsUrl = mintedToken?.ws_url ?? formatWsUrl(status?.ws_listen_addr);

  const cerebellumOptions = useMemo<SelectOption[]>(
    () => [
      { value: CEREBELLUM_FOLLOW_DEFAULT, label: '跟随模式默认' },
      ...cerebellums.map((c) => ({
        value: c.spec.id,
        label: resolveCerebellumDisplayName(c),
        description: c.spec.model ?? undefined,
      })),
      { value: CEREBELLUM_BRAIN_ONLY, label: '仅大脑模式' },
    ],
    [cerebellums],
  );

  async function handleMintToken() {
    setTokenBusy(true);
    try {
      const res = await callExtensionJson<BodyTokenCreateResponse>(namespace, 'body.token_create', {
        body_id: body.spec.id,
      });
      setMintedToken(res);
      toast.success('已生成新连接 Token，仅展示一次');
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setTokenBusy(false);
    }
  }

  async function handleRevokeToken() {
    setTokenBusy(true);
    try {
      await callExtensionJson<RemoveResponse>(namespace, 'body.token_revoke', {
        body_id: body.spec.id,
      });
      setMintedToken(null);
      toast.success('已吊销连接 Token');
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setTokenBusy(false);
    }
  }

  async function copyText(text: string, label: string) {
    try {
      await navigator.clipboard.writeText(text);
      toast.success(`已复制${label}`);
    } catch {
      toast.error('复制失败');
    }
  }

  function handleAddPendingSecret() {
    const k = newSecretKey.trim();
    const v = newSecretVal;
    if (!k || !v) return;
    onChangeDraft((prev) => ({
      ...prev,
      pendingSecrets: { ...prev.pendingSecrets, [k]: v },
      unsetSecrets: prev.unsetSecrets.filter((item) => item !== k),
    }));
    setNewSecretKey('');
    setNewSecretVal('');
  }

  const storedSecretKeys = (body.secret_env_keys ?? []).filter(
    (k) => !draft.unsetSecrets.includes(k) && !(k in draft.pendingSecrets),
  );
  const pendingSecretKeys = Object.keys(draft.pendingSecrets);

  return (
    <div className="space-y-4">
      {/* Basic Identity & Cerebellum */}
      <SectionGroup title="基础信息">
        <div className="space-y-3 p-4">
          <div className="space-y-1">
            <label htmlFor="body-cfg-name" className="text-2xs font-medium text-secondary">
              显示名称
            </label>
            <Input
              id="body-cfg-name"
              value={draft.displayName}
              placeholder={body.spec.id}
              onChange={(ev) =>
                onChangeDraft((prev) => ({ ...prev, displayName: ev.target.value }))
              }
            />
          </div>

          <div className="space-y-1">
            <span className="block text-2xs font-medium text-secondary">默认小脑</span>
            <Select
              value={draft.cerebellumBinding}
              onValueChange={(next) =>
                onChangeDraft((prev) => ({ ...prev, cerebellumBinding: next }))
              }
              options={cerebellumOptions}
              label="默认小脑"
              className="w-full"
            />
          </div>
        </div>
      </SectionGroup>

      {/* Transport & Credentials */}
      <SectionGroup title="连接与凭证">
        <div className="space-y-3.5 p-4">
          <SegmentedTabs
            value={draft.transportKind}
            onValueChange={(next) => {
              if (next !== 'stdio') {
                setNewSecretKey('');
                setNewSecretVal('');
              }
              onChangeDraft((prev) => ({
                ...prev,
                transportKind: next,
                ...(next !== 'stdio' ? { pendingSecrets: {}, unsetSecrets: [] } : {}),
              }));
            }}
            options={[
              { value: 'reverse_ws', label: '反向 WS' },
              { value: 'stdio', label: '本地子进程' },
              { value: 'forward_ws', label: '正向 WS' },
            ]}
          />

          {draft.transportKind === 'reverse_ws' ? (
            <div className="space-y-3">
              {wsUrl ? (
                <div className="flex items-center justify-between gap-2 rounded-sm bg-wash px-3 py-2 text-2xs">
                  <span className="truncate font-mono text-secondary">{wsUrl}</span>
                  <button
                    type="button"
                    onClick={() => void copyText(wsUrl, '接入地址')}
                    className="inline-flex shrink-0 cursor-pointer items-center gap-1 text-accent outline-none hover:opacity-80"
                  >
                    <CopyIcon className="h-3 w-3" />
                    <span>复制</span>
                  </button>
                </div>
              ) : null}

              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2 text-xs">
                  <KeyIcon className="h-3.5 w-3.5 text-muted" />
                  <span className="text-secondary">接入凭证</span>
                  <Badge tone={body.has_token ? 'ok' : 'neutral'} className="text-2xs">
                    {body.has_token ? '已签发' : '未签发'}
                  </Badge>
                </div>
                <div className="flex items-center gap-1.5">
                  <Button
                    size="sm"
                    variant="soft"
                    disabled={tokenBusy}
                    onClick={() => void handleMintToken()}
                  >
                    <span>{body.has_token ? '轮换 Token' : '生成 Token'}</span>
                  </Button>
                  {body.has_token ? (
                    <InlineConfirm
                      resetKey={body.spec.id}
                      confirmLabel="确认吊销"
                      busy={tokenBusy}
                      onConfirm={handleRevokeToken}
                      trigger={(arm) => (
                        <Button size="sm" variant="danger" disabled={tokenBusy} onClick={arm}>
                          吊销
                        </Button>
                      )}
                    />
                  ) : null}
                </div>
              </div>

              {mintedToken ? (
                <div className="space-y-2 rounded-md bg-warn-wash p-3 text-xs">
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-medium text-warn">新 Token（仅显示一次）</span>
                    <button
                      type="button"
                      onClick={() => setMintedToken(null)}
                      aria-label="收起 Token"
                      className="cursor-pointer text-warn/70 outline-none hover:text-warn"
                    >
                      <CloseIcon className="h-3.5 w-3.5" />
                    </button>
                  </div>
                  <div className="flex items-center gap-2 rounded-sm bg-elevated px-2.5 py-1.5">
                    <code className="min-w-0 flex-1 select-all truncate font-mono text-2xs text-primary">
                      {mintedToken.bearer_token}
                    </code>
                    <Button
                      size="sm"
                      variant="primary"
                      onClick={() => void copyText(mintedToken.bearer_token, ' Bearer Token')}
                    >
                      <CopyIcon className="h-3 w-3" />
                      <span>复制</span>
                    </Button>
                  </div>
                </div>
              ) : null}
            </div>
          ) : draft.transportKind === 'forward_ws' ? (
            <div className="space-y-1">
              <label htmlFor="body-cfg-fwd-url" className="text-2xs font-medium text-secondary">
                目标 WebSocket 地址
              </label>
              <Input
                id="body-cfg-fwd-url"
                value={draft.forwardWsUrl}
                placeholder="ws://192.168.1.20:8765/body"
                onChange={(ev) =>
                  onChangeDraft((prev) => ({ ...prev, forwardWsUrl: ev.target.value }))
                }
              />
            </div>
          ) : (
            <div className="space-y-3">
              <div className="space-y-1">
                <label htmlFor="body-cfg-cmd" className="text-2xs font-medium text-secondary">
                  可执行命令
                </label>
                <Input
                  id="body-cfg-cmd"
                  value={draft.stdioCommand}
                  placeholder="python3"
                  onChange={(ev) =>
                    onChangeDraft((prev) => ({ ...prev, stdioCommand: ev.target.value }))
                  }
                />
              </div>
              <div className="space-y-1">
                <label htmlFor="body-cfg-args" className="text-2xs font-medium text-secondary">
                  启动参数（每行一项）
                </label>
                <Textarea
                  id="body-cfg-args"
                  rows={Math.max(3, Math.min(6, draft.stdioArgsText.split('\n').length))}
                  value={draft.stdioArgsText}
                  placeholder={'-m\nminecraft_body_adapter'}
                  onChange={(ev) =>
                    onChangeDraft((prev) => ({ ...prev, stdioArgsText: ev.target.value }))
                  }
                />
              </div>
              <div className="space-y-1">
                <label htmlFor="body-cfg-cwd" className="text-2xs font-medium text-secondary">
                  工作目录（可选）
                </label>
                <Input
                  id="body-cfg-cwd"
                  value={draft.stdioCwd}
                  placeholder="/path/to/adapter"
                  onChange={(ev) =>
                    onChangeDraft((prev) => ({ ...prev, stdioCwd: ev.target.value }))
                  }
                />
              </div>

              {/* Plain Env */}
              <div className="space-y-1.5">
                <div className="flex items-center justify-between">
                  <span className="text-2xs font-medium text-secondary">普通环境变量</span>
                  <button
                    type="button"
                    onClick={() =>
                      onChangeDraft((prev) => ({
                        ...prev,
                        stdioEnvRows: [
                          ...prev.stdioEnvRows,
                          { id: nextEnvRowId(), key: '', value: '' },
                        ],
                      }))
                    }
                    className="inline-flex cursor-pointer items-center gap-1 text-2xs text-accent outline-none hover:opacity-80"
                  >
                    <PlusIcon className="h-3 w-3" />
                    <span>新增</span>
                  </button>
                </div>
                {draft.stdioEnvRows.map((row) => (
                  <div key={row.id} className="flex items-center gap-1.5">
                    <Input
                      value={row.key}
                      placeholder="KEY"
                      className="w-2/5 font-mono text-2xs"
                      onChange={(ev) =>
                        onChangeDraft((prev) => ({
                          ...prev,
                          stdioEnvRows: prev.stdioEnvRows.map((item) =>
                            item.id === row.id ? { ...item, key: ev.target.value } : item,
                          ),
                        }))
                      }
                    />
                    <Input
                      value={row.value}
                      placeholder="VALUE"
                      className="flex-1 font-mono text-2xs"
                      onChange={(ev) =>
                        onChangeDraft((prev) => ({
                          ...prev,
                          stdioEnvRows: prev.stdioEnvRows.map((item) =>
                            item.id === row.id ? { ...item, value: ev.target.value } : item,
                          ),
                        }))
                      }
                    />
                    <button
                      type="button"
                      aria-label="删除变量"
                      onClick={() =>
                        onChangeDraft((prev) => ({
                          ...prev,
                          stdioEnvRows: prev.stdioEnvRows.filter((item) => item.id !== row.id),
                        }))
                      }
                      className="cursor-pointer p-1 text-muted outline-none hover:text-err"
                    >
                      <CloseIcon className="h-3.5 w-3.5" />
                    </button>
                  </div>
                ))}
              </div>

              {/* Vault encrypted secret_env */}
              <div className="space-y-2 border-t border-hairline pt-3">
                <span className="block text-2xs font-medium text-secondary">
                  加密环境变量（仅写入 Vault，不回显明文）
                </span>
                {storedSecretKeys.length > 0 || pendingSecretKeys.length > 0 ? (
                  <div className="flex flex-wrap gap-1.5">
                    {storedSecretKeys.map((key) => (
                      <span
                        key={key}
                        className="inline-flex items-center gap-1 rounded-pill bg-wash px-2.5 py-0.5 font-mono text-2xs text-secondary"
                      >
                        <KeyIcon className="h-3 w-3 text-muted" />
                        <span>{key}</span>
                        <button
                          type="button"
                          aria-label={`删除密钥 ${key}`}
                          onClick={() =>
                            onChangeDraft((prev) => ({
                              ...prev,
                              unsetSecrets: [...prev.unsetSecrets, key],
                            }))
                          }
                          className="cursor-pointer text-muted outline-none hover:text-err"
                        >
                          <CloseIcon className="h-3 w-3" />
                        </button>
                      </span>
                    ))}
                    {pendingSecretKeys.map((key) => (
                      <span
                        key={`pending-${key}`}
                        className="inline-flex items-center gap-1 rounded-pill bg-accent-wash px-2.5 py-0.5 font-mono text-2xs text-accent"
                      >
                        <KeyIcon className="h-3 w-3" />
                        <span>{key} · 待保存</span>
                        <button
                          type="button"
                          aria-label={`撤销新增密钥 ${key}`}
                          onClick={() =>
                            onChangeDraft((prev) => {
                              const next = { ...prev.pendingSecrets };
                              delete next[key];
                              return { ...prev, pendingSecrets: next };
                            })
                          }
                          className="cursor-pointer outline-none hover:opacity-75"
                        >
                          <CloseIcon className="h-3 w-3" />
                        </button>
                      </span>
                    ))}
                  </div>
                ) : null}

                <div className="flex items-center gap-1.5">
                  <Input
                    value={newSecretKey}
                    placeholder="变量名"
                    className="w-2/5 font-mono text-2xs"
                    onChange={(ev) => setNewSecretKey(ev.target.value)}
                  />
                  <Input
                    type="password"
                    value={newSecretVal}
                    placeholder="密钥值"
                    className="flex-1 text-2xs"
                    onChange={(ev) => setNewSecretVal(ev.target.value)}
                  />
                  <Button
                    size="sm"
                    variant="soft"
                    disabled={!newSecretKey.trim() || !newSecretVal}
                    onClick={handleAddPendingSecret}
                  >
                    添加
                  </Button>
                </div>
              </div>
            </div>
          )}
        </div>
      </SectionGroup>

      {/* Collapsible Advanced Overrides */}
      <div className="homie-row-luminous overflow-hidden rounded-lg">
        <button
          type="button"
          onClick={() => setAdvancedOpen((prev) => !prev)}
          className="flex w-full cursor-pointer items-center justify-between px-4 py-2.5 text-xs font-medium text-secondary transition-colors outline-none hover:bg-wash"
        >
          <span>高级调优与安全覆盖</span>
          {advancedOpen ? (
            <CaretDownIcon className="h-3.5 w-3.5 text-muted" />
          ) : (
            <CaretRightIcon className="h-3.5 w-3.5 text-muted" />
          )}
        </button>

        {advancedOpen ? (
          <div className="space-y-3 border-t border-hairline px-4 py-3.5">
            <div className="flex items-center justify-between gap-3">
              <span className="text-xs text-primary">强制接入后需人工安全解锁</span>
              <Switch
                checked={draft.forceRequireSafetyUnlock}
                label="强制接入后需人工安全解锁"
                onCheckedChange={(checked) =>
                  onChangeDraft((prev) => ({ ...prev, forceRequireSafetyUnlock: checked }))
                }
              />
            </div>

            <div className="grid grid-cols-3 gap-2">
              <div className="space-y-1">
                <label htmlFor="body-cfg-rate" className="text-2xs text-muted">
                  频率上限 (Hz)
                </label>
                <Input
                  id="body-cfg-rate"
                  type="number"
                  min={1}
                  max={60}
                  value={draft.maxRateHz}
                  placeholder={`默认 ${status?.default_max_rate_hz ?? 10}`}
                  onChange={(ev) =>
                    onChangeDraft((prev) => ({ ...prev, maxRateHz: ev.target.value }))
                  }
                />
              </div>
              <div className="space-y-1">
                <label htmlFor="body-cfg-margin" className="text-2xs text-muted">
                  迟滞阈值
                </label>
                <Input
                  id="body-cfg-margin"
                  type="number"
                  step={0.05}
                  min={0}
                  max={1}
                  value={draft.switchMargin}
                  placeholder="默认"
                  onChange={(ev) =>
                    onChangeDraft((prev) => ({ ...prev, switchMargin: ev.target.value }))
                  }
                />
              </div>
              <div className="space-y-1">
                <label htmlFor="body-cfg-commit" className="text-2xs text-muted">
                  最小保持 (ms)
                </label>
                <Input
                  id="body-cfg-commit"
                  type="number"
                  min={0}
                  max={60000}
                  value={draft.minCommitMs}
                  placeholder="默认"
                  onChange={(ev) =>
                    onChangeDraft((prev) => ({ ...prev, minCommitMs: ev.target.value }))
                  }
                />
              </div>
            </div>
          </div>
        ) : null}
      </div>
    </div>
  );
}
