import { useCallback, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge, isTauriRuntime } from '@/bridge/client';
import {
  CaretDownIcon,
  CaretRightIcon,
  CheckIcon,
  CopyIcon,
  ExternalLinkIcon,
  KeyIcon,
  WarningIcon,
} from '@/design/icons';
import { Button, Dialog, Input, SegmentedTabs, Skeleton, Switch } from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import type {
  McpAuthBeginResult,
  McpAuthCompleteResult,
  McpExportFormat,
  McpExportResponse,
} from '@/features/extensions/views/mcp/types';

/* --------------------------------------------------------------------------
 * 1. One-Click Desktop Loopback OAuth 2.1 Authorization Dialog
 * -------------------------------------------------------------------------- */

export interface McpAuthDialogProps {
  serverName: string | null;
  namespace: string | null;
  onClose: () => void;
  onCompleted: () => void;
}

type AuthPhase = 'starting' | 'waiting' | 'completing' | 'error';

export function McpAuthDialog({ serverName, namespace, onClose, onCompleted }: McpAuthDialogProps) {
  const [phase, setPhase] = useState<AuthPhase>('starting');
  const [beginData, setBeginData] = useState<McpAuthBeginResult | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [manualOpen, setManualOpen] = useState(false);
  const [manualUrl, setManualUrl] = useState('');
  const [copied, setCopied] = useState(false);
  const [hasLoopback, setHasLoopback] = useState(false);

  const flowIdRef = useRef<string | null>(null);
  const cancelledRef = useRef(false);

  const cancelActiveFlow = useCallback(() => {
    const flowId = flowIdRef.current;
    flowIdRef.current = null;
    if (flowId) {
      void homieBridge.cancelExtensionOAuthLoopback(flowId);
    }
  }, []);

  const completeWithCallback = useCallback(
    async (targetServer: string, authId: string, callbackUrl: string) => {
      if (!namespace) return;
      setPhase('completing');
      setErrorMsg(null);
      cancelActiveFlow();
      try {
        await callExtensionJson<McpAuthCompleteResult>(namespace, 'auth.complete', {
          name: targetServer,
          auth_id: authId,
          callback_url: callbackUrl.trim(),
        });
        toast.success(`${targetServer} 授权完成`);
        onCompleted();
        onClose();
      } catch (err) {
        if (!cancelledRef.current) {
          setPhase('error');
          setErrorMsg(formatBridgeError(err));
        }
      }
    },
    [cancelActiveFlow, namespace, onClose, onCompleted],
  );

  const startFlow = useCallback(
    async (targetServer: string) => {
      if (!namespace) return;
      cancelActiveFlow();
      cancelledRef.current = false;
      setPhase('starting');
      setBeginData(null);
      setErrorMsg(null);
      setManualUrl('');
      setCopied(false);

      let flowId: string | null = null;
      let redirectUri = 'http://127.0.0.1/callback';
      let loopbackActive = false;

      if (isTauriRuntime()) {
        try {
          const started = await homieBridge.startExtensionOAuthLoopback();
          if (cancelledRef.current) {
            void homieBridge.cancelExtensionOAuthLoopback(started.flowId);
            return;
          }
          flowId = started.flowId;
          redirectUri = started.redirectUri;
          flowIdRef.current = flowId;
          loopbackActive = true;
        } catch {
          loopbackActive = false;
        }
      }
      setHasLoopback(loopbackActive);
      setManualOpen(!loopbackActive);

      let beginRes: McpAuthBeginResult;
      try {
        beginRes = await callExtensionJson<McpAuthBeginResult>(namespace, 'auth.begin', {
          name: targetServer,
          redirect_uri: redirectUri,
        });
      } catch (err) {
        cancelActiveFlow();
        if (!cancelledRef.current) {
          setPhase('error');
          setErrorMsg(formatBridgeError(err));
        }
        return;
      }

      if (cancelledRef.current) {
        cancelActiveFlow();
        return;
      }

      setBeginData(beginRes);
      setPhase('waiting');

      try {
        await homieBridge.openExternalUrl(beginRes.authorize_url);
      } catch {
        // User can still reopen or copy authorize_url manually.
      }

      if (loopbackActive && flowId) {
        try {
          const cb = await homieBridge.waitExtensionOAuthLoopback(flowId);
          if (cancelledRef.current) return;
          await completeWithCallback(targetServer, beginRes.auth_id, cb.callbackUrl);
        } catch (err) {
          if (cancelledRef.current) return;
          const msg = formatBridgeError(err);
          // Ignore explicit cancellation triggered by manual fallback or dialog close.
          if (msg.toLowerCase().includes('cancel')) return;
          setPhase('error');
          setErrorMsg(msg);
        }
      }
    },
    [cancelActiveFlow, completeWithCallback, namespace],
  );

  useEffect(() => {
    if (!serverName) {
      cancelledRef.current = true;
      cancelActiveFlow();
      return;
    }
    void startFlow(serverName);
    return () => {
      cancelledRef.current = true;
      cancelActiveFlow();
    };
  }, [cancelActiveFlow, serverName, startFlow]);

  async function handleCopyUrl() {
    if (!beginData) return;
    try {
      await navigator.clipboard.writeText(beginData.authorize_url);
      setCopied(true);
      toast.success('已复制授权链接');
      window.setTimeout(() => setCopied(false), 1800);
    } catch {
      toast.error('复制失败');
    }
  }

  return (
    <Dialog
      open={serverName !== null}
      onOpenChange={(open) => {
        if (!open) {
          cancelledRef.current = true;
          cancelActiveFlow();
          onClose();
        }
      }}
      title={serverName ? `授权 · ${serverName}` : '授权服务'}
      footer={
        <div className="flex w-full items-center justify-between gap-2">
          {phase === 'error' && serverName ? (
            <Button variant="soft" size="sm" onClick={() => void startFlow(serverName)}>
              重试
            </Button>
          ) : (
            <span />
          )}
          <Button
            variant="ghost"
            size="sm"
            onClick={() => {
              cancelledRef.current = true;
              cancelActiveFlow();
              onClose();
            }}
          >
            关闭
          </Button>
        </div>
      }
    >
      <div className="space-y-4">
        {phase === 'starting' ? (
          <div className="flex items-center gap-3 rounded-md bg-wash px-3.5 py-3 text-xs text-secondary">
            <KeyIcon className="h-4 w-4 shrink-0 animate-pulse text-accent" />
            <span>正在发起 OAuth 2.1 授权会话…</span>
          </div>
        ) : null}

        {phase === 'completing' ? (
          <div className="flex items-center gap-3 rounded-md bg-ok-wash px-3.5 py-3 text-xs text-ok">
            <CheckIcon className="h-4 w-4 shrink-0" />
            <span>已收到回调，正在交换令牌并重新连接…</span>
          </div>
        ) : null}

        {phase === 'error' && errorMsg ? (
          <div className="flex items-start gap-2.5 rounded-md bg-err-wash px-3.5 py-3 text-xs text-err">
            <WarningIcon className="mt-0.5 h-4 w-4 shrink-0" />
            <span className="leading-relaxed">{errorMsg}</span>
          </div>
        ) : null}

        {phase === 'waiting' && beginData ? (
          <>
            <div className="homie-row-luminous space-y-3 rounded-md px-4 py-3.5">
              <div className="flex items-center gap-2.5">
                <span className="inline-block h-2 w-2 animate-pulse rounded-pill bg-accent" />
                <span className="text-xs font-medium text-primary">
                  {hasLoopback ? '等待浏览器完成授权…' : '请在浏览器完成授权后粘贴回调链接'}
                </span>
              </div>

              <div className="flex flex-wrap items-center gap-2">
                <Button
                  size="sm"
                  variant="primary"
                  onClick={() => void homieBridge.openExternalUrl(beginData.authorize_url)}
                >
                  <ExternalLinkIcon className="h-3.5 w-3.5" />
                  <span>打开浏览器</span>
                </Button>
                <Button size="sm" variant="soft" onClick={() => void handleCopyUrl()}>
                  {copied ? (
                    <CheckIcon className="h-3.5 w-3.5 text-ok" />
                  ) : (
                    <CopyIcon className="h-3.5 w-3.5" />
                  )}
                  <span>{copied ? '已复制' : '复制链接'}</span>
                </Button>
              </div>
            </div>

            <div className="space-y-2">
              <button
                type="button"
                onClick={() => setManualOpen((v) => !v)}
                className="flex cursor-pointer items-center gap-1.5 text-2xs font-medium text-muted outline-none transition-colors hover:text-primary"
              >
                {manualOpen ? (
                  <CaretDownIcon className="h-3 w-3" />
                ) : (
                  <CaretRightIcon className="h-3 w-3" />
                )}
                <span>手动粘贴回调地址</span>
              </button>

              {manualOpen ? (
                <div className="flex items-center gap-2">
                  <Input
                    value={manualUrl}
                    onChange={(ev) => setManualUrl(ev.target.value)}
                    placeholder="http://127.0.0.1:.../callback?code=...&state=..."
                    className="min-w-0 flex-1 font-mono text-xs"
                  />
                  <Button
                    size="sm"
                    variant="soft"
                    disabled={!manualUrl.trim() || !serverName}
                    onClick={() => {
                      if (serverName) {
                        void completeWithCallback(serverName, beginData.auth_id, manualUrl);
                      }
                    }}
                  >
                    提交
                  </Button>
                </div>
              ) : null}
            </div>
          </>
        ) : null}
      </div>
    </Dialog>
  );
}

