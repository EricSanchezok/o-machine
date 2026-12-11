import { type FormEvent, useEffect, useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { cn } from '@/design/cn';
import {
  CaretDownIcon,
  CaretRightIcon,
  LockIcon,
  LockOpenIcon,
  PlusIcon,
  TrashIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  IconButton,
  Input,
  SegmentedTabs,
  Select,
  Switch,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  deriveNameFromCommand,
  deriveNameFromUrl,
  isSensitiveKey,
  isValidMcpServerName,
  parseQuickAddInput,
  splitShellArgs,
  usesEnvPlaceholder,
} from '@/features/extensions/views/mcp/parseQuickAdd';
import {
  type AgentExposure,
  hasSecretUpdate,
  MCP_EXPOSURE_LABELS,
  MCP_PIN_POLICY_LABELS,
  type McpPinPolicy,
  type McpPutResult,
  type McpSecretUpdate,
  type McpServerSpec,
} from '@/features/extensions/views/mcp/types';

export interface McpAddDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  namespace: string | null;
  existingNames: readonly string[];
  onSaved: (createdNeedsAuth?: string) => void;
}

type AddMode = 'paste' | 'manual';

interface KeyValueDraft {
  id: string;
  key: string;
  value: string;
  secret: boolean;
  secretTouched: boolean;
}

function makeEmptyRow(): KeyValueDraft {
  return {
    id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
    key: '',
    value: '',
    secret: false,
    secretTouched: false,
  };
}

function formatTransportPreview(spec: McpServerSpec): string {
  if (spec.transport.kind === 'http') return spec.transport.url;
  const args = spec.transport.args ?? [];
  return args.length > 0 ? `${spec.transport.command} ${args.join(' ')}` : spec.transport.command;
}

/**
 * Zero-friction MCP server creation modal:
 * - Default tab (`快速粘贴`): drop `mcpServers` JSON, HTTP URL, or single-line command with live
 *   preview and automatic `0600` secret-vault classification.
 * - Secondary tab (`手动填写`): 3 core fields + collapsed advanced settings.
 */
