import { type FormEvent, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type { ControlServiceItem, ExtensionItem } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { PlayIcon, RpcIcon, SignalIcon } from '@/design/icons';
import { Button, Dialog, EmptyState, Input, SegmentedTabs, Select } from '@/design/primitives';

export interface ExtensionDevConsoleDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  extension: ExtensionItem | null;
  services: ControlServiceItem[];
}

/**
 * Opt-in developer diagnostics drawer (`variant="sheet"`), reachable strictly from an extension's
 * overflow menu so everyday users never encounter raw RPC methods or `{}` JSON payloads.
 */
export function ExtensionDevConsoleDialog({
  open,
  onOpenChange,
  extension,
  services,
}: ExtensionDevConsoleDialogProps) {
  const recentSignals = useHomieStore((s) => s.extensions.recentSignals);
  const [tab, setTab] = useState<'rpc' | 'signals' | 'inspect'>('rpc');
  const [selectedNs, setSelectedNs] = useState('');
  const [selectedAction, setSelectedAction] = useState('');
  const [payloadJson, setPayloadJson] = useState('{}');
  const [rpcOutput, setRpcOutput] = useState<string | null>(null);
  const [detailJson, setDetailJson] = useState<string | null>(null);
  const [calling, setCalling] = useState(false);

  useEffect(() => {
    if (!open || !extension) return;
    const first = services[0];
    setSelectedNs(first?.namespace ?? '');
    setSelectedAction(first?.actions[0]?.action ?? '');
    setPayloadJson('{}');
    setRpcOutput(null);
    setDetailJson(null);
    void homieBridge
      .getExtensionDetail(extension.id)
      .then((raw) => {
        try {
          setDetailJson(JSON.stringify(JSON.parse(raw), null, 2));
        } catch {
          setDetailJson(raw);
        }
      })
      .catch(() => setDetailJson(null));
  }, [extension, open, services]);

  const activeService = services.find((s) => s.namespace === selectedNs) ?? services[0];
  const extSignals = recentSignals
    .filter((sig) => !extension || sig.sourceLabel.includes(extension.id))
    .slice()
    .reverse();

  async function handleInvoke(ev: FormEvent) {
    ev.preventDefault();
    if (!selectedNs || !selectedAction) return;
    setCalling(true);
    try {
      const out = await homieBridge.callExtensionControl({
        namespace: selectedNs,
        action: selectedAction,
        payloadJson: payloadJson.trim() || '{}',
      });
      try {
        setRpcOutput(JSON.stringify(JSON.parse(out.payloadJson), null, 2));
      } catch {
        setRpcOutput(out.payloadJson);
      }
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setCalling(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      variant="sheet"
      title={`开发者调试 · ${extension?.name ?? ''}`}
      description={extension ? `${extension.id} · v${extension.version}` : undefined}
    >
      <div className="space-y-4">
        <SegmentedTabs
          value={tab}
          onValueChange={setTab}
          options={[
            { value: 'rpc', label: 'Control RPC', icon: <RpcIcon className="h-3 w-3" /> },
            { value: 'signals', label: '实时信号', icon: <SignalIcon className="h-3 w-3" /> },
            { value: 'inspect', label: '清单与日志' },
          ]}
        />

        {tab === 'rpc' ? (
          activeService ? (
            <form onSubmit={(ev) => void handleInvoke(ev)} className="space-y-3">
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
                  ariaLabel="命名空间"
                  className="w-full"
                />
              ) : null}

              <div className="flex flex-wrap gap-1.5">
                {activeService.actions.map((act) => (
                  <button
                    key={act.action}
                    type="button"
                    title={act.description}
                    onClick={() => setSelectedAction(act.action)}
                    className={cn(
                      'cursor-pointer rounded-pill px-2.5 py-1 font-mono text-2xs transition-colors',
                      selectedAction === act.action
                        ? 'homie-tactile-accent text-accent-fg'
                        : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    {act.action}
                  </button>
                ))}
              </div>

              <div className="flex items-center gap-2">
                <Input
                  value={payloadJson}
                  onChange={(ev) => setPayloadJson(ev.target.value)}
                  placeholder="{}"
                  className="h-8 font-mono text-xs"
                />
                <Button
                  type="submit"
                  size="sm"
                  variant="primary"
                  disabled={calling || !selectedAction}
                >
                  <PlayIcon className="h-3 w-3" />
                  <span>调用</span>
                </Button>
              </div>

              {rpcOutput !== null ? (
                <pre className="homie-scroll max-h-72 overflow-auto rounded-md bg-wash p-3 font-mono text-2xs text-secondary">
                  {rpcOutput}
                </pre>
              ) : null}
            </form>
          ) : (
            <EmptyState label="此扩展未注册 Control Plane 动作" className="py-10" />
          )
        ) : tab === 'signals' ? (
          extSignals.length === 0 ? (
            <EmptyState
              icon={<SignalIcon className="h-6 w-6" />}
              label="暂未收到该扩展的自定义信号"
              className="py-10"
            />
          ) : (
            <div className="space-y-2">
              {extSignals.map((sig) => (
                <div key={sig.id} className="space-y-1 rounded-md bg-wash p-3">
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-2xs font-medium text-accent">{sig.name}</span>
                    <span className="font-mono text-2xs text-muted">
                      {new Date(sig.tsMs).toLocaleTimeString()}
                    </span>
                  </div>
                  <pre className="homie-scroll max-h-24 overflow-auto font-mono text-2xs text-secondary">
                    {sig.payloadJson}
                  </pre>
                </div>
              ))}
            </div>
          )
        ) : detailJson ? (
          <pre className="homie-scroll max-h-[420px] overflow-auto rounded-md bg-wash p-3 font-mono text-2xs text-secondary">
            {detailJson}
          </pre>
        ) : (
          <EmptyState label="外部接入扩展无托管清单详情" className="py-10" />
        )}
      </div>
    </Dialog>
  );
}
