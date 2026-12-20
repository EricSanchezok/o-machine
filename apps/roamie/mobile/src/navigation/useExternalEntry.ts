// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useEffect, useRef, useState } from 'react';
import { native } from '../bridge/client';
import { failureTitle } from '../bridge/failure';
import type { NotificationResult } from '../bridge/notifications';
import type { ExternalEntry } from '../bridge/types';

export type NavigationEntry =
  | ExternalEntry
  | { kind: 'checking' }
  | { kind: 'verified'; destination: NotificationResult }
  | { kind: 'failed'; message: 'notificationCheck' | 'notificationUnavailable' };

// Resolution can switch machines and remount the conversation. Keep its owner
// above the keyed dialog scope so no second consumer can redeem the same hint.
export function useExternalEntry(ready: boolean) {
  const [entry, setEntry] = useState<NavigationEntry | null>(null);
  const checking = useRef<string | null>(null);
  const consumeEntry = useCallback(
    () => setEntry((current) => (current === entry ? null : current)),
    [entry],
  );
  const resolveNotification = useCallback(async (id: string, open: boolean, stopVoice?: string) => {
    if (checking.current !== null) return;
    checking.current = id;
    setEntry({ kind: 'checking' });
    try {
      if (stopVoice) {
        try {
          await native.voice(stopVoice, 'stop', '');
        } catch (error) {
          await native.resolveNotification(id, false);
          throw error;
        }
      }
      const result = await native.resolveNotification(id, open);
      setEntry(result ? { kind: 'verified', destination: JSON.parse(result) } : null);
    } catch (error) {
      setEntry({
        kind: 'failed',
        message:
          failureTitle(error) === 'networkRequired'
            ? 'notificationCheck'
            : 'notificationUnavailable',
      });
    } finally {
      checking.current = null;
    }
  }, []);
  // External entries are consumed serially. Never replace an open confirmation.
  const canReceive = ready && !entry;
  useEffect(() => {
    if (!canReceive) return;
    let live = true;
    let reading = false;
    let dirty = false;
    async function nextEntry() {
      dirty = true;
      if (reading) return;
      reading = true;
      try {
        while (dirty && live) {
          dirty = false;
          const next = await native.nextEntry();
          if (live && next) {
            live = false;
            setEntry(next);
          }
        }
      } catch {
        if (live) setEntry({ kind: 'unavailable' });
      } finally {
        reading = false;
      }
    }
    const opened = native.addListener('entry', nextEntry);
    void nextEntry();
    return () => {
      live = false;
      opened.remove();
    };
  }, [canReceive]);

  return { entry, consumeEntry, resolveNotification };
}
