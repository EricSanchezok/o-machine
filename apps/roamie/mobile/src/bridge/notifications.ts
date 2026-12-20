// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Bot } from './types';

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
      | 'renewal_required';
    namespace: string | null;
    provider: string | null;
    preferences: NotificationPreferences;
    expires_at_ms: number | null;
  };
  instances: { namespace: string; trusted_origin: string | null; configured: boolean }[];
  offline?: boolean;
  permitted: boolean;
  automatic: string[];
  distributors: string[];
  transport?: 'requesting' | 'ready' | 'refresh' | 'failed';
  selectedProvider?: string;
  selectedDistributor?: string;
  selectedNamespace?: string;
};

// Only native has the ciphertext. A verified route belongs to one session generation.
export type NotificationResult =
  | { kind: 'confirmed'; pairing: string }
  | { kind: 'reply'; pairing: string; generation: string; event_id: string }
  | ({ kind: 'bot'; pairing: string; generation: string } & Bot);

function registrationMessage(directory: NotificationDirectory) {
  if (!directory.permitted) return 'notificationPermission';
  if (directory.transport === 'failed') return 'notificationFailed';
  if (directory.transport === 'requesting') return 'notificationWorking';
  if (directory.device.registration === 'registering') return 'notificationVerify';
  if (directory.device.registration === 'registered') return 'notificationReady';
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
  if (!available) return 'notificationNoChannel';
  return undefined;
}

export function notificationOptions(directory: NotificationDirectory) {
  const { device, transport, selectedProvider, selectedNamespace, selectedDistributor } = directory;
  const bound = !!(selectedProvider || device.namespace);
  const brokers = directory.instances.filter((instance) => instance.trusted_origin !== null);
  const lockedNamespace = selectedNamespace ?? device.namespace;
  const channels: (string | null)[] = [];
  if (directory.automatic.length) channels.push(null);
  channels.push(...directory.distributors);
  const compatible = brokers.some((item) => !lockedNamespace || item.namespace === lockedNamespace);
  const available = bound ? channels.includes(selectedDistributor ?? null) : channels.length > 0;
  return {
    unavailable: channelProblem(directory, compatible, available),
    message: registrationMessage(directory),
    bound,
    brokers,
    lockedNamespace,
    channels,
    lockedChannel: bound ? (selectedDistributor ?? null) : undefined,
    registered: device.registration === 'registered' && directory.permitted,
    pending:
      transport === 'requesting' ||
      (device.registration === 'registering' && transport !== 'failed'),
  } as const;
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
