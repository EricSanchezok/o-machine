import { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { CheckIcon, CopyIcon } from '@/design/icons';
import { Button, Dialog, SegmentedTabs, Skeleton, Switch } from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import type {
  SchedulerExportFormat,
  SchedulerExportResponse,
} from '@/features/extensions/views/scheduler/types';

export interface SchedulerExportDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  namespace: string | null;
}

export function SchedulerExportDialog({
  open,
  onOpenChange,
  namespace,
}: SchedulerExportDialogProps) {
  const [format, setFormat] = useState<SchedulerExportFormat>('markdown');
  const [includeTerminal, setIncludeTerminal] = useState(false);
  const [loading, setLoading] = useState(false);
  const [content, setContent] = useState('');
  const [copied, setCopied] = useState(false);

  const loadExport = useCallback(async () => {
    if (!namespace) return;
    setLoading(true);
    try {
      const res = await callExtensionJson<SchedulerExportResponse>(namespace, 'export', {
        format,
        include_managed: true,
        include_terminal: includeTerminal,
      });
      setContent(
        res.format === 'markdown' ? (res.markdown ?? '') : JSON.stringify(res.jobs, null, 2),
      );
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setLoading(false);
    }
  }, [format, includeTerminal, namespace]);

  useEffect(() => {
    if (!open) return;
    setCopied(false);
    void loadExport();
  }, [loadExport, open]);

  async function handleCopy() {
    if (!content) return;
    try {
      await navigator.clipboard.writeText(content);
      setCopied(true);
      toast.success('已复制日程配置');
      window.setTimeout(() => setCopied(false), 1800);
    } catch {
      toast.error('复制失败');
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="导出定时任务"
      className="w-[min(560px,calc(100%-32px))]"
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={() => onOpenChange(false)}>
            关闭
          </Button>
          <Button
            variant="primary"
            size="sm"
            disabled={loading || !content}
            onClick={() => void handleCopy()}
          >
            {copied ? <CheckIcon className="h-3.5 w-3.5" /> : <CopyIcon className="h-3.5 w-3.5" />}
            <span>{copied ? '已复制' : '复制内容'}</span>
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
              { value: 'markdown', label: 'Markdown' },
              { value: 'json', label: 'JSON' },
            ]}
          />
          <div className="flex items-center gap-2 text-xs text-secondary">
            <span>含已结束</span>
            <Switch
              checked={includeTerminal}
              onCheckedChange={setIncludeTerminal}
              label="导出包含已结束任务"
            />
          </div>
        </div>

        {loading && !content ? (
          <Skeleton className="h-52 w-full rounded-md" />
        ) : (
          <pre className="homie-scroll max-h-72 overflow-auto rounded-md bg-wash p-3.5 font-mono text-2xs leading-relaxed text-primary">
            {content || '// 暂无可导出的任务'}
          </pre>
        )}
      </div>
    </Dialog>
  );
}
