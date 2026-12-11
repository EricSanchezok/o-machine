import { type FormEvent, useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { CheckIcon, CopyIcon, PlusIcon, TrashIcon } from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  FilterChips,
  IconButton,
  InlineConfirm,
  Input,
  Select,
  Skeleton,
  Switch,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  BANK_PERMISSION_LABELS,
  type BankPermission,
  type BankSummary,
  MEMORY_KIND_META,
  type MemoryAclGetResponse,
  type MemoryAclSetResponse,
  type MemoryExportResponse,
  type MemoryKind,
  type MemoryRememberResponse,
} from '@/features/extensions/views/memory/types';

/* --------------------------------------------------------------------------
 * 1. Explicit Remember Modal (`memory.remember`)
 * -------------------------------------------------------------------------- */

export interface RememberMemoryDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  namespace: string | null;
  banks: readonly BankSummary[];
  defaultBank?: string;
  onSaved: () => void;
}

const DEFAULT_BANKS = ['self/private', 'self/prefs'] as const;

export function RememberMemoryDialog({
  open,
  onOpenChange,
  namespace,
  banks,
  defaultBank,
  onSaved,
}: RememberMemoryDialogProps) {
  const [content, setContent] = useState('');
  const [bank, setBank] = useState(defaultBank || 'self/private');
  const [kind, setKind] = useState<MemoryKind>('world');
  const [tagsText, setTagsText] = useState('');
  const [entitiesText, setEntitiesText] = useState('');
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (open) {
      setContent('');
      setBank(defaultBank && defaultBank !== '__all__' ? defaultBank : 'self/private');
      setKind('world');
      setTagsText('');
      setEntitiesText('');
    }
  }, [defaultBank, open]);

  const suggestedBanks = Array.from(
    new Set<string>([...DEFAULT_BANKS, ...banks.map((b) => b.bank)]),
  );

  async function handleSubmit(ev: FormEvent) {
    ev.preventDefault();
    if (!namespace || !content.trim() || submitting) return;
    const tags = tagsText
      .split(/[,，]/u)
      .map((t) => t.trim())
      .filter(Boolean);
    const entities = entitiesText
      .split(/[,，]/u)
      .map((e) => e.trim())
      .filter(Boolean);
    setSubmitting(true);
    try {
      const res = await callExtensionJson<MemoryRememberResponse>(namespace, 'remember', {
        content: content.trim(),
        bank: bank.trim() || 'self/private',
        kind,
        tags,
        entities,
      });
      toast.success(res.created ? '已写入记忆库' : '已强化已有记忆');
      onSaved();
      onOpenChange(false);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="记住一条新信息"
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            variant="primary"
            size="sm"
            disabled={submitting || !content.trim()}
            onClick={() => void handleSubmit({ preventDefault() {} } as FormEvent)}
          >
            {submitting ? '保存中…' : '保存'}
          </Button>
        </>
      }
    >
      <form onSubmit={(ev) => void handleSubmit(ev)} className="space-y-4">
        <div className="space-y-1.5">
          <label
            htmlFor="mem-remember-content"
            className="block text-xs font-medium text-secondary"
          >
            记忆内容
          </label>
          <textarea
            id="mem-remember-content"
            rows={4}
            value={content}
            onChange={(ev) => setContent(ev.target.value)}
            placeholder="例如：代码评审默认优先检查并发安全，回答保持简洁中文…"
            className="w-full resize-none rounded-md bg-wash px-3.5 py-2.5 text-sm leading-relaxed text-primary placeholder:text-muted outline-none transition-colors hover:bg-wash-hover"
          />
        </div>

        <div className="space-y-1.5">
          <label htmlFor="mem-remember-bank" className="block text-xs font-medium text-secondary">
            记忆库
          </label>
          <Input
            id="mem-remember-bank"
            value={bank}
            onChange={(ev) => setBank(ev.target.value)}
            placeholder="self/private 或 work/project"
            className="font-mono text-xs"
          />
          <div className="flex flex-wrap gap-1.5 pt-0.5">
            {suggestedBanks.slice(0, 6).map((b) => (
              <button
                key={b}
                type="button"
                onClick={() => setBank(b)}
                className="cursor-pointer rounded-pill bg-wash px-2 py-0.5 font-mono text-2xs text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
              >
                {b}
              </button>
            ))}
          </div>
        </div>

        <div className="space-y-1.5">
          <span className="block text-xs font-medium text-secondary">类型</span>
          <FilterChips
            value={kind}
            onValueChange={setKind}
            options={(['world', 'experience', 'observation'] as const).map((k) => ({
              value: k,
              label: MEMORY_KIND_META[k].label,
            }))}
          />
        </div>

        <div className="grid grid-cols-2 gap-3">
          <div className="space-y-1.5">
            <label htmlFor="mem-remember-tags" className="block text-xs font-medium text-secondary">
              标签（可选）
            </label>
            <Input
              id="mem-remember-tags"
              value={tagsText}
              onChange={(ev) => setTagsText(ev.target.value)}
              placeholder="preference, rust"
              className="text-xs"
            />
          </div>
          <div className="space-y-1.5">
            <label
              htmlFor="mem-remember-entities"
              className="block text-xs font-medium text-secondary"
            >
              关联实体（可选）
            </label>
            <Input
              id="mem-remember-entities"
              value={entitiesText}
              onChange={(ev) => setEntitiesText(ev.target.value)}
              placeholder="O-Machine, MacBook"
              className="text-xs"
            />
          </div>
        </div>
      </form>
    </Dialog>
  );
}

