import { useCallback, useEffect, useMemo, useState } from 'react';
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
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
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
  EmptyState,
  IconButton,
  ScrollArea,
  SegmentedTabs,
  Skeleton,
} from '@/design/primitives';
import { ChartCard, StatCard, TokenizedChartTooltip } from '@/design/primitives/ChartCard';
import { DataTable, type HomieColumnDef } from '@/design/primitives/DataTable';

const WINDOW_OPTIONS: readonly { value: TelemetryWindow; label: string }[] = [
  { value: 'day', label: '24 小时' },
  { value: 'week', label: '7 天' },
  { value: 'month', label: '30 天' },
];

function formatCompactNumber(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
  return n.toLocaleString();
}

function formatUsd(cost: number): string {
  if (cost <= 0) return '$0.00';
  if (cost < 0.01) return `$${cost.toFixed(4)}`;
  return `$${cost.toFixed(2)}`;
}

function formatBucketLabel(tsMs: number, window: TelemetryWindow): string {
  const d = new Date(tsMs);
  if (window === 'day') {
    return `${String(d.getHours()).padStart(2, '0')}:00`;
  }
  return `${d.getMonth() + 1}/${d.getDate()}`;
}

function formatRowTime(tsMs: number): string {
  const d = new Date(tsMs);
  return `${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')} ${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

const USAGE_COLUMNS: HomieColumnDef<TelemetryUsageItem>[] = [
  {
    accessorKey: 'createdAt',
    header: '时间',
    cell: ({ row }) => (
      <span className="font-mono text-2xs text-muted tabular-nums">
        {formatRowTime(row.original.createdAt)}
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
    accessorFn: (item) =>
      item.inputTokens + item.cachedReadTokens + item.outputTokens + item.reasoningTokens,
    cell: ({ row }) => {
      const item = row.original;
      const total =
        item.inputTokens + item.cachedReadTokens + item.outputTokens + item.reasoningTokens;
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
  const activeMachine = useHomieStore((s) => s.machine.activeMachine);
  const [windowRange, setWindowRange] = useState<TelemetryWindow>('day');
  const [overview, setOverview] = useState<TelemetryOverview | null>(null);
  const [loading, setLoading] = useState(false);

  const loadOverview = useCallback(
    async (win: TelemetryWindow) => {
      if (connection !== 'connected' || !activeMachine) {
        setOverview(null);
        return;
      }
      setLoading(true);
      try {
        const snap = await homieBridge.getTelemetryOverview({ window: win });
        setOverview(snap);
      } catch (err) {
        toast.error(formatBridgeError(err));
      } finally {
        setLoading(false);
      }
    },
    [activeMachine, connection],
  );

  useEffect(() => {
    void loadOverview(windowRange);
  }, [loadOverview, windowRange]);

  const tokenTrendData = useMemo(() => {
    if (!overview || overview.recentUsage.length === 0) return [];
    const buckets = new Map<
      string,
      { label: string; ts: number; input: number; cached: number; output: number }
    >();
    for (const rec of overview.recentUsage) {
      const label = formatBucketLabel(rec.createdAt, overview.window);
      const entry = buckets.get(label) ?? {
        label,
        ts: rec.createdAt,
        input: 0,
        cached: 0,
        output: 0,
      };
      entry.input += rec.inputTokens;
      entry.cached += rec.cachedReadTokens;
      entry.output += rec.outputTokens + rec.reasoningTokens;
      buckets.set(label, entry);
    }
    return Array.from(buckets.values()).sort((a, b) => a.ts - b.ts);
  }, [overview]);

  const modelBreakdownData = useMemo(() => {
    if (!overview || overview.recentUsage.length === 0) return [];
    const map = new Map<string, { model: string; calls: number; tokens: number }>();
    for (const rec of overview.recentUsage) {
      const shortName = rec.model.length > 22 ? `${rec.model.slice(0, 20)}…` : rec.model;
      const entry = map.get(shortName) ?? { model: shortName, calls: 0, tokens: 0 };
      entry.calls += 1;
      entry.tokens +=
        rec.inputTokens + rec.cachedReadTokens + rec.outputTokens + rec.reasoningTokens;
      map.set(shortName, entry);
    }
    return Array.from(map.values())
      .sort((a, b) => b.tokens - a.tokens)
      .slice(0, 6);
  }, [overview]);

  if (connection !== 'connected') {
    return (
      <EmptyState
        icon={<ServerIcon className="h-8 w-8" />}
        label="连接 O-Machine 服务器后查看实时遥测与统计图表"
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
            <p className="text-xs text-muted">
              {status?.platform ? `运行平台 ${status.platform}` : '实时 OMS 内核遥测'}
              {status?.foregroundBusy ? ' · 前台推理中' : ''}
            </p>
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

        {/* KPI Cards */}
        {loading && !overview ? (
          <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
            <Skeleton className="h-24 rounded-lg" />
            <Skeleton className="h-24 rounded-lg" />
            <Skeleton className="h-24 rounded-lg" />
            <Skeleton className="h-24 rounded-lg" />
          </div>
        ) : (
          <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
            <StatCard
              label="总消耗 Tokens"
              value={formatCompactNumber(totalTokensAll)}
              sublabel={`${summary?.calls ?? 0} 次推理 · 预计 ${formatUsd(summary?.costUsd ?? 0)}`}
              icon={<OverviewIcon className="h-4 w-4" />}
            />
            <StatCard
              label="KV 缓存命中率"
              value={`${cacheHitPct}%`}
              sublabel={`命中 ${formatCompactNumber(summary?.cachedReadTokens ?? 0)} tokens`}
              icon={<PulseIcon className="h-4 w-4" />}
              progress={cacheHitPct}
            />
            <StatCard
              label="前台上下文水位"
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
              label="在线分身 / 扩展"
              value={`${status?.activeBots ?? 0} / ${status?.activeExtensionSessions ?? 0}`}
              sublabel={`累计工具调用 ${status?.capabilityCallsTotal ?? 0} 次`}
              icon={
                <span className="inline-flex items-center gap-1">
                  <BotsIcon className="h-3.5 w-3.5" />
                  <CapabilitiesIcon className="h-3.5 w-3.5" />
                </span>
              }
            />
          </div>
        )}

        {/* Recharts Visualizations */}
        <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
          <ChartCard
            title="Token 消耗趋势"
            subtitle="按时间桶统计未缓存输入、KV 缓存命中与输出 Token"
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

          <ChartCard
            title="模型消耗分布"
            subtitle="按模型对比累计 Token 用量"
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
        </div>

        {/* Recent Calls Table */}
        <div className="space-y-2">
          <h2 className="px-1 text-xs font-semibold text-secondary">近期推理账单</h2>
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
      </div>
    </ScrollArea>
  );
}
