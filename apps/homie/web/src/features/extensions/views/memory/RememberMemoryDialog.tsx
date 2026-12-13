import { type FormEvent, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { Button, Dialog, FilterChips, Input, Textarea } from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  type BankSummary,
  MEMORY_KIND_META,
  type MemoryKind,
  type MemoryRememberResponse,
} from '@/features/extensions/views/memory/types';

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

  async function submitRemember() {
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

  function handleSubmit(ev: FormEvent) {
    ev.preventDefault();
    void submitRemember();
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
            onClick={() => void submitRemember()}
          >
            {submitting ? '保存中…' : '保存'}
          </Button>
        </>
      }
    >
      <form onSubmit={handleSubmit} className="space-y-4">
        <div className="space-y-1.5">
          <label
            htmlFor="mem-remember-content"
            className="block text-xs font-medium text-secondary"
          >
            记忆内容
          </label>
          <Textarea
            id="mem-remember-content"
            rows={4}
            value={content}
            onChange={(ev) => setContent(ev.target.value)}
            placeholder="例如：代码评审默认优先检查并发安全，回答保持简洁中文…"
            className="text-sm"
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
