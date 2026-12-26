// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

export type QuietHours = {
  start_minute: number;
  end_minute: number;
  time_zone: string;
};

export type NotificationPreferences = {
  replies: boolean;
  followed_bots: string[];
  quiet_hours: QuietHours | null;
};

export type NotificationDirectory = {
  device: {
    channel: { machine_id: string; source_id: string };
    registration:
      | 'unavailable'
      | 'permission_required'
      | 'unregistered'
      | 'registering'
      | 'registered'
      | 'service_changed'
      | 'renewal_required';
    namespace: string | null;
    provider: string | null;
    preferences: NotificationPreferences;
    expires_at_ms: number | null;
    verification_retry_at_ms?: number | null;
  };
  instances: { namespace: string; trusted_origin: string | null; configured: boolean }[];
  offline?: boolean;
  permission: 'undetermined' | 'granted' | 'blocked';
  initialGrant?: boolean;
  reminderAt?: number;
  addressDeadline?: number;
  automatic: string[];
  distributors: string[];
  distributorNames?: Record<string, string>;
  transport?: 'requesting' | 'ready' | 'refresh' | 'failed';
  selectedProvider?: string;
  selectedDistributor?: string;
  selectedNamespace?: string;
};

// A choice must still identify the host and port the user is about to trust.
// Display a namespace only when two installations share that exact origin.
function trustedBrokers(instances: NotificationDirectory['instances']) {
  const origins = new Set<string>();
  const duplicates = new Set<string>();
  for (const { trusted_origin: origin } of instances) {
    if (!origin) continue;
    if (origins.has(origin)) duplicates.add(origin);
    origins.add(origin);
  }
  return instances.flatMap(({ namespace, trusted_origin: origin }) =>
    origin
      ? [
          {
            namespace,
            title: origin.replace(/^https:\/\//, ''),
            detail: duplicates.has(origin) ? namespace : undefined,
          },
        ]
      : [],
  );
}

const maxRefreshDelayMs = 3 * 86_400_000;
const overdueRefreshDelayMs = 500;

// The app can reopen before the provider has delivered its address. Its original
// callback and timeout may belong to a process that no longer exists. Re-read
// that state at its native deadline, including a response already in transit.
export function notificationRefreshAt(directory: NotificationDirectory, now = Date.now()) {
  const { device, transport, addressDeadline, reminderAt } = directory;
  const upcoming = [reminderAt, device.verification_retry_at_ms].filter(
    (time): time is number => time != null && time > now,
  );
  if (transport === 'requesting' && addressDeadline != null) upcoming.push(addressDeadline);
  return upcoming.length ? Math.min(...upcoming) : undefined;
}

export function notificationRefreshDelay(refreshAt: number, now = Date.now()) {
  const remaining = refreshAt - now;
  if (remaining <= 0) return overdueRefreshDelayMs;
  return Math.min(maxRefreshDelayMs, remaining) + 100;
}

function registrationMessage(directory: NotificationDirectory, retryDue: boolean) {
  if (directory.permission === 'blocked') return 'notificationPermission';
  if (directory.transport === 'requesting') return 'notificationWorking';
  if (directory.device.registration === 'registering') {
    if (retryDue) return 'notificationDelayed';
    return directory.transport === 'failed' ? 'notificationUncertain' : 'notificationVerify';
  }
  // A late challenge may have proven the route after an ambiguous SDK result.
  // Never advertise a confirmed registration without current OS permission.
  if (directory.device.registration === 'registered' && directory.permission === 'granted') {
    return 'notificationReady';
  }
  if (directory.transport === 'failed') return 'notificationFailed';
  return 'notificationRenew';
}

function channelProblem(directory: NotificationDirectory, compatible: boolean, available: boolean) {
  if (directory.offline) return 'notificationOffline';
  if (!directory.instances.length) return 'notificationNoService';
  if (!compatible) {
    return directory.instances.some((item) => item.configured)
      ? 'notificationUntrusted'
      : 'notificationNoRelay';
  }
  if (directory.device.registration === 'service_changed') return 'notificationServiceChanged';
  if (!available) return 'notificationNoChannel';
  return undefined;
}

export function notificationOptions(directory: NotificationDirectory, now = Date.now()) {
  const { device, transport, selectedProvider, selectedNamespace, selectedDistributor } = directory;
  const permitted = directory.permission === 'granted';
  const bound = !!(selectedProvider || device.namespace);
  const brokers = trustedBrokers(directory.instances);
  const lockedNamespace = selectedNamespace ?? device.namespace;
  const channels: (string | null)[] = [];
  if (directory.automatic.length) channels.push(null);
  channels.push(...directory.distributors);
  const compatible = brokers.some((item) => !lockedNamespace || item.namespace === lockedNamespace);
  const provider = selectedProvider ?? device.provider;
  const available = !bound
    ? channels.length > 0
    : provider === 'unified_push'
      ? !!selectedDistributor && directory.distributors.includes(selectedDistributor)
      : provider !== null && directory.automatic.includes(provider);
  const retry = device.verification_retry_at_ms;
  const retryDue = retry != null && retry <= now;
  const unavailable = channelProblem(directory, compatible, available);
  return {
    unavailable,
    message: unavailable ?? registrationMessage(directory, retryDue),
    bound,
    brokers,
    lockedNamespace,
    channels,
    lockedChannel: bound ? (selectedDistributor ?? null) : undefined,
    registered: device.registration === 'registered' && permitted && !unavailable,
    needsSettings: directory.permission === 'blocked',
    pending:
      transport === 'requesting' ||
      (permitted &&
        device.registration === 'registering' &&
        !retryDue &&
        (retry != null || transport !== 'failed')),
  } as const;
}

export type NotificationOptions = ReturnType<typeof notificationOptions>;
export type NotificationOffer = 'automatic' | 'enable' | 'settings' | 'retry' | 'choose';

export function notificationOffer(
  directory: NotificationDirectory,
  now = Date.now(),
  view: NotificationOptions = notificationOptions(directory, now),
): NotificationOffer | undefined {
  const reminder = directory.reminderAt ?? 0;
  if (
    reminder < 0 ||
    reminder > now ||
    view.unavailable ||
    view.pending ||
    view.registered ||
    directory.device.registration === 'unavailable'
  )
    return;
  if (view.needsSettings) return 'settings';
  if (view.bound) return 'retry';
  if (view.brokers.length !== 1 || !directory.automatic.length) return 'choose';
  return directory.initialGrant && directory.permission === 'granted' ? 'automatic' : 'enable';
}

export function toggleBot(followed: string[], id: string): string[] {
  return followed.includes(id) ? followed.filter((item) => item !== id) : [...followed, id];
}

export function clockTime(value: number) {
  return [Math.floor(value / 60), value % 60]
    .map((part) => String(part).padStart(2, '0'))
    .join(':');
}

export function adjustTime(value: number, unit: 'hour' | 'minute', direction: 1 | -1) {
  const hour = Math.floor(value / 60);
  const minute = value % 60;
  return unit === 'hour'
    ? ((hour + direction + 24) % 24) * 60 + minute
    : hour * 60 + ((minute + 5 * direction + 60) % 60);
}
