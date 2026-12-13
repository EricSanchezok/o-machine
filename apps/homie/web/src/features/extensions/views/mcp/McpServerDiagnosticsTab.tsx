import { cn } from '@/design/cn';
import { formatDateTime, formatRelativeTime } from '@/design/format';
import { AclShieldIcon, CheckIcon, WarningIcon } from '@/design/icons';
import { Badge, Button } from '@/design/primitives';
import { MCP_PIN_STATUS_LABELS, type McpServerDetail } from '@/features/extensions/views/mcp/types';

function shortDigest(hex: string | null | undefined): string {
  if (!hex) return '—';
  return hex.length > 16 ? `${hex.slice(0, 16)}…` : hex;
}

export interface McpServerDiagnosticsTabProps {
  detail: McpServerDetail;
  hasDrift: boolean;
  busyAction: boolean;
  onPinAccept: () => void;
}

export function McpServerDiagnosticsTab({
  detail,
  hasDrift,
  busyAction,
  onPinAccept,
}: McpServerDiagnosticsTabProps) {
  const { summary } = detail;
  const stderrTail = detail.stderr_tail ?? [];
  const recentLogs = detail.recent_logs ?? [];

  return (
    <div className="space-y-3.5">
      {summary.last_error ? (
        <div className="flex items-start gap-2.5 rounded-md bg-err-wash px-3.5 py-2.5 text-xs text-err">
          <WarningIcon className="mt-0.5 h-4 w-4 shrink-0" />
          <span className="leading-relaxed break-words">{summary.last_error}</span>
        </div>
      ) : null}

      {/* Anti-rug-pull manifest fingerprint */}
      <div className="homie-row-luminous space-y-2.5 rounded-md p-3.5">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <AclShieldIcon className="h-4 w-4 text-secondary" />
            <span className="text-xs font-medium text-primary">清单指纹</span>
            <Badge
              tone={
                summary.pin_status === 'pinned'
                  ? 'ok'
                  : summary.pin_status === 'drift_blocked'
                    ? 'err'
                    : summary.pin_status === 'drift_warned'
                      ? 'warn'
                      : 'neutral'
              }
            >
              {MCP_PIN_STATUS_LABELS[summary.pin_status]}
            </Badge>
          </div>
          {hasDrift ? (
            <Button size="sm" variant="primary" disabled={busyAction} onClick={onPinAccept}>
              <CheckIcon className="h-3.5 w-3.5" />
              <span>确认信任</span>
            </Button>
          ) : null}
        </div>

        <div className="grid grid-cols-2 gap-2 text-2xs">
          <div className="rounded-sm bg-wash px-2.5 py-1.5">
            <span className="block text-muted">已信任摘要</span>
            <span
              className="mt-0.5 block truncate font-mono text-primary"
              title={detail.pinned_manifest_sha256 ?? undefined}
            >
              {shortDigest(detail.pinned_manifest_sha256)}
            </span>
          </div>
          <div className="rounded-sm bg-wash px-2.5 py-1.5">
            <span className="block text-muted">当前摘要</span>
            <span
              className="mt-0.5 block truncate font-mono text-primary"
              title={detail.current_manifest_sha256 ?? undefined}
            >
              {shortDigest(detail.current_manifest_sha256)}
            </span>
          </div>
        </div>
      </div>

      {/* Runtime timestamps */}
      <div className="grid grid-cols-2 gap-2 text-2xs">
        <div className="rounded-md bg-wash px-3 py-2">
          <span className="block text-muted">连接建立</span>
          <span className="mt-0.5 block font-mono text-primary">
            {formatDateTime(summary.connected_since_ms)}
          </span>
        </div>
        <div className="rounded-md bg-wash px-3 py-2">
          <span className="block text-muted">状态更新</span>
          <span className="mt-0.5 block font-mono text-primary">
            {summary.last_transition_ms ? formatRelativeTime(summary.last_transition_ms) : '—'}
          </span>
        </div>
      </div>

      {/* Rolling stderr tail */}
      {stderrTail.length > 0 ? (
        <div className="space-y-1.5">
          <span className="block text-xs font-medium text-secondary">进程输出 (stderr)</span>
          <pre className="homie-scroll max-h-44 overflow-auto rounded-md bg-wash p-3 font-mono text-2xs leading-relaxed text-secondary">
            {stderrTail.join('\n')}
          </pre>
        </div>
      ) : null}

      {/* Upstream MCP protocol logs */}
      {recentLogs.length > 0 ? (
        <div className="space-y-1.5">
          <span className="block text-xs font-medium text-secondary">服务日志</span>
          <div className="homie-scroll max-h-48 space-y-1 overflow-auto rounded-md bg-wash p-3 font-mono text-2xs">
            {recentLogs.map((entry) => (
              <div
                key={`${entry.timestamp_ms}-${entry.level}-${entry.message.slice(0, 32)}`}
                className="flex gap-2"
              >
                <span className="shrink-0 text-muted">{formatDateTime(entry.timestamp_ms)}</span>
                <span
                  className={cn(
                    'shrink-0 uppercase',
                    entry.level === 'error'
                      ? 'text-err'
                      : entry.level === 'warning'
                        ? 'text-warn'
                        : 'text-secondary',
                  )}
                >
                  {entry.level}
                </span>
                <span className="break-words text-primary">{entry.message}</span>
              </div>
            ))}
          </div>
        </div>
      ) : null}
    </div>
  );
}
