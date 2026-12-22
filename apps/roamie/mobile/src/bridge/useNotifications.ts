// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useEffect } from 'react';
import { AppState } from 'react-native';
import { native } from './client';
import {
  type NotificationDirectory,
  type NotificationPreferences,
  notificationRefreshAt,
} from './notifications';
import { useResource } from './operations';

export function useNotifications(generation: string) {
  const read = useCallback(
    async (): Promise<NotificationDirectory> =>
      JSON.parse(await native.notificationSettings(generation)),
    [generation],
  );
  const { value, loading, refresh, error } = useResource(read);
  useEffect(() => {
    const registered = native.addListener('notifications', refresh);
    const resumed = AppState.addEventListener('change', (state) => {
      if (state === 'active') refresh();
    });
    return () => {
      registered.remove();
      resumed.remove();
    };
  }, [refresh]);
  const refreshAt = value && notificationRefreshAt(value);
  useEffect(() => {
    if (refreshAt == null) return;
    const delay = Math.max(0, refreshAt - Date.now());
    const timer = setTimeout(refresh, Math.min(3 * 86_400_000, delay) + 100);
    return () => clearTimeout(timer);
  }, [refresh, refreshAt]);
  async function save(preferences: NotificationPreferences) {
    await native.updateNotificationPreferences(generation, JSON.stringify(preferences));
    refresh();
  }
  return { directory: value, loading, error, refresh, save };
}