/* --------------------------------------------------------------------------
 * 2. Redacted Config Export Dialog (`mcp.export`)
 * -------------------------------------------------------------------------- */

export interface McpExportDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  namespace: string | null;
}

export function McpExportDialog({ open, onOpenChange, namespace }: McpExportDialogProps) {
  const [format, setFormat] = useState<McpExportFormat>('mcp_servers_json');
  const [includeDisabled, setIncludeDisabled] = useState(false);
  const [loading, setLoading] = useState(false);
  const [data, setData] = useState<McpExportResponse | null>(null);
  const [copied, setCopied] = useState(false);

  const loadExport = useCallback(async () => {
    if (!namespace) return;
    setLoading(true);
    try {
      const res = await callExtensionJson<McpExportResponse>(namespace, 'export', {
        format,
        include_disabled: includeDisabled,
      });
      setData(res);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setLoading(false);
    }
  }, [format, includeDisabled, namespace]);

  useEffect(() => {
    if (!open) return;
    setCopied(false);
    void loadExport();
  }, [loadExport, open]);

  async function handleCopy() {
    if (!data?.content) return;
    try {
      await navigator.clipboard.writeText(data.content);
      setCopied(true);
      toast.success('已复制脱敏配置');
      window.setTimeout(() => setCopied(false), 1800);
    } catch {
      toast.error('复制失败');
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="导出 MCP 配置"
      description="密钥已自动脱敏，仅导出安全配置"
      className="w-[min(560px,calc(100%-32px))]"
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={() => onOpenChange(false)}>
            关闭
          </Button>
          <Button
            variant="primary"
            size="sm"
            disabled={loading || !data?.content}
            onClick={() => void handleCopy()}
          >
            {copied ? <CheckIcon className="h-3.5 w-3.5" /> : <CopyIcon className="h-3.5 w-3.5" />}
            <span>{copied ? '已复制' : '复制配置'}</span>
          </Button>
        </>
      }
    >
      <div className="space-y-3.5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <SegmentedTabs
            value={format}
            onValueChange={setFormat}
            options={[
              { value: 'mcp_servers_json', label: 'mcpServers.json' },
              { value: 'native_json', label: 'O-Machine JSON' },
              { value: 'toml', label: 'TOML' },
            ]}
          />
          <div className="flex items-center gap-2">
            <span className="text-xs text-secondary">包含已停用</span>
            <Switch
              checked={includeDisabled}
              onCheckedChange={setIncludeDisabled}
              label="包含已停用服务"
            />
          </div>
        </div>

        {loading && !data ? (
          <Skeleton className="h-52 w-full rounded-md" />
        ) : (
          <pre className="homie-scroll max-h-72 overflow-auto rounded-md bg-wash p-3.5 font-mono text-2xs leading-relaxed text-primary">
            {data?.content || '// 暂无可导出的服务配置'}
          </pre>
        )}
      </div>
    </Dialog>
  );
}
