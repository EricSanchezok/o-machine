import { useCallback, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import {
  CalendarIcon,
  ExportIcon,
  HistoryClockIcon,
  PlusIcon,
  RefreshIcon,
  SchedulerIcon,
} from '@/design/icons';
import { Button, EmptyState, MenuItem, SegmentedTabs, Switch } from '@/design/primitives';
import { ExtensionExportDialog } from '@/features/extensions/components/ExtensionExportDialog';
import { ExtensionPageShell } from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson, useExtensionSignalRefresh } from '@/features/extensions/rpc';
import type { ExtensionViewProps } from '@/features/extensions/views/ExtensionViewHost';
import { SchedulerCalendarTab } from '@/features/extensions/views/scheduler/SchedulerCalendarTab';
import { SchedulerJobDialog } from '@/features/extensions/views/scheduler/SchedulerJobDialog';
import { SchedulerJobSheet } from '@/features/extensions/views/scheduler/SchedulerJobSheet';
import { SchedulerJobsTab } from '@/features/extensions/views/scheduler/SchedulerJobsTab';
import { SchedulerRunsTab } from '@/features/extensions/views/scheduler/SchedulerRunsTab';
import type {
  JobRecord,
  SchedulerExportFormat,
  SchedulerExportResponse,
  SchedulerStatusReport,
} from '@/features/extensions/views/scheduler/types';

type SchedulerTabId = 'jobs' | 'calendar' | 'runs';

/**
 * First-party L1 view for O-Machine's `scheduler@1.0` contract.
 * Keeps the primary workspace calm across three tabs (`任务` · `日程` · `记录`) backed by live
 * `scheduler.*` Control Plane RPCs, real-time schedule previews, and managed Heartbeat controls.
 */