export function McpAddDialog({
  open,
  onOpenChange,
  namespace,
  existingNames,
  onSaved,
}: McpAddDialogProps) {
  const [mode, setMode] = useState<AddMode>('paste');
  const [submitting, setSubmitting] = useState(false);

  // Paste mode state
  const [rawPaste, setRawPaste] = useState('');
  const [nameOverrides, setNameOverrides] = useState<Record<number, string>>({});

  // Manual mode state
  const [manualName, setManualName] = useState('');
  const [manualNameTouched, setManualNameTouched] = useState(false);
  const [manualTarget, setManualTarget] = useState('');
  const [kvRows, setKvRows] = useState<KeyValueDraft[]>([]);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [exposure, setExposure] = useState<AgentExposure>('bot');
  const [pinPolicy, setPinPolicy] = useState<McpPinPolicy>('warn');
  const [mountSkills, setMountSkills] = useState(true);
  const [timeoutSecs, setTimeoutSecs] = useState('');
  const [cwd, setCwd] = useState('');
  const [oauthClientId, setOauthClientId] = useState('');
  const [oauthClientSecret, setOauthClientSecret] = useState('');
  const [allowPrivateOauth, setAllowPrivateOauth] = useState(false);

  useEffect(() => {
    if (!open) return;
    setMode('paste');
    setSubmitting(false);
    setRawPaste('');
    setNameOverrides({});
    setManualName('');
    setManualNameTouched(false);
    setManualTarget('');
    setKvRows([]);
    setShowAdvanced(false);
    setExposure('bot');
    setPinPolicy('warn');
    setMountSkills(true);
    setTimeoutSecs('');
    setCwd('');
    setOauthClientId('');
    setOauthClientSecret('');
    setAllowPrivateOauth(false);
  }, [open]);

  const existingSet = useMemo(() => new Set(existingNames), [existingNames]);
  const parsed = useMemo(() => parseQuickAddInput(rawPaste), [rawPaste]);

  const pasteItems = useMemo(() => {
    if (!parsed.ok) return [];
    return parsed.items.map((item, idx) => ({
      ...item,
      resolvedName: (nameOverrides[idx] ?? item.spec.name).trim(),
    }));
  }, [nameOverrides, parsed]);

  const pasteCanSubmit =
    parsed.ok &&
    pasteItems.length > 0 &&
    pasteItems.every((item) => isValidMcpServerName(item.resolvedName));

  const trimmedTarget = manualTarget.trim();
  const manualKind: 'http' | 'stdio' = /^https?:\/\//i.test(trimmedTarget) ? 'http' : 'stdio';

  function handleTargetChange(nextTarget: string) {
    setManualTarget(nextTarget);
    if (!manualNameTouched) {
      const t = nextTarget.trim();
      if (!t) {
        setManualName('');
      } else if (/^https?:\/\//i.test(t)) {
        setManualName(deriveNameFromUrl(t));
      } else {
        const tokens = splitShellArgs(t);
        if (tokens[0]) {
          setManualName(deriveNameFromCommand(tokens[0], tokens.slice(1)));
        }
      }
    }
  }

  function updateKvRow(id: string, patch: Partial<KeyValueDraft>) {
    setKvRows((prev) =>
      prev.map((row) => {
        if (row.id !== id) return row;
        const next = { ...row, ...patch };
        if (!next.secretTouched && (patch.key !== undefined || patch.value !== undefined)) {
          next.secret = isSensitiveKey(next.key) && !usesEnvPlaceholder(next.value);
        }
        return next;
      }),
    );
  }

  const manualTrimmedName = manualName.trim();
  const manualCanSubmit = isValidMcpServerName(manualTrimmedName) && trimmedTarget.length > 0;

  async function submitPaste() {
    if (!namespace || !pasteCanSubmit || submitting) return;
    setSubmitting(true);
    try {
      let needsAuthServer: string | undefined;
      for (const item of pasteItems) {
        const spec: McpServerSpec = { ...item.spec, name: item.resolvedName };
        const payload: Record<string, unknown> = { spec };
        if (hasSecretUpdate(item.secrets)) {
          payload.secrets = item.secrets;
        }
        const res = await callExtensionJson<McpPutResult>(namespace, 'put', payload);
        if (!needsAuthServer && res.server.state === 'needs_auth') {
          needsAuthServer = res.server.name;
        }
      }
      toast.success(
        pasteItems.length === 1
          ? `已添加 ${pasteItems[0]?.resolvedName ?? ''}`
          : `已导入 ${pasteItems.length} 个 MCP 服务`,
      );
      onSaved(needsAuthServer);
      onOpenChange(false);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSubmitting(false);
    }
  }

  async function submitManual() {
    if (!namespace || !manualCanSubmit || submitting) return;
    setSubmitting(true);
    try {
      const plainMap: Record<string, string> = {};
      const secretMap: Record<string, string> = {};
      for (const row of kvRows) {
        const k = row.key.trim();
        if (!k) continue;
        if (row.secret) {
          secretMap[k] = row.value;
        } else {
          plainMap[k] = row.value;
        }
      }

      const secrets: McpSecretUpdate = {};
      const parsedTimeout = Number.parseInt(timeoutSecs.trim(), 10);
      const validTimeout =
        Number.isFinite(parsedTimeout) && parsedTimeout > 0 ? parsedTimeout : null;

      let spec: McpServerSpec;
      if (manualKind === 'http') {
        if (Object.keys(secretMap).length > 0) secrets.secret_headers = secretMap;
        if (oauthClientSecret.trim()) secrets.oauth_client_secret = oauthClientSecret.trim();
        spec = {
          name: manualTrimmedName,
          enabled: true,
          transport: {
            kind: 'http',
            url: trimmedTarget,
            headers: plainMap,
            oauth: oauthClientId.trim()
              ? { client_id: oauthClientId.trim(), scopes: [], allow_missing_issuer: false }
              : null,
            allow_private_oauth_addresses: allowPrivateOauth,
          },
          exposure,
          mount_skills: mountSkills,
          pin_policy: pinPolicy,
          request_timeout_secs: validTimeout,
        };
      } else {
        const tokens = splitShellArgs(trimmedTarget);
        const command = tokens[0] ?? '';
        const args = tokens.slice(1);
        if (!command) {
          toast.error('请输入有效的启动命令');
          setSubmitting(false);
          return;
        }
        if (Object.keys(secretMap).length > 0) secrets.secret_env = secretMap;
        spec = {
          name: manualTrimmedName,
          enabled: true,
          transport: {
            kind: 'stdio',
            command,
            args,
            cwd: cwd.trim() || null,
            env: plainMap,
          },
          exposure,
          mount_skills: mountSkills,
          pin_policy: pinPolicy,
          request_timeout_secs: validTimeout,
        };
      }

      const payload: Record<string, unknown> = { spec };
      if (hasSecretUpdate(secrets)) payload.secrets = secrets;
      const res = await callExtensionJson<McpPutResult>(namespace, 'put', payload);
      toast.success(res.created ? `已添加 ${res.server.name}` : `已更新 ${res.server.name}`);
      onSaved(res.server.state === 'needs_auth' ? res.server.name : undefined);
      onOpenChange(false);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSubmitting(false);
    }
  }

  function handleFormSubmit(ev: FormEvent) {
    ev.preventDefault();
    if (mode === 'paste') {
      void submitPaste();
    } else {
      void submitManual();
    }
  }

  const canSubmit = mode === 'paste' ? pasteCanSubmit : manualCanSubmit;
  const submitLabel =
    mode === 'paste' && pasteItems.length > 1 ? `导入 ${pasteItems.length} 个服务` : '添加';

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="添加 MCP 服务"
      className="w-[min(540px,calc(100%-32px))]"
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            variant="primary"
            size="sm"
            disabled={!canSubmit || submitting}
            onClick={() => void (mode === 'paste' ? submitPaste() : submitManual())}
          >
            {submitting ? '保存中…' : submitLabel}
          </Button>
        </>
      }
    >
      <form onSubmit={handleFormSubmit} className="space-y-4">
        <SegmentedTabs
          value={mode}
          onValueChange={setMode}
          options={[
            { value: 'paste', label: '快速粘贴' },
            { value: 'manual', label: '手动填写' },
          ]}
        />

        {mode === 'paste' ? (
          <div className="space-y-3">
            <textarea
              rows={6}
              value={rawPaste}
              onChange={(ev) => {
                setRawPaste(ev.target.value);
                setNameOverrides({});
              }}
              placeholder={
                '粘贴 mcpServers JSON、HTTP 地址或单行命令\n\n例如：\nhttps://mcp.linear.app/mcp\nnpx -y @modelcontextprotocol/server-github\n{ "mcpServers": { ... } }'
              }
              spellCheck={false}
              className="w-full resize-y rounded-md bg-wash px-3.5 py-2.5 font-mono text-xs leading-relaxed text-primary placeholder:text-muted outline-none transition-colors hover:bg-wash-hover"
            />

            {!parsed.ok && parsed.error ? (
              <p className="text-xs text-warn">{parsed.error}</p>
            ) : null}

            {parsed.ok && pasteItems.length > 0 ? (
              <div className="space-y-2">
                {pasteItems.map((item, idx) => {
                  const nameValid = isValidMcpServerName(item.resolvedName);
                  const willOverwrite = existingSet.has(item.resolvedName);
                  const previewTarget = formatTransportPreview(item.spec);
                  return (
                    <div
                      key={`${item.spec.name}:${previewTarget}`}
                      className="homie-row-luminous space-y-2 rounded-md px-3.5 py-2.5"
                    >
                      <div className="flex items-center gap-2">
                        <Input
                          value={nameOverrides[idx] ?? item.spec.name}
                          onChange={(ev) =>
                            setNameOverrides((prev) => ({ ...prev, [idx]: ev.target.value }))
                          }
                          aria-label="服务名称"
                          className="h-7 w-40 px-2.5 font-mono text-xs"
                        />
                        <Badge tone="neutral" className="font-mono text-2xs uppercase">
                          {item.spec.transport.kind}
                        </Badge>
                        {willOverwrite ? (
                          <Badge tone="warn" className="text-2xs">
                            覆盖同名
                          </Badge>
                        ) : null}
                        {!nameValid ? (
                          <span className="text-2xs text-err">仅支持字母、数字、- 和 _</span>
                        ) : null}
                      </div>

                      <p className="truncate font-mono text-2xs text-secondary">
                        {formatTransportPreview(item.spec)}
                      </p>

                      {item.secretKeys.length > 0 || item.plainKeys.length > 0 ? (
                        <div className="flex flex-wrap items-center gap-1.5">
                          {item.secretKeys.map((key) => (
                            <Badge key={key} tone="ok" className="font-mono text-2xs">
                              <LockIcon className="h-3 w-3" />
                              <span>{key}</span>
                            </Badge>
                          ))}
                          {item.plainKeys.map((key) => (
                            <Badge key={key} tone="neutral" className="font-mono text-2xs">
                              {key}
                            </Badge>
                          ))}
                        </div>
                      ) : null}
                    </div>
                  );
                })}
              </div>
            ) : null}
          </div>
        ) : (
          <div className="space-y-3.5">
            <div className="space-y-1.5">
              <div className="flex items-center justify-between">
                <label htmlFor="mcp-manual-target" className="text-xs font-medium text-secondary">
                  地址或启动命令
                </label>
                {trimmedTarget ? (
                  <Badge tone="neutral" className="font-mono text-2xs uppercase">
                    {manualKind === 'http' ? 'HTTP' : 'STDIO'}
                  </Badge>
                ) : null}
              </div>
              <Input
                id="mcp-manual-target"
                value={manualTarget}
                onChange={(ev) => handleTargetChange(ev.target.value)}
                placeholder="https://mcp.linear.app/mcp 或 npx -y @modelcontextprotocol/server-github"
                className="font-mono text-xs"
              />
            </div>

            <div className="space-y-1.5">
              <div className="flex items-center justify-between">
                <label htmlFor="mcp-manual-name" className="text-xs font-medium text-secondary">
                  服务名称
                </label>
                {manualTrimmedName && !isValidMcpServerName(manualTrimmedName) ? (
                  <span className="text-2xs text-err">仅支持字母、数字、- 和 _</span>
                ) : manualTrimmedName && existingSet.has(manualTrimmedName) ? (
                  <span className="text-2xs text-warn">将覆盖已有服务</span>
                ) : null}
              </div>
              <Input
                id="mcp-manual-name"
                value={manualName}
                onChange={(ev) => {
                  setManualName(ev.target.value);
                  setManualNameTouched(true);
                }}
                placeholder="例如 github / linear / figma"
                className="font-mono text-xs"
              />
            </div>

            <div className="space-y-2">
              <div className="flex items-center justify-between">
                <span className="text-xs font-medium text-secondary">
                  {manualKind === 'http' ? '请求头' : '环境变量'}
                </span>
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  onClick={() => setKvRows((prev) => [...prev, makeEmptyRow()])}
                >
                  <PlusIcon className="h-3 w-3" />
                  <span>添加</span>
                </Button>
              </div>

              {kvRows.length > 0 ? (
                <div className="space-y-1.5">
                  {kvRows.map((row) => (
                    <div key={row.id} className="flex items-center gap-1.5">
                      <Input
                        value={row.key}
                        onChange={(ev) => updateKvRow(row.id, { key: ev.target.value })}
                        placeholder={manualKind === 'http' ? 'Authorization' : 'GITHUB_TOKEN'}
                        className="w-40 shrink-0 font-mono text-xs"
                      />
                      <Input
                        type={row.secret ? 'password' : 'text'}
                        value={row.value}
                        onChange={(ev) => updateKvRow(row.id, { value: ev.target.value })}
                        placeholder={row.secret ? '加密存入保险库' : '值'}
                        className="min-w-0 flex-1 font-mono text-xs"
                      />
                      <IconButton
                        label={
                          row.secret ? '加密存入保险库（点击切为明文）' : '明文配置（点击切为加密）'
                        }
                        onClick={() =>
                          updateKvRow(row.id, { secret: !row.secret, secretTouched: true })
                        }
                        className={cn(row.secret && 'text-ok')}
                      >
                        {row.secret ? (
                          <LockIcon className="h-3.5 w-3.5" />
                        ) : (
                          <LockOpenIcon className="h-3.5 w-3.5" />
                        )}
                      </IconButton>
                      <IconButton
                        label="移除"
                        onClick={() =>
                          setKvRows((prev) => prev.filter((item) => item.id !== row.id))
                        }
                      >
                        <TrashIcon className="h-3.5 w-3.5" />
                      </IconButton>
                    </div>
                  ))}
                </div>
              ) : null}
            </div>

            <div className="border-t border-hairline pt-2">
              <button
                type="button"
                onClick={() => setShowAdvanced((v) => !v)}
                className="flex cursor-pointer items-center gap-1.5 text-xs font-medium text-secondary outline-none transition-colors hover:text-primary"
              >
                {showAdvanced ? (
                  <CaretDownIcon className="h-3.5 w-3.5" />
                ) : (
                  <CaretRightIcon className="h-3.5 w-3.5" />
                )}
                <span>高级设置</span>
              </button>

              {showAdvanced ? (
                <div className="mt-3 space-y-3 rounded-md bg-wash p-3">
                  <div className="grid grid-cols-2 gap-3">
                    <div className="space-y-1">
                      <span className="block text-2xs font-medium text-secondary">暴露范围</span>
                      <Select
                        value={exposure}
                        onValueChange={setExposure}
                        ariaLabel="暴露范围"
                        options={[
                          { value: 'bot', label: MCP_EXPOSURE_LABELS.bot },
                          { value: 'both', label: MCP_EXPOSURE_LABELS.both },
                        ]}
                      />
                    </div>
                    <div className="space-y-1">
                      <span className="block text-2xs font-medium text-secondary">变更防护</span>
                      <Select
                        value={pinPolicy}
                        onValueChange={setPinPolicy}
                        ariaLabel="变更防护"
                        options={[
                          { value: 'warn', label: MCP_PIN_POLICY_LABELS.warn },
                          { value: 'strict', label: MCP_PIN_POLICY_LABELS.strict },
                          { value: 'off', label: MCP_PIN_POLICY_LABELS.off },
                        ]}
                      />
                    </div>
                  </div>

                  <div className="flex items-center justify-between gap-3">
                    <span className="text-xs text-secondary">挂载远端技能</span>
                    <Switch
                      checked={mountSkills}
                      onCheckedChange={setMountSkills}
                      label="挂载远端技能"
                    />
                  </div>

                  <div className="grid grid-cols-2 gap-3">
                    <div className="space-y-1">
                      <label
                        htmlFor="mcp-timeout"
                        className="block text-2xs font-medium text-secondary"
                      >
                        单次超时 (秒)
                      </label>
                      <Input
                        id="mcp-timeout"
                        value={timeoutSecs}
                        onChange={(ev) => setTimeoutSecs(ev.target.value.replace(/[^0-9]/g, ''))}
                        placeholder="默认"
                        className="font-mono text-xs"
                      />
                    </div>
                    {manualKind === 'stdio' ? (
                      <div className="space-y-1">
                        <label
                          htmlFor="mcp-cwd"
                          className="block text-2xs font-medium text-secondary"
                        >
                          工作目录
                        </label>
                        <Input
                          id="mcp-cwd"
                          value={cwd}
                          onChange={(ev) => setCwd(ev.target.value)}
                          placeholder="默认工作区"
                          className="font-mono text-xs"
                        />
                      </div>
                    ) : (
                      <div className="space-y-1">
                        <label
                          htmlFor="mcp-oauth-cid"
                          className="block text-2xs font-medium text-secondary"
                        >
                          OAuth Client ID
                        </label>
                        <Input
                          id="mcp-oauth-cid"
                          value={oauthClientId}
                          onChange={(ev) => setOauthClientId(ev.target.value)}
                          placeholder="自动发现"
                          className="font-mono text-xs"
                        />
                      </div>
                    )}
                  </div>

                  {manualKind === 'http' ? (
                    <>
                      <div className="space-y-1">
                        <label
                          htmlFor="mcp-oauth-secret"
                          className="block text-2xs font-medium text-secondary"
                        >
                          OAuth Client Secret
                        </label>
                        <Input
                          id="mcp-oauth-secret"
                          type="password"
                          value={oauthClientSecret}
                          onChange={(ev) => setOauthClientSecret(ev.target.value)}
                          placeholder="可选，加密存入保险库"
                          className="font-mono text-xs"
                        />
                      </div>
                      <div className="flex items-center justify-between gap-3">
                        <span className="text-xs text-secondary">允许内网 OAuth 地址</span>
                        <Switch
                          checked={allowPrivateOauth}
                          onCheckedChange={setAllowPrivateOauth}
                          label="允许内网 OAuth 地址"
                        />
                      </div>
                    </>
                  ) : null}
                </div>
              ) : null}
            </div>
          </div>
        )}
      </form>
    </Dialog>
  );
}
