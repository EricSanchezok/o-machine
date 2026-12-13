import { type FormEvent, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type { ControlServiceItem, ExtensionItem } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { useCopyFeedback } from '@/design/clipboard';
import { cn } from '@/design/cn';
import { formatDateTime } from '@/design/format';
import { CheckIcon, CopyIcon, PlayIcon, RpcIcon, SignalIcon } from '@/design/icons';
import { Button, Dialog, EmptyState, SegmentedTabs, Select, Textarea } from '@/design/primitives';
import { resolveExtensionName } from '@/features/extensions/views/registry';

export interface ExtensionDevConsoleSheetProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  extension: ExtensionItem | null;
  services: ControlServiceItem[];
}

/**
 * Opt-in extension metadata & developer diagnostics drawer (`variant="sheet"`), reachable strictly
 * from an extension card's overflow menu so primary surfaces stay completely free of raw IDs,
 * package strings, protocol contracts, and JSON RPC forms.
 */
export function ExtensionDevConsoleSheet({
  open,
  onOpenChange,
  extension,
  services,
}: ExtensionDevConsoleSheetProps) {
  const recentSignals = useHomieStore((s) => s.extensions.recentSignals);
  const [tab, setTab] = useState<'rpc' | 'signals' | 'inspect'>('rpc');
  const [selectedNs, setSelectedNs] = useState('');
  const [selectedAction, setSelectedAction] = useState('');
  const [payloadJson, setPayloadJson] = useState('{}');
  const [rpcOutput, setRpcOutput] = useState<string | null>(null);
  const [detailJson, setDetailJson] = useState<string | null>(null);
  const [calling, setCalling] = useState(false);
  const { copied, copy } = useCopyFeedback();

  const detailReqIdRef = useRef(0);
  const invokeReqIdRef = useRef(0);

  useEffect(() => {
    if (!open || !extension) return;
    const reqId = ++detailReqIdRef.current;
    const first = services[0];
    setSelectedNs(first?.namespace ?? '');
    setSelectedAction(first?.actions[0]?.action ?? '');
    setPayloadJson('{}');
    setRpcOutput(null);
    setDetailJson(null);
    void homieBridge
      .getExtensionDetail(extension.id)
      .then((raw) => {
        if (reqId !== detailReqIdRef.current) return;
        try {
          setDetailJson(JSON.stringify(JSON.parse(raw), null, 2));
        } catch {
          setDetailJson(raw);
        }
      })
      .catch(() => {
        if (reqId === detailReqIdRef.current) {
          setDetailJson(null);
        }
      });
    return () => {
      detailReqIdRef.current += 1;
    };
  }, [extension, open, services]);

  const activeService = services.find((s) => s.namespace === selectedNs) ?? services[0];
  const activeActionSpec = activeService?.actions.find((a) => a.action === selectedAction) ?? null;
  const extSignals = recentSignals
    .filter((sig) => !extension || sig.sourceLabel.includes(extension.id))
    .slice()
    .reverse();

  function handleFormatPayload() {
    try {
      const parsed = JSON.parse(payloadJson.trim() || '{}');
      setPayloadJson(JSON.stringify(parsed, null, 2));
    } catch {
      toast.error('JSON 格式无效');
    }
  }

  async function handleInvoke(ev: FormEvent) {
    ev.preventDefault();
    if (!selectedNs || !selectedAction) return;
    const reqId = ++invokeReqIdRef.current;
    setCalling(true);
    try {
      const out = await homieBridge.callExtensionControl({
        namespace: selectedNs,
        action: selectedAction,
        payloadJson: payloadJson.trim() || '{}',
      });
      if (reqId !== invokeReqIdRef.current) return;
      try {
        setRpcOutput(JSON.stringify(JSON.parse(out.payloadJson), null, 2));
      } catch {
        setRpcOutput(out.payloadJson);
      }
    } catch (err) {
      if (reqId === invokeReqIdRef.current) {
        toast.error(formatBridgeError(err));
      }
    } finally {
      if (reqId === invokeReqIdRef.current) {
        setCalling(false);
      }
    }
  }

  const title = extension ? resolveExtensionName(extension) : '扩展详情';

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      variant="sheet"
      title={title}
      description={extension ? `${extension.packageId} · v${extension.version}` : undefined}
    >
      <div className="flex h-full flex-col gap-4">
        <SegmentedTabs
          value={tab}
          onValueChange={setTab}
          options={[
            { value: 'rpc', label: '调用动作', icon: <RpcIcon className="h-3 w-3" /> },
            { value: 'signals', label: '实时信号', icon: <SignalIcon className="h-3 w-3" /> },
            { value: 'inspect', label: '详情与清单' },
          ]}
        />

        {tab === 'rpc' ? (
          activeService ? (
            <form
              onSubmit={(ev) => void handleInvoke(ev)}
              className="flex min-h-0 flex-1 flex-col gap-3.5"
            >
              {services.length > 1 ? (
                <Select
                  value={selectedNs}
                  onValueChange={(ns) => {
                    setSelectedNs(ns);
                    const nextSvc = services.find((s) => s.namespace === ns);
                    setSelectedAction(nextSvc?.actions[0]?.action ?? '');
                  }}
                  options={services.map((s) => ({
                    value: s.namespace,
                    label: s.namespace,
                    description: s.interface ?? undefined,
                  }))}
                  label="命名空间"
                  className="w-full"
                />
              ) : null}

              <div className="space-y-2">
                <div className="flex flex-wrap gap-1.5">
                  {activeService.actions.map((act) => (
                    <button
                      key={act.action}
                      type="button"
                      title={act.description}
                      onClick={() => setSelectedAction(act.action)}
                      className={cn(
                        'cursor-pointer rounded-pill px-2.5 py-1 font-mono text-2xs whitespace-nowrap transition-colors',
                        selectedAction === act.action
                          ? 'homie-tactile-accent text-accent-fg'
                          : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
                      )}
                    >
                      {act.action}
                    </button>
                  ))}
                </div>
                {activeActionSpec?.description ? (
                  <p className="text-2xs leading-relaxed text-muted">
                    {activeActionSpec.description}
                  </p>
                ) : null}
              </div>

              <div className="space-y-2">
                <Textarea
                  rows={4}
                  value={payloadJson}
                  onChange={(ev) => setPayloadJson(ev.target.value)}
                  placeholder="{}"
                  spellCheck={false}
                  className="p-3 font-mono"
                />
                <div className="flex items-center justify-between gap-2">
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="shrink-0 whitespace-nowrap"
                    onClick={handleFormatPayload}
                  >
                    格式化 JSON
                  </Button>
                  <Button
                    type="submit"
                    size="sm"
                    variant="primary"
                    disabled={calling || !selectedAction}
                    className="shrink-0 whitespace-nowrap"
                  >
                    <PlayIcon className="h-3 w-3 shrink-0" />
                    <span>{calling ? '执行中…' : '执行'}</span>
                  </Button>
                </div>
              </div>

              <div className="flex min-h-[160px] flex-1 flex-col overflow-hidden rounded-md bg-wash">
                <div className="flex shrink-0 items-center justify-between border-b border-hairline px-3 py-1.5">
                  <span className="font-mono text-2xs text-muted">
                    {selectedAction ? `${selectedNs}.${selectedAction}` : '响应'}
                  </span>
                  {rpcOutput !== null ? (
                    <button
                      type="button"
                      onClick={() => void copy(rpcOutput, '已复制')}
                      className="inline-flex cursor-pointer items-center gap-1 text-2xs text-muted transition-colors hover:text-primary"
                    >
                      {copied ? (
                        <CheckIcon className="h-3 w-3 text-ok" />
                      ) : (
                        <CopyIcon className="h-3 w-3" />
                      )}
                      <span>{copied ? '已复制' : '复制'}</span>
                    </button>
                  ) : null}
                </div>
                {rpcOutput !== null ? (
                  <pre className="homie-scroll min-h-0 flex-1 overflow-auto p-3 font-mono text-2xs leading-relaxed text-secondary">
                    {rpcOutput}
                  </pre>
                ) : (
                  <div className="flex flex-1 items-center justify-center p-4 text-2xs text-muted">
                    选择动作并执行以查看响应
                  </div>
                )}
              </div>
            </form>
          ) : (
            <EmptyState label="此扩展未注册可调用动作" className="py-12" />
          )
        ) : tab === 'signals' ? (
          extSignals.length === 0 ? (
            <EmptyState
              icon={<SignalIcon className="h-6 w-6" />}
              label="暂未收到该扩展的自定义信号"
              className="py-12"
            />
          ) : (
            <div className="space-y-2">
              {extSignals.map((sig) => (
                <div key={sig.id} className="space-y-1 rounded-md bg-wash p-3">
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-2xs font-medium text-accent">{sig.name}</span>
                    <span className="font-mono text-2xs text-muted">
                      {formatDateTime(sig.tsMs)}
                    </span>
                  </div>
                  <pre className="homie-scroll max-h-24 overflow-auto font-mono text-2xs text-secondary">
                    {sig.payloadJson}
                  </pre>
                </div>
              ))}
            </div>
          )
        ) : (
          <div className="flex min-h-0 flex-1 flex-col gap-3">
            {extension ? (
              <div className="grid grid-cols-2 gap-2 rounded-md bg-wash p-3 text-2xs">
                <div>
                  <p className="text-muted">挂载 ID</p>
                  <p className="mt-0.5 truncate font-mono text-primary">{extension.id}</p>
                </div>
                <div>
                  <p className="text-muted">接入方式</p>
                  <p className="mt-0.5 text-primary">
                    {extension.management === 'supervised' ? '云端托管' : '外部节点'}
                  </p>
                </div>
                {extension.provides.length > 0 ? (
                  <div className="col-span-2">
                    <p className="text-muted">接口契约</p>
                    <p className="mt-0.5 break-all font-mono text-secondary">
                      {extension.provides.join(' · ')}
                    </p>
                  </div>
                ) : null}
              </div>
            ) : null}

            {detailJson ? (
              <pre className="homie-scroll min-h-0 flex-1 overflow-auto rounded-md bg-wash p-3 font-mono text-2xs leading-relaxed text-secondary">
                {detailJson}
              </pre>
            ) : (
              <EmptyState label="外部接入扩展无托管清单详情" className="py-10" />
            )}
          </div>
        )}
      </div>
    </Dialog>
  );
}
