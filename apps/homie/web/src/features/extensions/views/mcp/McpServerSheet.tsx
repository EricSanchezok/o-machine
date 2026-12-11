import { useCallback, useEffect, useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { cn } from '@/design/cn';
import { formatBytes, formatDateTime, formatRelativeTime } from '@/design/format';
import {
  AclShieldIcon,
  CaretDownIcon,
  CaretRightIcon,
  CheckIcon,
  KeyIcon,
  LockIcon,
  LockOpenIcon,
  PlusIcon,
  RefreshIcon,
  SearchIcon,
  ToolIcon,
  TrashIcon,
  WarningIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  EmptyState,
  IconButton,
  Input,
  SegmentedTabs,
  Select,
  Skeleton,
  StatusDot,
  Switch,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  isSensitiveKey,
  splitShellArgs,
  usesEnvPlaceholder,
} from '@/features/extensions/views/mcp/parseQuickAdd';
import {
  type AgentExposure,
  hasSecretUpdate,
  MCP_EXPOSURE_LABELS,
  MCP_PIN_POLICY_LABELS,
  MCP_PIN_STATUS_LABELS,
  MCP_STATE_META,
  type McpDeleteResult,
  type McpGetResponse,
  type McpPinPolicy,
  type McpRevokeAuthResult,
  type McpSecretUpdate,
  type McpServerActionResponse,
  type McpServerDetail,
  type McpToolSummary,
} from '@/features/extensions/views/mcp/types';

export interface McpServerSheetProps {
  namespace: string | null;
  serverName: string | null;
  refreshTick: number;
  onClose: () => void;
  onMutated: () => void;
  onOpenAuth: (serverName: string) => void;
}

type SheetTab = 'tools' | 'config' | 'diagnostics';

interface KvEntryDraft {
  id: string;
  key: string;
  value: string;
  secret: boolean;
  secretTouched: boolean;
}

function makeDraftRow(key = '', value = '', secret = false): KvEntryDraft {
  return {
    id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
    key,
    value,
    secret,
    secretTouched: secret,
  };
}

function shortDigest(hex: string | null | undefined): string {
  if (!hex) return '—';
  return hex.length > 16 ? `${hex.slice(0, 16)}…` : hex;
}

/**
 * Right-side slide-over inspector & editor for a single MCP server (`mcp.get` / `mcp.patch`).
 * Organizes high-frequency tool control, hot-reloadable configuration, and manifest diagnostics
 * into three calm tabs without leaving the MCP server list.
 */
export function McpServerSheet({
  namespace,
  serverName,
  refreshTick,
  onClose,
  onMutated,
  onOpenAuth,
}: McpServerSheetProps) {
  const [tab, setTab] = useState<SheetTab>('tools');
  const [detail, setDetail] = useState<McpServerDetail | null>(null);
  const [loading, setLoading] = useState(false);

  // Tools tab state
  const [toolFilter, setToolFilter] = useState('');
  const [expandedTool, setExpandedTool] = useState<string | null>(null);
  const [togglingTool, setTogglingTool] = useState<string | null>(null);

  // Config tab drafts
  const [targetDraft, setTargetDraft] = useState('');
  const [cwdDraft, setCwdDraft] = useState('');
  const [plainRows, setPlainRows] = useState<KvEntryDraft[]>([]);
  const [newSecretRows, setNewSecretRows] = useState<KvEntryDraft[]>([]);
  const [removedSecrets, setRemovedSecrets] = useState<Set<string>>(new Set());
  const [exposureDraft, setExposureDraft] = useState<AgentExposure>('bot');
  const [pinPolicyDraft, setPinPolicyDraft] = useState<McpPinPolicy>('warn');
  const [mountSkillsDraft, setMountSkillsDraft] = useState(true);
  const [timeoutDraft, setTimeoutDraft] = useState('');
  const [savingConfig, setSavingConfig] = useState(false);

  // Action states
  const [busyAction, setBusyAction] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const hydrateConfigDrafts = useCallback((d: McpServerDetail) => {
    const { spec } = d;
    if (spec.transport.kind === 'http') {
      setTargetDraft(spec.transport.url);
      setCwdDraft('');
      setPlainRows(
        Object.entries(spec.transport.headers ?? {}).map(([k, v]) => makeDraftRow(k, v, false)),
      );
    } else {
      const args = spec.transport.args ?? [];
      setTargetDraft(
        args.length > 0 ? `${spec.transport.command} ${args.join(' ')}` : spec.transport.command,
      );
      setCwdDraft(spec.transport.cwd ?? '');
      setPlainRows(
        Object.entries(spec.transport.env ?? {}).map(([k, v]) => makeDraftRow(k, v, false)),
      );
    }
    setNewSecretRows([]);
    setRemovedSecrets(new Set());
    setExposureDraft(spec.exposure);
    setPinPolicyDraft(spec.pin_policy);
    setMountSkillsDraft(spec.mount_skills);
    setTimeoutDraft(spec.request_timeout_secs ? String(spec.request_timeout_secs) : '');
  }, []);

  const loadDetail = useCallback(
    async (name: string) => {
      if (!namespace) return;
      setLoading(true);
      try {
        const res = await callExtensionJson<McpGetResponse>(namespace, 'get', { name });
        setDetail(res.server);
        hydrateConfigDrafts(res.server);
      } catch (err) {
        toast.error(formatBridgeError(err));
        setDetail(null);
      } finally {
        setLoading(false);
      }
    },
    [hydrateConfigDrafts, namespace],
  );

  useEffect(() => {
    if (!serverName) {
      setDetail(null);
      setTab('tools');
      setToolFilter('');
      setExpandedTool(null);
      setConfirmDelete(false);
      return;
    }
    void refreshTick;
    setConfirmDelete(false);
    void loadDetail(serverName);
  }, [loadDetail, refreshTick, serverName]);

  const filteredTools = useMemo(() => {
    const tools = detail?.tools ?? [];
    const q = toolFilter.trim().toLowerCase();
    if (!q) return tools;
    return tools.filter(
      (t) => t.raw_name.toLowerCase().includes(q) || t.description.toLowerCase().includes(q),
    );
  }, [detail?.tools, toolFilter]);

  async function handleToggleTool(tool: McpToolSummary, nextMounted: boolean) {
    if (!namespace || !detail || togglingTool) return;
    setTogglingTool(tool.raw_name);
    try {
      const prevDeny = detail.spec.deny_tools ?? [];
      const prevAllow = detail.spec.allow_tools ?? [];
      const patch: Record<string, unknown> = { name: detail.spec.name };

      if (nextMounted) {
        patch.deny_tools = prevDeny.filter((item) => item !== tool.raw_name);
        if (prevAllow.length > 0 && !prevAllow.includes(tool.raw_name)) {
          patch.allow_tools = [...prevAllow, tool.raw_name];
        }
      } else {
        patch.deny_tools = prevDeny.includes(tool.raw_name)
          ? prevDeny
          : [...prevDeny, tool.raw_name];
      }

      await callExtensionJson<McpServerActionResponse>(namespace, 'patch', patch);
      onMutated();
      await loadDetail(detail.spec.name);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setTogglingTool(null);
    }
  }

  async function handleSaveConfig() {
    if (!namespace || !detail || savingConfig) return;
    setSavingConfig(true);
    try {
      const { spec } = detail;
      const isHttp = spec.transport.kind === 'http';
      const origPlain =
        spec.transport.kind === 'http'
          ? (spec.transport.headers ?? {})
          : (spec.transport.env ?? {});
      const nextPlain: Record<string, string> = {};
      const nextSecrets: Record<string, string> = {};

      for (const row of plainRows) {
        const k = row.key.trim();
        if (!k) continue;
        if (row.secret) {
          nextSecrets[k] = row.value;
        } else {
          nextPlain[k] = row.value;
        }
      }
      for (const row of newSecretRows) {
        const k = row.key.trim();
        if (!k || !row.value) continue;
        nextSecrets[k] = row.value;
      }

      const unsetPlain = Object.keys(origPlain).filter((k) => !(k in nextPlain));
      const unsetSecrets = Array.from(removedSecrets);
      const secrets: McpSecretUpdate = {};
      if (isHttp) {
        if (Object.keys(nextSecrets).length > 0) secrets.secret_headers = nextSecrets;
        if (unsetSecrets.length > 0) secrets.unset_secret_headers = unsetSecrets;
      } else {
        if (Object.keys(nextSecrets).length > 0) secrets.secret_env = nextSecrets;
        if (unsetSecrets.length > 0) secrets.unset_secret_env = unsetSecrets;
      }

      const parsedTimeout = Number.parseInt(timeoutDraft.trim(), 10);
      const nextTimeout =
        timeoutDraft.trim() === ''
          ? null
          : Number.isFinite(parsedTimeout) && parsedTimeout > 0
            ? parsedTimeout
            : null;

      let transportPatch: Record<string, unknown>;
      if (isHttp) {
        transportPatch = {
          kind: 'http',
          url: targetDraft.trim(),
          headers: nextPlain,
          unset_headers: unsetPlain,
        };
      } else {
        const tokens = splitShellArgs(targetDraft.trim());
        const command = tokens[0] ?? '';
        if (!command) {
          toast.error('启动命令不能为空');
          setSavingConfig(false);
          return;
        }
        transportPatch = {
          kind: 'stdio',
          command,
          args: tokens.slice(1),
          cwd: cwdDraft.trim() || null,
          env: nextPlain,
          unset_env: unsetPlain,
        };
      }

      const payload: Record<string, unknown> = {
        name: spec.name,
        transport: transportPatch,
        exposure: exposureDraft,
        pin_policy: pinPolicyDraft,
        mount_skills: mountSkillsDraft,
        request_timeout_secs: nextTimeout,
      };
      if (hasSecretUpdate(secrets)) {
        payload.secrets = secrets;
      }

      await callExtensionJson<McpServerActionResponse>(namespace, 'patch', payload);
      toast.success('配置已保存并热生效');
      onMutated();
      await loadDetail(spec.name);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSavingConfig(false);
    }
  }

  async function handleReconnect() {
    if (!namespace || !detail || busyAction) return;
    setBusyAction(true);
    try {
      await callExtensionJson<McpServerActionResponse>(namespace, 'reconnect', {
        name: detail.spec.name,
      });
      toast.success(`已触发 ${detail.spec.name} 重连`);
      onMutated();
      await loadDetail(detail.spec.name);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusyAction(false);
    }
  }

  async function handlePinAccept() {
    if (!namespace || !detail || busyAction) return;
    setBusyAction(true);
    try {
      await callExtensionJson<McpServerActionResponse>(namespace, 'pin_accept', {
        name: detail.spec.name,
      });
      toast.success(`已信任 ${detail.spec.name} 新工具清单`);
      onMutated();
      await loadDetail(detail.spec.name);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusyAction(false);
    }
  }

  async function handleRevokeAuth() {
    if (!namespace || !detail || busyAction) return;
    setBusyAction(true);
    try {
      await callExtensionJson<McpRevokeAuthResult>(namespace, 'auth.revoke', {
        name: detail.spec.name,
      });
      toast.success(`已撤销 ${detail.spec.name} 授权`);
      onMutated();
      await loadDetail(detail.spec.name);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusyAction(false);
    }
  }

  async function handleDelete() {
    if (!namespace || !detail || busyAction) return;
    setBusyAction(true);
    try {
      await callExtensionJson<McpDeleteResult>(namespace, 'delete', { name: detail.spec.name });
      toast.success(`已移除 ${detail.spec.name}`);
      onMutated();
      onClose();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusyAction(false);
    }
  }

  const summary = detail?.summary ?? null;
  const stateMeta = summary ? MCP_STATE_META[summary.state] : null;
  const isHttp = detail?.spec.transport.kind === 'http';
  const existingSecretKeys = detail
    ? isHttp
      ? detail.secret_header_keys
      : detail.secret_env_keys
    : [];
  const hasDrift =
    summary?.pin_status === 'drift_blocked' || summary?.pin_status === 'drift_warned';

  return (
    <Dialog
      open={serverName !== null}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      variant="sheet"
      title={serverName ?? 'MCP 服务'}
      description={detail?.server_info ?? summary?.target}
      className="w-[min(500px,calc(100%-24px))]"
      footer={
        detail ? (
          <div className="flex w-full items-center justify-between gap-2">
            {confirmDelete ? (
              <div className="flex items-center gap-1.5">
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={busyAction}
                  onClick={() => setConfirmDelete(false)}
                >
                  取消
                </Button>
                <Button
                  variant="danger"
                  size="sm"
                  disabled={busyAction}
                  onClick={() => void handleDelete()}
                >
                  {busyAction ? '移除中…' : '确认移除'}
                </Button>
              </div>
            ) : (
              <Button
                variant="ghost"
                size="sm"
                onClick={() => setConfirmDelete(true)}
                className="text-err hover:bg-err-wash hover:text-err"
              >
                <TrashIcon className="h-3.5 w-3.5" />
                <span>移除服务</span>
              </Button>
            )}

            {tab === 'config' ? (
              <Button
                variant="primary"
                size="sm"
                disabled={savingConfig || !targetDraft.trim()}
                onClick={() => void handleSaveConfig()}
              >
                {savingConfig ? '保存中…' : '保存配置'}
              </Button>
            ) : (
              <Button variant="ghost" size="sm" onClick={onClose}>
                关闭
              </Button>
            )}
          </div>
        ) : undefined
      }
    >
      {loading && !detail ? (
        <div className="space-y-3">
          <Skeleton className="h-10 w-full rounded-md" />
          <Skeleton className="h-24 w-full rounded-md" />
          <Skeleton className="h-24 w-full rounded-md" />
        </div>
      ) : !detail || !summary || !stateMeta ? (
        <EmptyState label="无法加载该 MCP 服务详情" className="py-16" />
      ) : (
        <div className="space-y-4">
          {/* Top live status & one-click remediation strip */}
          <div className="homie-row-luminous flex flex-wrap items-center justify-between gap-2 rounded-md px-3.5 py-2.5">
            <div className="flex min-w-0 items-center gap-2">
              <StatusDot tone={stateMeta.dotTone} tooltip={stateMeta.label} />
              <Badge tone={stateMeta.badgeTone}>{stateMeta.label}</Badge>
              <Badge tone="neutral" className="font-mono text-2xs uppercase">
                {summary.transport_kind}
              </Badge>
              {summary.has_oauth_tokens ? (
                <Badge tone="ok" className="text-2xs">
                  <LockIcon className="h-3 w-3" />
                  <span>OAuth</span>
                </Badge>
              ) : null}
            </div>

            <div className="flex items-center gap-1.5">
              {summary.state === 'needs_auth' ? (
                <Button size="sm" variant="primary" onClick={() => onOpenAuth(summary.name)}>
                  <KeyIcon className="h-3.5 w-3.5" />
                  <span>去授权</span>
                </Button>
              ) : null}
              {hasDrift ? (
                <Button
                  size="sm"
                  variant="primary"
                  disabled={busyAction}
                  onClick={() => void handlePinAccept()}
                >
                  <AclShieldIcon className="h-3.5 w-3.5" />
                  <span>确认信任</span>
                </Button>
              ) : null}
              <IconButton
                label="重新连接"
                tooltipSide="bottom"
                disabled={busyAction || !summary.enabled}
                onClick={() => void handleReconnect()}
              >
                <RefreshIcon className={cn('h-3.5 w-3.5', busyAction && 'animate-spin')} />
              </IconButton>
            </div>
          </div>

          <SegmentedTabs
            value={tab}
            onValueChange={setTab}
            options={[
              {
                value: 'tools',
                label: '工具',
                badge: (
                  <span className="font-mono text-2xs text-muted tabular-nums">
                    {summary.tools_count}
                  </span>
                ),
              },
              { value: 'config', label: '配置' },
              {
                value: 'diagnostics',
                label: '诊断',
                badge:
                  hasDrift || summary.last_error ? (
                    <span className="h-1.5 w-1.5 rounded-pill bg-warn" />
                  ) : undefined,
              },
            ]}
          />

          {/* Tab 1: Tools & SEP-2640 Skills */}
          {tab === 'tools' ? (
            <div className="space-y-3">
              {detail.tools.length > 5 ? (
                <div className="relative">
                  <SearchIcon className="pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
                  <Input
                    value={toolFilter}
                    onChange={(ev) => setToolFilter(ev.target.value)}
                    placeholder="筛选工具…"
                    className="pl-8 text-xs"
                  />
                </div>
              ) : null}

              {filteredTools.length === 0 ? (
                <EmptyState
                  icon={<ToolIcon className="h-6 w-6" />}
                  label={
                    detail.tools.length === 0 ? '尚未发现可用工具' : '没有匹配该筛选条件的工具'
                  }
                  className="py-10"
                />
              ) : (
                <div className="space-y-1.5">
                  {filteredTools.map((tool) => {
                    const isExpanded = expandedTool === tool.raw_name;
                    return (
                      <div
                        key={tool.raw_name}
                        className="homie-row-luminous overflow-hidden rounded-md"
                      >
                        <div className="flex items-start justify-between gap-2.5 px-3 py-2.5">
                          <button
                            type="button"
                            onClick={() =>
                              setExpandedTool((prev) =>
                                prev === tool.raw_name ? null : tool.raw_name,
                              )
                            }
                            className="flex min-w-0 flex-1 cursor-pointer items-start gap-2 text-left outline-none"
                          >
                            {isExpanded ? (
                              <CaretDownIcon className="mt-0.5 h-3.5 w-3.5 shrink-0 text-muted" />
                            ) : (
                              <CaretRightIcon className="mt-0.5 h-3.5 w-3.5 shrink-0 text-muted" />
                            )}
                            <div className="min-w-0 flex-1">
                              <div className="flex items-center gap-1.5">
                                <span
                                  className={cn(
                                    'truncate font-mono text-xs font-medium',
                                    tool.mounted ? 'text-primary' : 'text-muted line-through',
                                  )}
                                >
                                  {tool.raw_name}
                                </span>
                                {!tool.mounted ? (
                                  <Badge tone="neutral" className="text-2xs">
                                    已禁用
                                  </Badge>
                                ) : null}
                              </div>
                              {tool.description ? (
                                <p className="mt-0.5 line-clamp-2 text-2xs leading-relaxed text-secondary">
                                  {tool.description}
                                </p>
                              ) : null}
                            </div>
                          </button>

                          <Switch
                            checked={tool.mounted}
                            disabled={togglingTool === tool.raw_name}
                            onCheckedChange={(checked) => void handleToggleTool(tool, checked)}
                            label={`启用工具 ${tool.raw_name}`}
                          />
                        </div>

                        {isExpanded ? (
                          <div className="space-y-2 border-t border-hairline bg-wash px-3.5 py-2.5">
                            {tool.encoded_name ? (
                              <div className="flex items-center justify-between gap-2 text-2xs">
                                <span className="text-muted">挂载标识</span>
                                <span className="truncate font-mono text-secondary">
                                  {tool.encoded_name}
                                </span>
                              </div>
                            ) : null}
                            {tool.filter_reason ? (
                              <p className="text-2xs text-warn">{tool.filter_reason}</p>
                            ) : null}
                            {tool.input_schema !== undefined && tool.input_schema !== null ? (
                              <pre className="homie-scroll max-h-48 overflow-auto rounded-sm bg-surface p-2.5 font-mono text-2xs leading-relaxed text-secondary">
                                {JSON.stringify(tool.input_schema, null, 2)}
                              </pre>
                            ) : null}
                          </div>
                        ) : null}
                      </div>
                    );
                  })}
                </div>
              )}

              {detail.skills.length > 0 ? (
                <div className="space-y-2 pt-2">
                  <div className="flex items-center justify-between text-xs font-medium text-secondary">
                    <span>远端技能</span>
                    <span className="font-mono text-2xs text-muted">{detail.skills.length}</span>
                  </div>
                  <div className="space-y-1.5">
                    {detail.skills.map((skill) => (
                      <div
                        key={skill.raw_name}
                        className="homie-row-luminous flex items-start justify-between gap-2 rounded-md px-3 py-2"
                      >
                        <div className="min-w-0">
                          <div className="flex items-center gap-1.5">
                            <span className="truncate font-mono text-xs font-medium text-primary">
                              {skill.mounted_name || skill.raw_name}
                            </span>
                            <Badge
                              tone={
                                skill.status === 'mounted'
                                  ? 'ok'
                                  : skill.status === 'blocked_by_pin'
                                    ? 'err'
                                    : 'neutral'
                              }
                              className="text-2xs"
                            >
                              {skill.status === 'mounted'
                                ? '已挂载'
                                : skill.status === 'blocked_by_pin'
                                  ? '清单拦截'
                                  : '已跳过'}
                            </Badge>
                          </div>
                          {skill.description ? (
                            <p className="mt-0.5 line-clamp-2 text-2xs text-secondary">
                              {skill.description}
                            </p>
                          ) : null}
                        </div>
                        <span className="shrink-0 font-mono text-2xs text-muted tabular-nums">
                          {skill.file_count} 文件 · {formatBytes(skill.total_bytes)}
                        </span>
                      </div>
                    ))}
                  </div>
                </div>
              ) : null}
            </div>
          ) : null}

          {/* Tab 2: Hot-Reloadable Config & Secrets */}
          {tab === 'config' ? (
            <div className="space-y-4">
              <div className="space-y-1.5">
                <label
                  htmlFor="mcp-edit-target"
                  className="block text-xs font-medium text-secondary"
                >
                  {isHttp ? '服务地址' : '启动命令'}
                </label>
                <Input
                  id="mcp-edit-target"
                  value={targetDraft}
                  onChange={(ev) => setTargetDraft(ev.target.value)}
                  className="font-mono text-xs"
                />
              </div>

              {!isHttp ? (
                <div className="space-y-1.5">
                  <label
                    htmlFor="mcp-edit-cwd"
                    className="block text-xs font-medium text-secondary"
                  >
                    工作目录
                  </label>
                  <Input
                    id="mcp-edit-cwd"
                    value={cwdDraft}
                    onChange={(ev) => setCwdDraft(ev.target.value)}
                    placeholder="默认工作区"
                    className="font-mono text-xs"
                  />
                </div>
              ) : null}

              {/* Existing vaulted secret keys */}
              {existingSecretKeys.length > 0 ? (
                <div className="space-y-2">
                  <span className="block text-xs font-medium text-secondary">
                    已存保险库{isHttp ? '请求头' : '密钥'}
                  </span>
                  <div className="flex flex-wrap gap-1.5">
                    {existingSecretKeys.map((key) => {
                      const markedRemove = removedSecrets.has(key);
                      return (
                        <button
                          key={key}
                          type="button"
                          onClick={() =>
                            setRemovedSecrets((prev) => {
                              const next = new Set(prev);
                              if (next.has(key)) next.delete(key);
                              else next.add(key);
                              return next;
                            })
                          }
                          className={cn(
                            'inline-flex cursor-pointer items-center gap-1.5 rounded-pill px-2.5 py-1 font-mono text-2xs outline-none transition-colors',
                            markedRemove
                              ? 'bg-err-wash text-err line-through'
                              : 'bg-ok-wash text-ok hover:bg-wash-hover',
                          )}
                          title={markedRemove ? '点击撤销移除' : '点击标记移除'}
                        >
                          <LockIcon className="h-3 w-3" />
                          <span>{key}</span>
                        </button>
                      );
                    })}
                  </div>
                </div>
              ) : null}

              {/* Plain + new/replacement secret key-value rows */}
              <div className="space-y-2">
                <div className="flex items-center justify-between">
                  <span className="text-xs font-medium text-secondary">
                    {isHttp ? '请求头' : '环境变量'}
                  </span>
                  <div className="flex items-center gap-1">
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      onClick={() => setPlainRows((prev) => [...prev, makeDraftRow('', '', false)])}
                    >
                      <PlusIcon className="h-3 w-3" />
                      <span>添加项</span>
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      onClick={() =>
                        setNewSecretRows((prev) => [...prev, makeDraftRow('', '', true)])
                      }
                    >
                      <LockIcon className="h-3 w-3" />
                      <span>写入密钥</span>
                    </Button>
                  </div>
                </div>

                {plainRows.map((row) => (
                  <div key={row.id} className="flex items-center gap-1.5">
                    <Input
                      value={row.key}
                      onChange={(ev) => {
                        const key = ev.target.value;
                        setPlainRows((prev) =>
                          prev.map((item) =>
                            item.id === row.id
                              ? {
                                  ...item,
                                  key,
                                  secret: item.secretTouched
                                    ? item.secret
                                    : isSensitiveKey(key) && !usesEnvPlaceholder(item.value),
                                }
                              : item,
                          ),
                        );
                      }}
                      placeholder="Key"
                      className="w-36 shrink-0 font-mono text-xs"
                    />
                    <Input
                      type={row.secret ? 'password' : 'text'}
                      value={row.value}
                      onChange={(ev) =>
                        setPlainRows((prev) =>
                          prev.map((item) =>
                            item.id === row.id ? { ...item, value: ev.target.value } : item,
                          ),
                        )
                      }
                      placeholder="Value"
                      className="min-w-0 flex-1 font-mono text-xs"
                    />
                    <IconButton
                      label={row.secret ? '将转入加密保险库' : '明文保存'}
                      onClick={() =>
                        setPlainRows((prev) =>
                          prev.map((item) =>
                            item.id === row.id
                              ? { ...item, secret: !item.secret, secretTouched: true }
                              : item,
                          ),
                        )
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
                        setPlainRows((prev) => prev.filter((item) => item.id !== row.id))
                      }
                    >
                      <TrashIcon className="h-3.5 w-3.5" />
                    </IconButton>
                  </div>
                ))}

                {newSecretRows.map((row) => (
                  <div key={row.id} className="flex items-center gap-1.5">
                    <Input
                      value={row.key}
                      onChange={(ev) =>
                        setNewSecretRows((prev) =>
                          prev.map((item) =>
                            item.id === row.id ? { ...item, key: ev.target.value } : item,
                          ),
                        )
                      }
                      placeholder={isHttp ? 'Authorization' : 'API_KEY'}
                      className="w-36 shrink-0 font-mono text-xs"
                    />
                    <Input
                      type="password"
                      value={row.value}
                      onChange={(ev) =>
                        setNewSecretRows((prev) =>
                          prev.map((item) =>
                            item.id === row.id ? { ...item, value: ev.target.value } : item,
                          ),
                        )
                      }
                      placeholder="新密钥（仅写入保险库）"
                      className="min-w-0 flex-1 font-mono text-xs"
                    />
                    <IconButton
                      label="移除"
                      onClick={() =>
                        setNewSecretRows((prev) => prev.filter((item) => item.id !== row.id))
                      }
                    >
                      <TrashIcon className="h-3.5 w-3.5" />
                    </IconButton>
                  </div>
                ))}
              </div>

              {/* Policy controls */}
              <div className="space-y-3 rounded-md bg-wash p-3.5">
                <div className="grid grid-cols-2 gap-3">
                  <div className="space-y-1">
                    <span className="block text-2xs font-medium text-secondary">暴露范围</span>
                    <Select
                      value={exposureDraft}
                      onValueChange={setExposureDraft}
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
                      value={pinPolicyDraft}
                      onValueChange={setPinPolicyDraft}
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
                    checked={mountSkillsDraft}
                    onCheckedChange={setMountSkillsDraft}
                    label="挂载远端技能"
                  />
                </div>

                <div className="space-y-1">
                  <label
                    htmlFor="mcp-edit-timeout"
                    className="block text-2xs font-medium text-secondary"
                  >
                    单次超时 (秒)
                  </label>
                  <Input
                    id="mcp-edit-timeout"
                    value={timeoutDraft}
                    onChange={(ev) => setTimeoutDraft(ev.target.value.replace(/[^0-9]/g, ''))}
                    placeholder="使用全局默认"
                    className="font-mono text-xs"
                  />
                </div>
              </div>

              {/* OAuth credential lifecycle for HTTP servers */}
              {isHttp ? (
                <div className="homie-row-luminous flex items-center justify-between gap-3 rounded-md px-3.5 py-2.5">
                  <div className="flex items-center gap-2 text-xs text-secondary">
                    <KeyIcon className="h-3.5 w-3.5 text-muted" />
                    <span>{summary.has_oauth_tokens ? '已授权 OAuth 令牌' : 'OAuth 2.1 授权'}</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <Button size="sm" variant="soft" onClick={() => onOpenAuth(summary.name)}>
                      {summary.has_oauth_tokens ? '重新授权' : '发起授权'}
                    </Button>
                    {summary.has_oauth_tokens ? (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={busyAction}
                        onClick={() => void handleRevokeAuth()}
                        className="text-err hover:bg-err-wash hover:text-err"
                      >
                        撤销
                      </Button>
                    ) : null}
                  </div>
                </div>
              ) : null}
            </div>
          ) : null}

          {/* Tab 3: Diagnostics, Manifest Pin & Logs */}
          {tab === 'diagnostics' ? (
            <div className="space-y-3.5">
              {summary.last_error ? (
                <div className="flex items-start gap-2.5 rounded-md bg-err-wash px-3.5 py-2.5 text-xs text-err">
                  <WarningIcon className="mt-0.5 h-4 w-4 shrink-0" />
                  <span className="leading-relaxed break-words">{summary.last_error}</span>
                </div>
              ) : null}

              {/* Anti-rug-pull manifest fingerprint */}
              <div className="homie-row-luminous space-y-2.5 rounded-md p-3.5">
                <div className="flex items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <AclShieldIcon className="h-4 w-4 text-secondary" />
                    <span className="text-xs font-medium text-primary">清单指纹</span>
                    <Badge
                      tone={
                        summary.pin_status === 'pinned'
                          ? 'ok'
                          : summary.pin_status === 'drift_blocked'
                            ? 'err'
                            : summary.pin_status === 'drift_warned'
                              ? 'warn'
                              : 'neutral'
                      }
                    >
                      {MCP_PIN_STATUS_LABELS[summary.pin_status]}
                    </Badge>
                  </div>
                  {hasDrift ? (
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={busyAction}
                      onClick={() => void handlePinAccept()}
                    >
                      <CheckIcon className="h-3.5 w-3.5" />
                      <span>确认信任</span>
                    </Button>
                  ) : null}
                </div>

                <div className="grid grid-cols-2 gap-2 text-2xs">
                  <div className="rounded-sm bg-wash px-2.5 py-1.5">
                    <span className="block text-muted">已信任摘要</span>
                    <span
                      className="mt-0.5 block truncate font-mono text-primary"
                      title={detail.pinned_manifest_sha256 ?? undefined}
                    >
                      {shortDigest(detail.pinned_manifest_sha256)}
                    </span>
                  </div>
                  <div className="rounded-sm bg-wash px-2.5 py-1.5">
                    <span className="block text-muted">当前摘要</span>
                    <span
                      className="mt-0.5 block truncate font-mono text-primary"
                      title={detail.current_manifest_sha256 ?? undefined}
                    >
                      {shortDigest(detail.current_manifest_sha256)}
                    </span>
                  </div>
                </div>
              </div>

              {/* Runtime timestamps */}
              <div className="grid grid-cols-2 gap-2 text-2xs">
                <div className="rounded-md bg-wash px-3 py-2">
                  <span className="block text-muted">连接建立</span>
                  <span className="mt-0.5 block font-mono text-primary">
                    {formatDateTime(summary.connected_since_ms)}
                  </span>
                </div>
                <div className="rounded-md bg-wash px-3 py-2">
                  <span className="block text-muted">状态更新</span>
                  <span className="mt-0.5 block font-mono text-primary">
                    {summary.last_transition_ms
                      ? formatRelativeTime(summary.last_transition_ms)
                      : '—'}
                  </span>
                </div>
              </div>

              {/* Rolling stderr tail */}
              {detail.stderr_tail.length > 0 ? (
                <div className="space-y-1.5">
                  <span className="block text-xs font-medium text-secondary">
                    进程输出 (stderr)
                  </span>
                  <pre className="homie-scroll max-h-44 overflow-auto rounded-md bg-wash p-3 font-mono text-2xs leading-relaxed text-secondary">
                    {detail.stderr_tail.join('\n')}
                  </pre>
                </div>
              ) : null}

              {/* Upstream MCP protocol logs */}
              {detail.recent_logs.length > 0 ? (
                <div className="space-y-1.5">
                  <span className="block text-xs font-medium text-secondary">服务日志</span>
                  <div className="homie-scroll max-h-48 space-y-1 overflow-auto rounded-md bg-wash p-3 font-mono text-2xs">
                    {detail.recent_logs.map((entry) => (
                      <div
                        key={`${entry.timestamp_ms}-${entry.level}-${entry.message.slice(0, 32)}`}
                        className="flex gap-2"
                      >
                        <span className="shrink-0 text-muted">
                          {formatDateTime(entry.timestamp_ms)}
                        </span>
                        <span
                          className={cn(
                            'shrink-0 uppercase',
                            entry.level === 'error'
                              ? 'text-err'
                              : entry.level === 'warning'
                                ? 'text-warn'
                                : 'text-secondary',
                          )}
                        >
                          {entry.level}
                        </span>
                        <span className="break-words text-primary">{entry.message}</span>
                      </div>
                    ))}
                  </div>
                </div>
              ) : null}
            </div>
          ) : null}
        </div>
      )}
    </Dialog>
  );
}
