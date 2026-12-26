import { type FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { selectBots, useHomieStore } from '@/bridge/store';
import { PlusIcon, TrashIcon } from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  IconButton,
  InlineConfirm,
  Input,
  Select,
  Skeleton,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  BANK_PERMISSION_LABELS,
  type BankPermission,
  type MemoryAclGetResponse,
  type MemoryAclSetResponse,
} from '@/features/extensions/views/memory/types';

export interface MemoryAclDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  namespace: string | null;
}

export function MemoryAclDialog({ open, onOpenChange, namespace }: MemoryAclDialogProps) {
  const bots = useHomieStore(selectBots);
  const [botId, setBotId] = useState('');
  const [acl, setAcl] = useState<MemoryAclGetResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [pattern, setPattern] = useState('work/*');
  const [permission, setPermission] = useState<BankPermission>('read');
  const [saving, setSaving] = useState(false);
  const reqIdRef = useRef(0);

  useEffect(() => {
    const firstBot = bots[0];
    if (open && !botId && firstBot) {
      setBotId(firstBot.id);
    }
  }, [botId, bots, open]);

  const loadAcl = useCallback(
    async (targetBotId: string) => {
      const reqId = ++reqIdRef.current;
      if (!namespace || !targetBotId.trim()) {
        setAcl(null);
        setLoading(false);
        return;
      }
      setLoading(true);
      try {
        const res = await callExtensionJson<MemoryAclGetResponse>(namespace, 'acl.get', {
          bot_id: targetBotId.trim(),
        });
        if (reqId !== reqIdRef.current) return;
        setAcl(res);
      } catch (err) {
        if (reqId === reqIdRef.current) {
          toast.error(formatBridgeError(err));
          setAcl(null);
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
    if (open && botId.trim()) {
      void loadAcl(botId);
    }
    return () => {
      reqIdRef.current += 1;
    };
  }, [botId, loadAcl, open]);

  async function handleGrant(ev: FormEvent) {
    ev.preventDefault();
    if (!namespace || !botId.trim() || !pattern.trim() || saving) return;
    setSaving(true);
    try {
      await callExtensionJson<MemoryAclSetResponse>(namespace, 'acl.set', {
        bot_id: botId.trim(),
        grant: [{ bank_pattern: pattern.trim(), permission }],
      });
      toast.success('已更新分身记忆权限');
      setPattern('');
      await loadAcl(botId);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSaving(false);
    }
  }

  async function handleRevoke(bankPattern: string) {
    if (!namespace || !botId.trim() || saving) return;
    setSaving(true);
    try {
      await callExtensionJson<MemoryAclSetResponse>(namespace, 'acl.set', {
        bot_id: botId.trim(),
        revoke: [bankPattern],
      });
      toast.success(`已撤销 ${bankPattern}`);
      await loadAcl(botId);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSaving(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="分身记忆权限"
      description="按记忆库路径模式控制分身可读写的记忆边界"
    >
      <div className="space-y-4">
        <div className="space-y-1.5">
          <span className="block text-xs font-medium text-secondary">选择分身</span>
          {bots.length > 0 ? (
            <Select
              value={botId}
              onValueChange={setBotId}
              label="选择分身"
              placeholder="选择分身…"
              className="w-full"
              options={bots.map((b) => ({ value: b.id, label: b.name || b.id }))}
            />
          ) : (
            <div className="flex items-center gap-2">
              <Input
                value={botId}
                onChange={(ev) => setBotId(ev.target.value)}
                placeholder="输入分身 ID（例如 bot_...）"
                className="font-mono text-xs"
              />
              <Button size="sm" variant="soft" onClick={() => void loadAcl(botId)}>
                查询
              </Button>
            </div>
          )}
        </div>

        {loading ? (
          <Skeleton className="h-28 rounded-md" />
        ) : acl ? (
          <div className="space-y-4">
            <div className="rounded-md bg-wash p-3 text-xs">
              <div className="flex items-center justify-between gap-2">
                <span className="text-secondary">默认隔离策略</span>
                <Badge tone={acl.default_deny ? 'warn' : 'ok'}>
                  {acl.default_deny ? '外部默认拒绝' : '内部默认共享偏好'}
                </Badge>
              </div>
              <div className="mt-2.5 grid grid-cols-2 gap-2 text-2xs">
                <div>
                  <p className="text-muted">生效可读范围</p>
                  <p className="mt-0.5 font-mono text-primary">
                    {acl.effective_read_patterns.join(', ') || '无'}
                  </p>
                </div>
                <div>
                  <p className="text-muted">生效可写范围</p>
                  <p className="mt-0.5 font-mono text-primary">
                    {acl.effective_write_patterns.join(', ') || '无'}
                  </p>
                </div>
              </div>
            </div>

            <div className="space-y-2">
              <p className="text-xs font-medium text-secondary">显式规则</p>
              {acl.explicit_rules.length === 0 ? (
                <p className="rounded-md bg-wash px-3 py-2.5 text-2xs text-muted">
                  暂无自定义规则，当前按默认边界生效
                </p>
              ) : (
                <div className="homie-row-luminous divide-y divide-hairline overflow-hidden rounded-md">
                  {acl.explicit_rules.map((rule) => (
                    <div
                      key={rule.bank_pattern}
                      className="flex items-center justify-between gap-2 px-3 py-2 text-xs"
                    >
                      <div className="flex min-w-0 items-center gap-2">
                        <span className="truncate font-mono text-primary">{rule.bank_pattern}</span>
                        <Badge tone="neutral">{BANK_PERMISSION_LABELS[rule.permission]}</Badge>
                      </div>
                      <InlineConfirm
                        resetKey={`${botId}:${rule.bank_pattern}`}
                        confirmLabel="确认撤销"
                        busy={saving}
                        onConfirm={() => handleRevoke(rule.bank_pattern)}
                        trigger={(arm) => (
                          <IconButton
                            label={`撤销 ${rule.bank_pattern}`}
                            disabled={saving}
                            onClick={arm}
                            className="h-7 w-7 text-err"
                          >
                            <TrashIcon className="h-3.5 w-3.5" />
                          </IconButton>
                        )}
                      />
                    </div>
                  ))}
                </div>
              )}
            </div>

            <form onSubmit={(ev) => void handleGrant(ev)} className="flex items-center gap-2">
              <Input
                value={pattern}
                onChange={(ev) => setPattern(ev.target.value)}
                placeholder="记忆库模式（如 work/*）"
                className="min-w-0 flex-1 font-mono text-xs"
              />
              <Select
                value={permission}
                onValueChange={(v) => setPermission(v as BankPermission)}
                label="权限"
                className="w-24 shrink-0"
                options={[
                  { value: 'read', label: '只读' },
                  { value: 'write', label: '只写' },
                  { value: 'read_write', label: '读写' },
                ]}
              />
              <Button
                type="submit"
                size="sm"
                variant="primary"
                disabled={saving || !pattern.trim()}
                className="shrink-0 whitespace-nowrap"
              >
                <PlusIcon className="h-3.5 w-3.5" />
                <span>授权</span>
              </Button>
            </form>
          </div>
        ) : (
          <p className="py-6 text-center text-xs text-muted">请选择或输入分身 ID 查看权限</p>
        )}
      </div>
    </Dialog>
  );
}
