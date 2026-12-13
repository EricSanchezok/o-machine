import { useCallback, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { cn } from '@/design/cn';
import { AclShieldIcon, KeyIcon, LockIcon, RefreshIcon, TrashIcon } from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  EmptyState,
  IconButton,
  InlineConfirm,
  SegmentedTabs,
  Skeleton,
  StatusDot,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  buildMcpConfigPatch,
  hydrateMcpConfigDraft,
  type McpConfigDraft,
  McpServerConfigTab,
} from '@/features/extensions/views/mcp/McpServerConfigTab';
import { McpServerDiagnosticsTab } from '@/features/extensions/views/mcp/McpServerDiagnosticsTab';
import {
  type McpEffectOverrideChoice,
  McpServerToolsTab,
} from '@/features/extensions/views/mcp/McpServerToolsTab';
import {
  MCP_STATE_META,
  type McpDeleteResult,
  type McpGetResponse,
  type McpRevokeAuthResult,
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

/**
 * Right-side slide-over inspector & editor for a single MCP server (`mcp.get` / `mcp.patch`).
 * Preserves unsaved configuration edits across background refresh signals and delegates each
 * tab to its focused subcomponent.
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
  const [configDraft, setConfigDraft] = useState<McpConfigDraft | null>(null);
  const [loading, setLoading] = useState(false);
  const [togglingTool, setTogglingTool] = useState<string | null>(null);
  const [updatingEffectTool, setUpdatingEffectTool] = useState<string | null>(null);
  const [savingConfig, setSavingConfig] = useState(false);
  const [busyAction, setBusyAction] = useState(false);

  const reqIdRef = useRef(0);
  const configDirtyRef = useRef(false);
  const hydratedServerRef = useRef<string | null>(null);

  const loadDetail = useCallback(
    async (name: string) => {
      const reqId = ++reqIdRef.current;
      if (!namespace) return;
      setLoading(true);
      try {
        const res = await callExtensionJson<McpGetResponse>(namespace, 'get', { name });
        if (reqId !== reqIdRef.current) return;
        setDetail(res.server);
        if (hydratedServerRef.current !== name || !configDirtyRef.current) {
          hydratedServerRef.current = name;
          configDirtyRef.current = false;
          setConfigDraft(hydrateMcpConfigDraft(res.server));
        }
      } catch (err) {
        if (reqId === reqIdRef.current) {
          toast.error(formatBridgeError(err));
          setDetail(null);
        }
      } finally {
        if (reqId === reqIdRef.current) {
          setLoading(false);
        }
      }
    },
    [namespace],
  );

  useEffect(() => {
    if (!serverName) {
      reqIdRef.current += 1;
      hydratedServerRef.current = null;
      configDirtyRef.current = false;
      setDetail(null);
      setConfigDraft(null);
      setTab('tools');
      return;
    }
    if (hydratedServerRef.current !== serverName) {
      configDirtyRef.current = false;
      setDetail(null);
      setConfigDraft(null);
    }
    void refreshTick;
    void loadDetail(serverName);
    return () => {
      reqIdRef.current += 1;
    };
  }, [loadDetail, refreshTick, serverName]);

  function handlePatchDraft(patch: Partial<McpConfigDraft>) {
    configDirtyRef.current = true;
    setConfigDraft((prev) => (prev ? { ...prev, ...patch } : prev));
  }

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
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setTogglingTool(null);
    }
  }

  async function handleChangeToolEffect(tool: McpToolSummary, next: McpEffectOverrideChoice) {
    if (!namespace || !detail || updatingEffectTool) return;
    setUpdatingEffectTool(tool.raw_name);
    try {
      const patch: Record<string, unknown> =
        next === 'auto'
          ? { name: detail.spec.name, unset_tool_effects: [tool.raw_name] }
          : { name: detail.spec.name, tool_effects: { [tool.raw_name]: { type: next } } };
      await callExtensionJson<McpServerActionResponse>(namespace, 'patch', patch);
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setUpdatingEffectTool(null);
    }
  }

  async function handleSaveConfig() {
    if (!namespace || !detail || !configDraft || savingConfig) return;
    const built = buildMcpConfigPatch(detail, configDraft);
    if (!built.ok) {
      toast.error(built.error);
      return;
    }
    setSavingConfig(true);
    try {
      await callExtensionJson<McpServerActionResponse>(namespace, 'patch', built.payload);
      configDirtyRef.current = false;
      toast.success('配置已保存并热生效');
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSavingConfig(false);
    }
  }

  async function handleServerAction(
    action: 'reconnect' | 'pin_accept' | 'auth.revoke',
    successMessage: string,
  ) {
    if (!namespace || !detail || busyAction) return;
    setBusyAction(true);
    try {
      await callExtensionJson<McpServerActionResponse | McpRevokeAuthResult>(namespace, action, {
        name: detail.spec.name,
      });
      toast.success(successMessage);
      onMutated();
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
            <InlineConfirm
              resetKey={serverName}
              confirmLabel="确认移除"
              busyLabel="移除中…"
              busy={busyAction}
              onConfirm={handleDelete}
              trigger={(arm) => (
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={arm}
                  className="text-err hover:bg-err-wash hover:text-err"
                >
                  <TrashIcon className="h-3.5 w-3.5" />
                  <span>移除服务</span>
                </Button>
              )}
            />

            {tab === 'config' ? (
              <Button
                variant="primary"
                size="sm"
                disabled={savingConfig || !configDraft?.target.trim()}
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
                  onClick={() =>
                    void handleServerAction('pin_accept', `已信任 ${detail.spec.name} 新工具清单`)
                  }
                >
                  <AclShieldIcon className="h-3.5 w-3.5" />
                  <span>确认信任</span>
                </Button>
              ) : null}
              <IconButton
                label="重新连接"
                tooltipSide="bottom"
                disabled={busyAction || !summary.enabled}
                onClick={() =>
                  void handleServerAction('reconnect', `已触发 ${detail.spec.name} 重连`)
                }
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

          {tab === 'tools' ? (
            <McpServerToolsTab
              key={detail.spec.name}
              tools={detail.tools ?? []}
              skills={detail.skills ?? []}
              toolEffects={detail.spec.tool_effects}
              togglingTool={togglingTool}
              updatingEffectTool={updatingEffectTool}
              onToggleTool={(tool, mounted) => void handleToggleTool(tool, mounted)}
              onChangeToolEffect={(tool, next) => void handleChangeToolEffect(tool, next)}
            />
          ) : tab === 'config' && configDraft ? (
            <McpServerConfigTab
              detail={detail}
              draft={configDraft}
              onPatchDraft={handlePatchDraft}
              busyAction={busyAction}
              onOpenAuth={onOpenAuth}
              onRevokeAuth={() =>
                handleServerAction('auth.revoke', `已撤销 ${detail.spec.name} 授权`)
              }
            />
          ) : (
            <McpServerDiagnosticsTab
              detail={detail}
              hasDrift={hasDrift}
              busyAction={busyAction}
              onPinAccept={() =>
                void handleServerAction('pin_accept', `已信任 ${detail.spec.name} 新工具清单`)
              }
            />
          )}
        </div>
      )}
    </Dialog>
  );
}