export default function SchedulerExtensionView({ extension, services }: ExtensionViewProps) {
  const primaryNamespace = services[0]?.namespace ?? null;

  const [tab, setTab] = useState<SchedulerTabId>('jobs');
  const [status, setStatus] = useState<SchedulerStatusReport | null>(null);
  const [refreshTick, setRefreshTick] = useState(0);
  const [refreshing, setRefreshing] = useState(false);
  const [jobTitles, setJobTitles] = useState<Map<string, string>>(new Map());

  // Overlays
  const [inspectJobId, setInspectJobId] = useState<string | null>(null);
  const [jobDialogOpen, setJobDialogOpen] = useState(false);
  const [editingJob, setEditingJob] = useState<JobRecord | null>(null);
  const [exportOpen, setExportOpen] = useState(false);
  const [exportFormat, setExportFormat] = useState<SchedulerExportFormat>('markdown');
  const [exportIncludeTerminal, setExportIncludeTerminal] = useState(false);

  const reqIdRef = useRef(0);

  const loadStatus = useCallback(async () => {
    const reqId = ++reqIdRef.current;
    if (!primaryNamespace) {
      setStatus(null);
      setRefreshing(false);
      return;
    }
    setRefreshing(true);
    try {
      const res = await callExtensionJson<SchedulerStatusReport>(primaryNamespace, 'status');
      if (reqId !== reqIdRef.current) return;
      setStatus(res);
      if (res.heartbeat.job_id) {
        const hbJobId = res.heartbeat.job_id;
        setJobTitles((prev) => {
          if (prev.get(hbJobId) === '主动心跳') return prev;
          const next = new Map(prev);
          next.set(hbJobId, '主动心跳');
          return next;
        });
      }
    } catch (err) {
      if (reqId === reqIdRef.current) {
        toast.error(formatBridgeError(err));
      }
    } finally {
      if (reqId === reqIdRef.current) {
        setRefreshing(false);
      }
    }
  }, [primaryNamespace]);

  useEffect(() => {
    void loadStatus();
    return () => {
      reqIdRef.current += 1;
    };
  }, [loadStatus]);

  const triggerFullRefresh = useCallback(() => {
    void loadStatus();
    setRefreshTick((t) => t + 1);
  }, [loadStatus]);

  useExtensionSignalRefresh('scheduler.', triggerFullRefresh);

  const handleJobsLoaded = useCallback((loaded: JobRecord[]) => {
    setJobTitles((prev) => {
      const next = new Map(prev);
      for (const job of loaded) {
        next.set(job.id, job.title);
      }
      return next;
    });
  }, []);

  if (!primaryNamespace) {
    return (
      <ExtensionPageShell extension={extension}>
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<SchedulerIcon className="h-7 w-7" />}
            label="定时任务扩展暂未上线，请在扩展中心检查状态"
            className="py-16"
          />
        </div>
      </ExtensionPageShell>
    );
  }

  return (
    <ExtensionPageShell
      extension={extension}
      toolbarLeft={
        <SegmentedTabs
          value={tab}
          onValueChange={setTab}
          options={[
            {
              value: 'jobs',
              label: '任务',
              icon: <SchedulerIcon className="h-3.5 w-3.5" />,
              badge:
                status && status.counts.circuit_open > 0 ? (
                  <span className="h-1.5 w-1.5 rounded-pill bg-err" />
                ) : undefined,
            },
            { value: 'calendar', label: '日程', icon: <CalendarIcon className="h-3.5 w-3.5" /> },
            { value: 'runs', label: '记录', icon: <HistoryClockIcon className="h-3.5 w-3.5" /> },
          ]}
        />
      }
      toolbarActions={
        <Button
          size="sm"
          variant="primary"
          onClick={() => {
            setEditingJob(null);
            setJobDialogOpen(true);
          }}
        >
          <PlusIcon className="h-3.5 w-3.5" />
          <span>新建任务</span>
        </Button>
      }
      onRefresh={triggerFullRefresh}
      refreshing={refreshing}
      onConfigSaved={triggerFullRefresh}
      overflowMenu={(close) => (
        <>
          <MenuItem
            icon={<ExportIcon className="h-3.5 w-3.5" />}
            onClick={() => {
              close();
              setExportOpen(true);
            }}
          >
            导出任务
          </MenuItem>
          <MenuItem
            icon={<RefreshIcon className="h-3.5 w-3.5" />}
            disabled={refreshing}
            onClick={() => {
              close();
              triggerFullRefresh();
            }}
          >
            刷新数据
          </MenuItem>
        </>
      )}
    >
      {tab === 'jobs' ? (
        <SchedulerJobsTab
          namespace={primaryNamespace}
          extensionId={extension?.id ?? null}
          status={status}
          refreshTick={refreshTick}
          onInspectJob={setInspectJobId}
          onMutated={triggerFullRefresh}
          onJobsLoaded={handleJobsLoaded}
        />
      ) : tab === 'calendar' ? (
        <SchedulerCalendarTab
          namespace={primaryNamespace}
          refreshTick={refreshTick}
          onInspectJob={setInspectJobId}
        />
      ) : (
        <SchedulerRunsTab
          namespace={primaryNamespace}
          refreshTick={refreshTick}
          jobTitles={jobTitles}
          onInspectJob={setInspectJobId}
        />
      )}

      <SchedulerJobSheet
        namespace={primaryNamespace}
        jobId={inspectJobId}
        refreshTick={refreshTick}
        onClose={() => setInspectJobId(null)}
        onEditJob={(job) => {
          setEditingJob(job);
          setJobDialogOpen(true);
        }}
        onMutated={triggerFullRefresh}
      />

      <SchedulerJobDialog
        open={jobDialogOpen}
        onOpenChange={(open) => {
          setJobDialogOpen(open);
          if (!open) setEditingJob(null);
        }}
        namespace={primaryNamespace}
        defaultTimezone={status?.timezone}
        editingJob={editingJob}
        onSaved={triggerFullRefresh}
      />

      <ExtensionExportDialog
        open={exportOpen}
        onOpenChange={setExportOpen}
        title="导出定时任务"
        reloadKey={`${primaryNamespace}:${exportFormat}:${exportIncludeTerminal}`}
        emptyPlaceholder="// 暂无可导出的任务"
        copyLabel="复制内容"
        copySuccessMessage="已复制任务配置"
        load={async () => {
          const res = await callExtensionJson<SchedulerExportResponse>(primaryNamespace, 'export', {
            format: exportFormat,
            include_managed: true,
            include_terminal: exportIncludeTerminal,
          });
          return {
            content:
              res.format === 'markdown' ? (res.markdown ?? '') : JSON.stringify(res.jobs, null, 2),
          };
        }}
        controls={
          <div className="flex flex-wrap items-center justify-between gap-3">
            <SegmentedTabs
              value={exportFormat}
              onValueChange={setExportFormat}
              options={[
                { value: 'markdown', label: 'Markdown' },
                { value: 'json', label: 'JSON' },
              ]}
            />
            <div className="flex items-center gap-2 text-xs text-secondary">
              <span>含已结束</span>
              <Switch
                checked={exportIncludeTerminal}
                onCheckedChange={setExportIncludeTerminal}
                label="导出包含已结束任务"
              />
            </div>
          </div>
        }
      />
    </ExtensionPageShell>
  );
}
