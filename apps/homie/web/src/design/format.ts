/**
 * Shared human-readable date, relative time, byte-size, compact count, and path formatters
 * used across Homie views.
 */

export function formatRelativeTime(tsMs: number | null | undefined): string {
  if (!tsMs || !Number.isFinite(tsMs)) return '';
  const diffSec = Math.max(0, Math.floor((Date.now() - tsMs) / 1000));
  if (diffSec < 60) return '刚刚';
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin} 分钟前`;
  const diffHour = Math.floor(diffMin / 60);
  if (diffHour < 24) return `${diffHour} 小时前`;
  const diffDay = Math.floor(diffHour / 24);
  if (diffDay < 30) return `${diffDay} 天前`;
  return new Date(tsMs).toLocaleDateString('zh-CN', { month: 'short', day: 'numeric' });
}

export function formatDateTime(tsMs: number | null | undefined): string {
  if (!tsMs || !Number.isFinite(tsMs)) return '—';
  return new Date(tsMs).toLocaleString('zh-CN', {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
  });
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(kb >= 10 ? 0 : 1)} KB`;
  return `${(kb / 1024).toFixed(1)} MB`;
}

export function formatCompactNumber(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return '0';
  if (value >= 1_000_000) {
    const m = value / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(1)}M`;
  }
  if (value >= 1_000) {
    const k = value / 1_000;
    return `${k >= 10 || Number.isInteger(k) ? Math.round(k) : k.toFixed(1)}K`;
  }
  return String(Math.round(value));
}

export function fileBasename(rawPath: string): string {
  const parts = rawPath.split(/[/\\]/);
  return parts.at(-1) || rawPath;
}