/* --------------------------------------------------------------------------
 * 2. Specialist Bot Bank ACL Modal (`memory.acl.get` / `memory.acl.set`)
 * -------------------------------------------------------------------------- */

export interface MemoryAclDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  namespace: string | null;
}

export function MemoryAclDialog({ open, onOpenChange, namespace }: MemoryAclDialogProps) {
  const bots = useHomieStore((s) => s.bots.bots);
  const [botId, setBotId] = useState('');
  const [acl, setAcl] = useState<MemoryAclGetResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [pattern, setPattern] = useState('work/*');
  const [permission, setPermission] = useState<BankPermission>('read');
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    const firstBot = bots[0];
    if (open && !botId && firstBot) {
      setBotId(firstBot.id);
    }
  }, [botId, bots, open]);

  const loadAcl = useCallback(
    async (targetBotId: string) => {
      if (!namespace || !targetBotId.trim()) {
        setAcl(null);
        return;
      }
      setLoading(true);
      try {
        const res = await callExtensionJson<MemoryAclGetResponse>(namespace, 'acl.get', {
          bot_id: targetBotId.trim(),
        });
        setAcl(res);
      } catch (err) {
        toast.error(formatBridgeError(err));
        setAcl(null);
      } finally {
        setLoading(false);
      }
    },
    [namespace],
  );

  useEffect(() => {
    if (open && botId.trim()) {
      void loadAcl(botId);
    }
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
              placeholder="选择分身…"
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
                placeholder="bank 模式（如 work/*）"
                className="min-w-0 flex-1 font-mono text-xs"
              />
              <Select
                value={permission}
                onValueChange={(v) => setPermission(v as BankPermission)}
                className="w-24 min-w-0 shrink-0"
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

/* --------------------------------------------------------------------------
 * 3. Markdown Export Modal (`memory.export`)
 * -------------------------------------------------------------------------- */

export interface MemoryExportDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  namespace: string | null;
  banks: readonly BankSummary[];
}

export function MemoryExportDialog({
  open,
  onOpenChange,
  namespace,
  banks,
}: MemoryExportDialogProps) {
  const [bankFilter, setBankFilter] = useState('__all__');
  const [includeModels, setIncludeModels] = useState(true);
  const [includeHistorical, setIncludeHistorical] = useState(false);
  const [result, setResult] = useState<MemoryExportResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [copied, setCopied] = useState(false);

  const runExport = useCallback(async () => {
    if (!namespace) return;
    setLoading(true);
    try {
      const res = await callExtensionJson<MemoryExportResponse>(namespace, 'export', {
        bank: bankFilter === '__all__' ? undefined : bankFilter,
        include_models: includeModels,
        include_historical: includeHistorical,
      });
      setResult(res);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setLoading(false);
    }
  }, [bankFilter, includeHistorical, includeModels, namespace]);

  useEffect(() => {
    if (open) {
      void runExport();
    }
  }, [open, runExport]);

  async function handleCopy() {
    if (!result?.markdown) return;
    try {
      await navigator.clipboard.writeText(result.markdown);
      setCopied(true);
      toast.success('已复制 Markdown');
      window.setTimeout(() => setCopied(false), 1600);
    } catch {
      toast.error('复制失败');
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="导出记忆 Markdown"
      description={
        result
          ? `${result.models_count} 份画像 · ${result.active_count} 条活跃 · ${result.historical_count} 条历史`
          : undefined
      }
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={() => onOpenChange(false)}>
            关闭
          </Button>
          <Button
            variant="primary"
            size="sm"
            disabled={!result?.markdown}
            onClick={() => void handleCopy()}
          >
            {copied ? <CheckIcon className="h-3.5 w-3.5" /> : <CopyIcon className="h-3.5 w-3.5" />}
            <span>{copied ? '已复制' : '复制全文'}</span>
          </Button>
        </>
      }
    >
      <div className="space-y-3.5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="w-44">
            <Select
              value={bankFilter}
              onValueChange={setBankFilter}
              options={[
                { value: '__all__', label: '全部记忆库' },
                ...banks.map((b) => ({ value: b.bank, label: b.bank })),
              ]}
            />
          </div>
          <div className="flex items-center gap-4 text-xs text-secondary">
            <div className="flex items-center gap-2">
              <span>含画像</span>
              <Switch
                label="包含心智画像"
                checked={includeModels}
                onCheckedChange={setIncludeModels}
              />
            </div>
            <div className="flex items-center gap-2">
              <span>含历史</span>
              <Switch
                label="包含历史记录"
                checked={includeHistorical}
                onCheckedChange={setIncludeHistorical}
              />
            </div>
          </div>
        </div>

        {loading ? (
          <Skeleton className="h-52 rounded-md" />
        ) : (
          <pre className="homie-scroll max-h-64 overflow-auto rounded-md bg-wash p-3.5 font-mono text-2xs leading-relaxed whitespace-pre-wrap text-primary">
            {result?.markdown || '暂无可导出内容'}
          </pre>
        )}
      </div>
    </Dialog>
  );
}
