import { motion } from 'motion/react';
import { type FormEvent, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type { ControlServiceItem } from '@/bridge/generated';
import { cn } from '@/design/cn';
import {
  CheckCircleIcon,
  CheckIcon,
  CloseIcon,
  ConfigIcon,
  PlayIcon,
  RpcIcon,
} from '@/design/icons';
import { SPRING_FLUID } from '@/design/motion';
import { Badge, Button, IconButton, Input, Switch } from '@/design/primitives';

interface ConfigFieldSpec {
  key: string;
  type: 'string' | 'integer' | 'number' | 'boolean' | 'enum' | 'string_list';
  title?: string;
  required?: boolean;
  secret?: boolean;
  options?: string[];
}

interface ExtensionConfigViewPayload {
  schema?: { fields?: ConfigFieldSpec[]; test_action?: string | null };
  values?: Record<string, unknown>;
  effective_values?: Record<string, unknown>;
  secrets?: Record<string, { is_set?: boolean }>;
  missing_required?: string[];
}

export interface ExtensionDetailDrawerProps {
  extensionId: string;
  title: string;
  services: ControlServiceItem[];
  onClose: () => void;
}

export function ExtensionDetailDrawer({
  extensionId,
  title,
  services,
  onClose,
}: ExtensionDetailDrawerProps) {
  const [section, setSection] = useState<'config' | 'rpc'>(services.length > 0 ? 'rpc' : 'config');
  const [configView, setConfigView] = useState<ExtensionConfigViewPayload | null>(null);
  const [draftValues, setDraftValues] = useState<Record<string, unknown>>({});
  const [loadingConfig, setLoadingConfig] = useState(false);
  const [savingConfig, setSavingConfig] = useState(false);

  const firstService = services[0];
  const [selectedNs, setSelectedNs] = useState(firstService?.namespace ?? '');
  const [selectedAction, setSelectedAction] = useState(firstService?.actions[0]?.action ?? '');
  const [rpcInput, setRpcInput] = useState('{}');
  const [rpcResult, setRpcResult] = useState<string | null>(null);
  const [callingRpc, setCallingRpc] = useState(false);

  useEffect(() => {
    let active = true;
    setLoadingConfig(true);
    void homieBridge
      .getExtensionConfig(extensionId)
      .then((raw) => {
        if (!active) return;
        const parsed = JSON.parse(raw) as ExtensionConfigViewPayload;
        setConfigView(parsed);
        setDraftValues(parsed.values ?? {});
        if ((parsed.schema?.fields?.length ?? 0) > 0 && services.length === 0) {
          setSection('config');
        }
      })
      .catch(() => {
        if (active) setConfigView(null);
      })
      .finally(() => {
        if (active) setLoadingConfig(false);
      });
    return () => {
      active = false;
    };
  }, [extensionId, services.length]);

  const activeService = services.find((s) => s.namespace === selectedNs) ?? firstService;
  const fields = configView?.schema?.fields ?? [];

  async function handleSaveConfig(ev: FormEvent) {
    ev.preventDefault();
    setSavingConfig(true);
    try {
      await homieBridge.patchExtensionConfig({
        id: extensionId,
        setJson: JSON.stringify(draftValues),
        unset: [],
      });
      toast.success('已保存');
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSavingConfig(false);
    }
  }

  async function handleTestConfig() {
    try {
      const raw = await homieBridge.testExtensionConfig(extensionId);
      const parsed = JSON.parse(raw) as { ok?: boolean; message?: string };
      if (parsed.ok) {
        toast.success(parsed.message ?? '连接正常');
      } else {
        toast.error(parsed.message ?? '检测未通过');
      }
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleInvokeRpc(ev: FormEvent) {
    ev.preventDefault();
    if (!selectedNs || !selectedAction) return;
    setCallingRpc(true);
    try {
      const out = await homieBridge.callExtensionControl({
        namespace: selectedNs,
        action: selectedAction,
        payloadJson: rpcInput.trim() || '{}',
      });
      try {
        setRpcResult(JSON.stringify(JSON.parse(out.payloadJson), null, 2));
      } catch {
        setRpcResult(out.payloadJson);
      }
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setCallingRpc(false);
    }
  }

  return (
    <motion.div
      initial={{ opacity: 0, height: 0 }}
      animate={{ opacity: 1, height: 'auto' }}
      exit={{ opacity: 0, height: 0 }}
      transition={SPRING_FLUID}
      className="overflow-hidden"
    >
      <div className="space-y-3 rounded-lg bg-floating p-3.5 shadow-float">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <span className="text-sm font-medium text-primary">{title}</span>
            {services.length > 0 && fields.length > 0 ? (
              <div className="flex items-center gap-0.5 rounded-pill bg-wash p-0.5">
                <button
                  type="button"
                  onClick={() => setSection('rpc')}
                  className={cn(
                    'flex cursor-pointer items-center gap-1 rounded-pill px-2 py-0.5 text-2xs transition-colors',
                    section === 'rpc' ? 'bg-floating text-primary' : 'text-muted',
                  )}
                >
                  <RpcIcon className="h-3 w-3" />
                  <span>调用</span>
                </button>
                <button
                  type="button"
                  onClick={() => setSection('config')}
                  className={cn(
                    'flex cursor-pointer items-center gap-1 rounded-pill px-2 py-0.5 text-2xs transition-colors',
                    section === 'config' ? 'bg-floating text-primary' : 'text-muted',
                  )}
                >
                  <ConfigIcon className="h-3 w-3" />
                  <span>配置</span>
                </button>
              </div>
            ) : null}
          </div>
          <IconButton label="收起" tooltipSide="left" onClick={onClose} className="h-7 w-7">
            <CloseIcon className="h-3.5 w-3.5" />
          </IconButton>
        </div>

        {section === 'config' ? (
          loadingConfig ? (
            <p className="py-3 text-center text-xs text-muted">加载中…</p>
          ) : fields.length === 0 ? (
            <p className="py-2 text-center text-xs text-muted">无配置项</p>
          ) : (
            <form onSubmit={handleSaveConfig} className="space-y-2.5">
              {fields.map((field) => {
                const val = draftValues[field.key];
                const secretSet = Boolean(configView?.secrets?.[field.key]?.is_set);
                const label = field.title ?? field.key;

                if (field.type === 'boolean') {
                  return (
                    <div
                      key={field.key}
                      className="flex items-center justify-between rounded-sm bg-wash px-3 py-2"
                    >
                      <span className="text-xs text-primary">{label}</span>
                      <Switch
                        label={label}
                        checked={Boolean(val)}
                        onCheckedChange={(checked) =>
                          setDraftValues((prev) => ({ ...prev, [field.key]: checked }))
                        }
                      />
                    </div>
                  );
                }

                if (field.type === 'enum' && field.options && field.options.length > 0) {
                  return (
                    <div key={field.key} className="space-y-1">
                      <span className="text-2xs text-muted">{label}</span>
                      <div className="flex flex-wrap gap-1">
                        {field.options.map((opt) => (
                          <button
                            key={opt}
                            type="button"
                            onClick={() =>
                              setDraftValues((prev) => ({ ...prev, [field.key]: opt }))
                            }
                            className={cn(
                              'cursor-pointer rounded-pill px-2.5 py-1 text-2xs transition-colors',
                              val === opt
                                ? 'bg-accent text-accent-fg'
                                : 'bg-wash text-secondary hover:bg-wash-hover',
                            )}
                          >
                            {opt}
                          </button>
                        ))}
                      </div>
                    </div>
                  );
                }

                return (
                  <div key={field.key} className="space-y-1">
                    <div className="flex items-center justify-between">
                      <span className="text-2xs text-muted">{label}</span>
                      {field.secret && secretSet ? <Badge tone="ok">已设置</Badge> : null}
                    </div>
                    <Input
                      type={field.secret ? 'password' : 'text'}
                      value={typeof val === 'string' || typeof val === 'number' ? String(val) : ''}
                      placeholder={field.secret && secretSet ? '••••••••' : field.key}
                      onChange={(ev) => {
                        const raw = ev.target.value;
                        const parsed =
                          field.type === 'integer'
                            ? Number.parseInt(raw, 10)
                            : field.type === 'number'
                              ? Number.parseFloat(raw)
                              : field.type === 'string_list'
                                ? raw
                                    .split(',')
                                    .map((s) => s.trim())
                                    .filter(Boolean)
                                : raw;
                        setDraftValues((prev) => ({
                          ...prev,
                          [field.key]: Number.isNaN(parsed as number) ? raw : parsed,
                        }));
                      }}
                      className="h-8 text-xs"
                    />
                  </div>
                );
              })}

              <div className="flex items-center justify-end gap-1.5 pt-1">
                {configView?.schema?.test_action ? (
                  <Button size="sm" variant="soft" onClick={() => void handleTestConfig()}>
                    <CheckCircleIcon className="h-3.5 w-3.5" />
                    <span>检测</span>
                  </Button>
                ) : null}
                <Button size="sm" variant="primary" type="submit" disabled={savingConfig}>
                  <CheckIcon className="h-3.5 w-3.5" />
                  <span>保存</span>
                </Button>
              </div>
            </form>
          )
        ) : activeService ? (
          <form onSubmit={handleInvokeRpc} className="space-y-2">
            {services.length > 1 ? (
              <div className="flex flex-wrap gap-1">
                {services.map((svc) => (
                  <button
                    key={svc.namespace}
                    type="button"
                    onClick={() => {
                      setSelectedNs(svc.namespace);
                      setSelectedAction(svc.actions[0]?.action ?? '');
                    }}
                    className={cn(
                      'cursor-pointer rounded-pill px-2.5 py-0.5 font-mono text-2xs transition-colors',
                      selectedNs === svc.namespace
                        ? 'bg-accent-wash text-accent'
                        : 'bg-wash text-muted',
                    )}
                  >
                    {svc.namespace}
                  </button>
                ))}
              </div>
            ) : null}

            <div className="flex flex-wrap gap-1">
              {activeService.actions.map((act) => (
                <button
                  key={act.action}
                  type="button"
                  onClick={() => setSelectedAction(act.action)}
                  className={cn(
                    'cursor-pointer rounded-pill px-2.5 py-1 font-mono text-2xs transition-colors',
                    selectedAction === act.action
                      ? 'bg-accent text-accent-fg'
                      : 'bg-wash text-secondary hover:bg-wash-hover',
                  )}
                >
                  {act.action}
                </button>
              ))}
            </div>

            <div className="flex items-center gap-1.5">
              <Input
                value={rpcInput}
                onChange={(ev) => setRpcInput(ev.target.value)}
                placeholder="{}"
                className="h-8 font-mono text-xs"
              />
              <Button
                type="submit"
                size="sm"
                variant="primary"
                disabled={callingRpc || !selectedAction}
              >
                <PlayIcon className="h-3 w-3" />
              </Button>
            </div>

            {rpcResult !== null ? (
              <pre className="homie-scroll max-h-36 overflow-auto rounded-sm bg-wash p-2.5 font-mono text-2xs text-secondary">
                {rpcResult}
              </pre>
            ) : null}
          </form>
        ) : (
          <p className="py-2 text-center text-xs text-muted">无可调用动作</p>
        )}
      </div>
    </motion.div>
  );
}
