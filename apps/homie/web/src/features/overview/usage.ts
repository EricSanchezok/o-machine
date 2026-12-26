import type { TelemetryOverview, TelemetryUsageItem } from '@/bridge/generated';

export function usageTokens(item: TelemetryUsageItem): number {
  return item.inputTokens + item.cachedReadTokens + item.outputTokens + item.reasoningTokens;
}

/** Detail rows are a bounded sample, independent of the full-window summary. */
export function recentUsageCharts(overview: TelemetryOverview | null) {
  const buckets = new Map<
    number,
    { timestamp: number; label: string; input: number; cached: number; output: number }
  >();
  const models = new Map<string, { model: string; tokens: number }>();
  if (overview) {
    const hourly = overview.window === 'day';
    for (const item of overview.recentUsage) {
      const date = new Date(item.createdAt);
      const timestamp = hourly
        ? item.createdAt -
          date.getMinutes() * 60000 -
          date.getSeconds() * 1000 -
          date.getMilliseconds()
        : date.setHours(0, 0, 0, 0);
      const day = `${date.getMonth() + 1}/${date.getDate()}`;
      const bucket = buckets.get(timestamp) ?? {
        timestamp,
        label: hourly ? `${day} ${String(date.getHours()).padStart(2, '0')}:00` : day,
        input: 0,
        cached: 0,
        output: 0,
      };
      bucket.input += item.inputTokens;
      bucket.cached += item.cachedReadTokens;
      bucket.output += item.outputTokens + item.reasoningTokens;
      buckets.set(timestamp, bucket);

      const key = JSON.stringify([item.vendor, item.model]);
      const model = models.get(key) ?? {
        model: [item.model, item.vendor].filter(Boolean).join(' · '),
        tokens: 0,
      };
      model.tokens += usageTokens(item);
      models.set(key, model);
    }
  }
  return {
    trend: [...buckets.values()].sort((a, b) => a.timestamp - b.timestamp),
    topModels: [...models.values()].sort((a, b) => b.tokens - a.tokens).slice(0, 6),
  };
}
