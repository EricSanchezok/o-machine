import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Area,
  AreaChart,
  Bar,
  BarChart,
  CartesianGrid,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from 'recharts';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type { TelemetryOverview, TelemetryUsageItem, TelemetryWindow } from '@/bridge/generated';
import { selectActiveMachineName, useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { formatCompactNumber, formatDateTime } from '@/design/format';
import {
  BotsIcon,
  CapabilitiesIcon,
  OverviewIcon,
  PulseIcon,
  RefreshIcon,
  ServerIcon,
} from '@/design/icons';
import {
  Badge,
  Disclosure,
  EmptyState,
  IconButton,
  ScrollArea,
  SegmentedTabs,
  Skeleton,
} from '@/design/primitives';
import { ChartCard, StatCard, TokenizedChartTooltip } from '@/design/primitives/ChartCard';
import { DataTable, type HomieColumnDef } from '@/design/primitives/DataTable';
import { recentUsageCharts, usageTokens } from '@/features/overview/usage';

const WINDOW_OPTIONS: readonly { value: TelemetryWindow; label: string }[] = [
  { value: 'day', label: '24 小时' },
  { value: 'week', label: '7 天' },
  { value: 'month', label: '30 天' },
];

function formatUsd(cost: number): string {
  if (cost <= 0) return '$0.00';
  if (cost < 0.01) return `$${cost.toFixed(4)}`;
  return `$${cost.toFixed(2)}`;
}

const USAGE_COLUMNS: HomieColumnDef<TelemetryUsageItem>[] = [
  {
    accessorKey: 'createdAt',
    header: '时间',
    cell: ({ row }) => (
      <span className="font-mono text-2xs text-muted tabular-nums">
        {formatDateTime(row.original.createdAt)}
      </span>
    ),
  },
  {
    accessorKey: 'caller',
    header: '调用方',
    cell: ({ row }) => <Badge tone="neutral">{row.original.caller}</Badge>,
  },
  {
    accessorKey: 'model',
    header: '模型',
    cell: ({ row }) => (
      <div className="min-w-0">
        <p className="max-w-[180px] truncate font-mono text-2xs font-medium text-primary">
          {row.original.model}
        </p>
        <p className="text-2xs text-muted">{row.original.vendor}</p>
      </div>
    ),
  },
  {
    id: 'tokens',
    header: 'Tokens',
    accessorFn: usageTokens,
    cell: ({ row }) => {
      const item = row.original;
      const total = usageTokens(item);
      return (
        <div className="font-mono text-2xs tabular-nums">
          <span className="font-medium text-primary">{formatCompactNumber(total)}</span>
          {item.cachedReadTokens > 0 ? (
            <span className="ml-1.5 text-ok">
              (缓存 {formatCompactNumber(item.cachedReadTokens)})
            </span>
          ) : null}
        </div>
      );
    },
  },
  {
    accessorKey: 'latencyMs',
    header: '延迟',
    cell: ({ row }) => (
      <span className="font-mono text-2xs text-secondary tabular-nums">
        {row.original.ttftMs !== null
          ? `${row.original.ttftMs}ms / ${(row.original.latencyMs / 1000).toFixed(1)}s`
          : `${(row.original.latencyMs / 1000).toFixed(1)}s`}
      </span>
    ),
  },
  {
    id: 'cost',
    header: '费用',
    accessorFn: (item) => item.costUsd ?? 0,
    cell: ({ row }) => (
      <span className="font-mono text-2xs text-secondary tabular-nums">
        {row.original.costUsd !== null ? formatUsd(row.original.costUsd) : '—'}
      </span>
    ),
  },
];

export default function OverviewView() {
  const connection = useHomieStore((s) => s.machine.connection);
  const activeMachineName = useHomieStore(selectActiveMachineName);
  const [windowRange, setWindowRange] = useState<TelemetryWindow>('day');
  const [snapshot, setSnapshot] = useState<TelemetryOverview | null>(null);
  const overview = snapshot?.window === windowRange ? snapshot : null;
  const [loading, setLoading] = useState(false);
  const reqIdRef = useRef(0);

  const loadOverview = useCallback(
    async (win: TelemetryWindow) => {
      const reqId = ++reqIdRef.current;
      if (connection !== 'connected' || !activeMachineName) {
        setSnapshot(null);
        setLoading(false);
        return;
      }
      setLoading(true);
      try {
        const snap = await homieBridge.getTelemetryOverview({ window: win });
        if (reqId !== reqIdRef.current) return;
        setSnapshot(snap);
      } catch (err) {
        if (reqId === reqIdRef.current) {
          toast.error(formatBridgeError(err));
        }
      } finally {
        if (reqId === reqIdRef.current) {
          setLoading(false);
        }
      }
    },
    [activeMachineName, connection],
  );

  useEffect(() => {
    void loadOverview(windowRange);
    return () => {
      reqIdRef.current += 1;
    };
  }, [loadOverview, windowRange]);

  const { trend: tokenTrendData, topModels: modelBreakdownData } = useMemo(
    () => recentUsageCharts(overview),
    [overview],
  );

  if (connection !== 'connected') {
    return (
      <EmptyState
        icon={<ServerIcon className="h-8 w-8" />}
        label="连接 O-Machine 主机后查看实时统计图表"
        className="h-full"
      />
    );
  }

  const summary = overview?.summary;
  const status = overview?.status;
  const totalInputAll =
    (summary?.inputTokens ?? 0) +
    (summary?.cachedReadTokens ?? 0) +
    (summary?.cachedWriteTokens ?? 0);
  const totalTokensAll =
    totalInputAll + (summary?.outputTokens ?? 0) + (summary?.reasoningTokens ?? 0);
  const cacheHitPct =
    totalInputAll > 0 ? Math.round(((summary?.cachedReadTokens ?? 0) / totalInputAll) * 100) : 0;
  const contextPct =
    status && status.foregroundContextLimit > 0
      ? (status.foregroundContextTokens / status.foregroundContextLimit) * 100
      : undefined;

  return (
    <ScrollArea className="h-full" viewportClassName="px-6 py-5">
      <div className="mx-auto max-w-5xl space-y-5 pb-4">
        {/* Toolbar */}
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <p className="text-xs text-muted">{status?.foregroundBusy ? '正在回复' : '使用情况'}</p>
          </div>
          <div className="flex items-center gap-2">
            <SegmentedTabs
              value={windowRange}
              onValueChange={setWindowRange}
              options={WINDOW_OPTIONS}
            />
            <IconButton
              label="刷新数据"
              tooltipSide="bottom"
              disabled={loading}
              onClick={() => void loadOverview(windowRange)}
            >
              <RefreshIcon className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
            </IconButton>
          </div>
        </div>

        {!overview ? (
          loading ? (
            <Skeleton className="h-24 rounded-lg" />
          ) : (
            <EmptyState label="暂时无法读取使用情况，请刷新重试" />
          )
        ) : (
          <>
            <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
              <StatCard
                label="预计费用"
                value={formatUsd(overview.summary.costUsd)}
                icon={<OverviewIcon className="h-4 w-4" />}
              />
              <StatCard
                label="模型调用"
                value={`${formatCompactNumber(overview.summary.calls)} 次`}
                icon={<PulseIcon className="h-4 w-4" />}
              />
              <StatCard
                label="在线分身"
                value={String(overview.status.activeBots)}
                icon={<BotsIcon className="h-4 w-4" />}
              />
              <StatCard
                label="已连接扩展"
                value={String(overview.status.activeExtensionSessions)}
                icon={<CapabilitiesIcon className="h-4 w-4" />}
              />
            </div>
            <ChartCard
              title="近期用量"
              subtitle={`最近 ${overview.recentUsage.length} 次调用的 Token 用量`}
              legend={[
                { label: '输入', colorClass: 'bg-chart-1' },
                { label: '缓存命中', colorClass: 'bg-chart-2' },
                { label: '输出 / 推理', colorClass: 'bg-chart-3' },
              ]}
            >
              {tokenTrendData.length === 0 ? (
                <EmptyState label="当前时间段暂无推理记录" className="h-full py-0" />
              ) : (
                <ResponsiveContainer width="100%" height="100%">
                  <AreaChart
                    accessibilityLayer={false}
                    data={tokenTrendData}
                    margin={{ top: 6, right: 8, left: -18, bottom: 0 }}
                  >
                    <CartesianGrid strokeDasharray="3 3" stroke="var(--border-hairline)" />
                    <XAxis
                      dataKey="label"
                      tick={{ fontSize: 10, fill: 'var(--ink-muted)' }}
                      axisLine={false}
                      tickLine={false}
                    />
                    <YAxis
                      tickFormatter={formatCompactNumber}
                      tick={{ fontSize: 10, fill: 'var(--ink-muted)' }}
                      axisLine={false}
                      tickLine={false}
                    />
                    <Tooltip
                      cursor={{ stroke: 'var(--border-hairline)', strokeWidth: 1 }}
                      content={
                        <TokenizedChartTooltip
                          formatValue={(val) => `${formatCompactNumber(val)} tok`}
                        />
                      }
                    />
                    <Area
                      type="monotone"
                      dataKey="cached"
                      name="缓存命中"
                      stackId="tokens"
                      stroke="var(--chart-2)"
                      fill="var(--chart-2)"
                      fillOpacity={0.25}
                      strokeWidth={1.75}
                    />
                    <Area
                      type="monotone"
                      dataKey="input"
                      name="输入"
                      stackId="tokens"
                      stroke="var(--chart-1)"
                      fill="var(--chart-1)"
                      fillOpacity={0.28}
                      strokeWidth={1.75}
                    />
                    <Area
                      type="monotone"
                      dataKey="output"
                      name="输出 / 推理"
                      stackId="tokens"
                      stroke="var(--chart-3)"
                      fill="var(--chart-3)"
                      fillOpacity={0.32}
                      strokeWidth={1.75}
                    />
                  </AreaChart>
                </ResponsiveContainer>
              )}
            </ChartCard>

            <Disclosure title="运行详情与调用记录">
              <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
                <StatCard
                  label="总用量"
                  value={formatCompactNumber(totalTokensAll)}
                  sublabel="Token"
                  icon={<OverviewIcon className="h-4 w-4" />}
                />
                <StatCard
                  label="缓存读取占比"
                  value={`${cacheHitPct}%`}
                  sublabel={`命中 ${formatCompactNumber(summary?.cachedReadTokens ?? 0)} tokens`}
                  icon={<PulseIcon className="h-4 w-4" />}
                  progress={cacheHitPct}
                />
                <StatCard
                  label="对话上下文用量"
                  value={formatCompactNumber(status?.foregroundContextTokens ?? 0)}
                  sublabel={
                    status && status.foregroundContextLimit > 0
                      ? `上限 ${formatCompactNumber(status.foregroundContextLimit)}`
                      : '等待首次对话'
                  }
                  icon={<ServerIcon className="h-4 w-4" />}
                  progress={contextPct}
                />
                <StatCard
                  label="累计工具调用"
                  value={String(overview.status.capabilityCallsTotal)}
                  sublabel={overview.status.platform ?? undefined}
                  icon={<CapabilitiesIcon className="h-4 w-4" />}
                />
              </div>
              <ChartCard
                title="模型消耗分布"
                subtitle="最近调用中用量最高的六个模型"
                legend={[{ label: '总 Tokens', colorClass: 'bg-chart-1' }]}
              >
                {modelBreakdownData.length === 0 ? (
                  <EmptyState label="暂无模型调用分布" className="h-full py-0" />
                ) : (
                  <ResponsiveContainer width="100%" height="100%">
                    <BarChart
                      accessibilityLayer={false}
                      data={modelBreakdownData}
                      margin={{ top: 6, right: 8, left: -18, bottom: 0 }}
                    >
                      <CartesianGrid strokeDasharray="3 3" stroke="var(--border-hairline)" />
                      <XAxis
                        dataKey="model"
                        tickFormatter={(label: string) =>
                          label.length > 24 ? label.slice(0, 21) + '…' : label
                        }
                        tick={{ fontSize: 10, fill: 'var(--ink-muted)' }}
                        axisLine={false}
                        tickLine={false}
                      />
                      <YAxis
                        tickFormatter={formatCompactNumber}
                        tick={{ fontSize: 10, fill: 'var(--ink-muted)' }}
                        axisLine={false}
                        tickLine={false}
                      />
                      <Tooltip
                        cursor={false}
                        content={
                          <TokenizedChartTooltip
                            formatValue={(val) => `${formatCompactNumber(val)} tok`}
                          />
                        }
                      />
                      <Bar
                        dataKey="tokens"
                        name="总 Tokens"
                        fill="var(--chart-1)"
                        radius={[6, 6, 0, 0]}
                        maxBarSize={36}
                      />
                    </BarChart>
                  </ResponsiveContainer>
                )}
              </ChartCard>

              <div className="space-y-2">
                <h2 className="px-1 text-xs font-semibold text-secondary">调用记录</h2>
                <DataTable
                  data={overview?.recentUsage ?? []}
                  columns={USAGE_COLUMNS}
                  searchPlaceholder="按模型、供应商或调用方筛选…"
                  filterRow={(row, q) =>
                    row.model.toLowerCase().includes(q) ||
                    row.vendor.toLowerCase().includes(q) ||
                    row.caller.toLowerCase().includes(q)
                  }
                  emptyIcon={<OverviewIcon className="h-6 w-6" />}
                  emptyLabel="当前窗口内暂无推理调用"
                />
              </div>
            </Disclosure>
          </>
        )}
      </div>
    </ScrollArea>
  );
}
