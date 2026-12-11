import type { ConnectionState, MachineSummary } from '@/bridge/generated';
import type { StatusDotTone } from '@/design/primitives';

/** Extracts a concise host/IP label from a server endpoint URL (e.g. `8.217.116.246`). */
export function machineHost(endpoint: string | null | undefined): string | null {
  if (!endpoint) return null;
  try {
    const parsed = new URL(endpoint);
    return parsed.host || null;
  } catch {
    return endpoint.trim() || null;
  }
}

/**
 * Single source of truth for displaying a paired O-Machine host across the switcher, top bar,
 * and Machines page. Never exposes raw KERI `om1_...` machine IDs as primary titles.
 */
export function machineTitle(item: MachineSummary | null | undefined): string {
  if (!item) return '添加主机';
  const custom = item.label?.trim();
  if (custom) return custom;
  const serverName = item.displayName?.trim();
  if (serverName && !serverName.startsWith('om1_')) return serverName;
  const host = machineHost(item.endpoint);
  if (host) return host;
  if (item.name && !item.name.startsWith('om1_')) return item.name;
  return 'O-Machine';
}

/**
 * Returns the concise host/IP subtitle only when the primary title is a human-friendly name
 * distinct from the host itself (avoids repeating the IP twice for unnamed servers).
 */
export function machineSubtitle(item: MachineSummary): string | null {
  const host = machineHost(item.endpoint);
  if (!host) return null;
  return machineTitle(item) === host ? null : host;
}

/** Semantic `StatusDot` tone for the active connection posture. */
export function connectionDotTone(connection: ConnectionState): StatusDotTone {
  switch (connection) {
    case 'connected':
      return 'ok';
    case 'reconnecting':
      return 'warn';
    case 'offline':
      return 'err';
    case 'unpaired':
      return 'idle';
  }
}
