import { useCallback, useEffect, useState } from 'react';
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
import { Button, EmptyState, SegmentedTabs } from '@/design/primitives';
import { ExtensionPageShell } from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson, useExtensionSignalRefresh } from '@/features/extensions/rpc';
import type { ExtensionViewProps } from '@/features/extensions/views/registry';
import { SchedulerCalendarTab } from '@/features/extensions/views/scheduler/SchedulerCalendarTab';
import { SchedulerExportDialog } from '@/features/extensions/views/scheduler/SchedulerExportDialog';
import { SchedulerJobDialog } from '@/features/extensions/views/scheduler/SchedulerJobDialog';
import { SchedulerJobSheet } from '@/features/extensions/views/scheduler/SchedulerJobSheet';
import { SchedulerJobsTab } from '@/features/extensions/views/scheduler/SchedulerJobsTab';
import { SchedulerRunsTab } from '@/features/extensions/views/scheduler/SchedulerRunsTab';
import type { JobRecord, SchedulerStatusReport } from '@/features/extensions/views/scheduler/types';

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

  const loadStatus = useCallback(async () => {
    if (!primaryNamespace) {
      setStatus(null);
      return;
    }
    setRefreshing(true);
    try {
      const res = await callExtensionJson<SchedulerStatusReport>(primaryNamespace, 'status');
      setStatus(res);
      if (res.heartbeat.job_id) {
        setJobTitles((prev) => {
          const next = new Map(prev);
          if (res.heartbeat.job_id) next.set(res.heartbeat.job_id, '主动心跳');
          return next;
        });
      }
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setRefreshing(false);
    }
  }, [primaryNamespace]);

  useEffect(() => {
    void loadStatus();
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
          <button
            type="button"
            onClick={() => {
              close();
              setExportOpen(true);
            }}
            className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-secondary outline-none hover:bg-wash-hover hover:text-primary"
          >
            <ExportIcon className="h-3.5 w-3.5" />
            <span>导出日程</span>
          </button>
          <button
            type="button"
            disabled={refreshing}
            onClick={() => {
              close();
              triggerFullRefresh();
            }}
            className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-secondary outline-none hover:bg-wash-hover hover:text-primary disabled:opacity-50"
          >
            <RefreshIcon className="h-3.5 w-3.5" />
            <span>刷新数据</span>
          </button>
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
          onCreateJob={() => {
            setEditingJob(null);
            setJobDialogOpen(true);
          }}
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

      <SchedulerExportDialog
        open={exportOpen}
        onOpenChange={setExportOpen}
        namespace={primaryNamespace}
      />
    </ExtensionPageShell>
  );
}
